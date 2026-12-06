//! Administrator-defined interval schedules on the embedded engine.
//!
//! The scheduler itself already runs here (`sqlite::scheduler`); what was missing was
//! the management surface and the handler behind the one supported task, so an
//! embedded deployment could not create a schedule at all and would have had nothing
//! to run if it had one.
//!
//! Three dialect differences, each handled rather than absorbed:
//!
//! - **Timestamps are epoch milliseconds, not `timestamptz`.** The contract still
//!   carries a string, so they are formatted as RFC 3339 with milliseconds. That is a
//!   different rendering of the same instant, and it is what the browser parses.
//! - **The schedule name is unique across kinds.** PostgreSQL expresses "this name
//!   belongs to another job kind" with a `WHERE` on the upsert; SQLite supports the
//!   same clause, so a name collision still fails instead of silently re-pointing an
//!   existing schedule at a different job.
//! - **No advisory lock.** `BEGIN IMMEDIATE` holds the write lock, and the maintenance
//!   window is a row read inside that transaction.

use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::schedules::{Schedule, ScheduleInput, ScheduleRepository},
    domain::note::{NotePatch, NoteRelations},
};
use chrono::{SecondsFormat, TimeZone, Utc};
use serde_json::json;
use sqlx::{Row, Sqlite, SqlitePool};
use std::{sync::Arc, time::SystemTime, time::UNIX_EPOCH};

use crate::{
    jobs::ClaimedJob,
    worker::{JobHandler, JobHandlerRegistry},
};

const NAME: &str = "native.archiveBlinko";
const KIND: &str = "scheduled.archive";

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("schedules", error.to_string())
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

/// Epoch milliseconds as RFC 3339, the same instant PostgreSQL renders as `::text`.
fn timestamp(value: i64) -> String {
    Utc.timestamp_millis_opt(value).single().map_or_else(
        || value.to_string(),
        |t| t.to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

fn response(row: &sqlx::sqlite::SqliteRow) -> AppResult<Schedule> {
    let next_run_at: i64 = row.try_get("next_run_at").map_err(db)?;
    let last_enqueued_at: Option<i64> = row.try_get("last_enqueued_at").map_err(db)?;
    Ok(Schedule {
        id: row.try_get("id").map_err(db)?,
        task: "archiveBlinko".into(),
        interval_seconds: row.try_get("interval_seconds").map_err(db)?,
        enabled: row.try_get("enabled").map_err(db)?,
        archive_days: row.try_get("archive_days").map_err(db)?,
        next_run_at: timestamp(next_run_at),
        last_enqueued_at: last_enqueued_at.map(timestamp),
    })
}

const COLS: &str = r#"SELECT "id","interval_seconds","enabled",
       COALESCE(CAST(json_extract("payload",'$.archive_days') AS INTEGER),90) AS archive_days,
       "next_run_at","last_enqueued_at"
  FROM "job_schedules""#;

#[derive(Clone)]
pub struct Repository {
    pool: SqlitePool,
}

impl Repository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

/// Refuses writes while a backup holds the maintenance window.
///
/// Inside the transaction, not before it: a separate check would be a window in which
/// the backup can start between the check and the write.
async fn ensure_not_paused(tx: &mut sqlx::Transaction<'_, Sqlite>) -> AppResult<()> {
    let paused: bool = sqlx::query_scalar::<Sqlite, bool>(
        r#"SELECT EXISTS(SELECT 1 FROM "maintenance_state"
                          WHERE "id"=1 AND "owner_token" IS NOT NULL
                            AND "expires_at">?)"#,
    )
    .bind(now_millis())
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if paused {
        return Err(crate::maintenance::paused());
    }
    Ok(())
}

#[async_trait]
impl ScheduleRepository for Repository {
    async fn list(&self) -> AppResult<Vec<Schedule>> {
        let rows = sqlx::query(&format!(
            r#"{COLS} WHERE "name"=? AND "job_kind"=? ORDER BY "id""#
        ))
        .bind(NAME)
        .bind(KIND)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter().map(response).collect()
    }

    async fn upsert(&self, input: &ScheduleInput) -> AppResult<Schedule> {
        input.validate()?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        ensure_not_paused(&mut tx).await?;

        // The `WHERE` on the upsert is the collision check: updating a row owned by a
        // different kind would retarget someone else's schedule, so the statement
        // matches nothing and the caller gets a validation error instead.
        let row = sqlx::query(
            r#"INSERT INTO "job_schedules"("name","job_kind","payload","interval_seconds","enabled","next_run_at")
               VALUES(?,?,?,?,?,?)
               ON CONFLICT("name") DO UPDATE SET
                   "payload"=excluded."payload",
                   "interval_seconds"=excluded."interval_seconds",
                   "enabled"=excluded."enabled",
                   "next_run_at"=CASE
                       WHEN "job_schedules"."interval_seconds"<>excluded."interval_seconds"
                         OR (NOT "job_schedules"."enabled" AND excluded."enabled")
                       THEN excluded."next_run_at"
                       ELSE "job_schedules"."next_run_at"
                   END,
                   "updated_at"=excluded."updated_at"
               WHERE "job_schedules"."job_kind"=excluded."job_kind"
               RETURNING "id","interval_seconds","enabled",
                         COALESCE(CAST(json_extract("payload",'$.archive_days') AS INTEGER),90) AS archive_days,
                         "next_run_at","last_enqueued_at""#,
        )
        .bind(NAME)
        .bind(KIND)
        .bind(json!({"archive_days": input.archive_days}))
        .bind(input.interval_seconds)
        .bind(input.enabled)
        .bind(now_millis() + input.interval_seconds * 1000)
        .bind(now_millis())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::InvalidInput("schedule name reserved by another job kind".into()))?;

        tx.commit().await.map_err(db)?;
        response(&row)
    }

    async fn delete(&self, task: &str) -> AppResult<()> {
        if task != "archiveBlinko" {
            return Err(AppError::InvalidInput("unsupported schedule task".into()));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        ensure_not_paused(&mut tx).await?;
        sqlx::query(r#"DELETE FROM "job_schedules" WHERE "name"=? AND "job_kind"=?"#)
            .bind(NAME)
            .bind(KIND)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
}

struct ArchiveHandler {
    pool: SqlitePool,
}

#[async_trait]
impl JobHandler for ArchiveHandler {
    async fn handle(&self, job: &ClaimedJob) -> AppResult<()> {
        let days = job.payload.get("archive_days").and_then(|v| v.as_i64());
        if job.kind != KIND
            || job.payload_version != 1
            || job.payload.as_object().is_none_or(|v| v.len() != 1)
            || !days.is_some_and(|v| (1..=36500).contains(&v))
        {
            return Err(AppError::InvalidInput(
                "invalid scheduled archive payload".into(),
            ));
        }
        let days = days.expect("checked above");
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        ensure_not_paused(&mut tx).await?;
        if !crate::sqlite::operations::lease_is_live(&mut tx, job).await? {
            return Err(AppError::unavailable(
                "schedules",
                "worker lease is no longer current",
            ));
        }

        // `createdAt` is epoch milliseconds here, so the cutoff is arithmetic rather
        // than `now() - interval`. The predicate itself is the PostgreSQL one: live
        // notes only, and strictly older than the window.
        let cutoff = now_millis() - days * 86_400_000;
        let rows = sqlx::query::<Sqlite>(
            r#"SELECT "id","accountId" FROM "notes"
                WHERE "type"=0 AND NOT "isArchived" AND NOT "isRecycle"
                  AND "createdAt"<?1
                ORDER BY "id""#,
        )
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;

        for row in rows {
            let id: i64 = row.try_get("id").map_err(db)?;
            let owner: i64 = row.try_get("accountId").map_err(db)?;
            crate::sqlite::notes::update_in_transaction(
                &mut tx,
                owner,
                id,
                &NotePatch {
                    is_archived: Some(true),
                    ..Default::default()
                },
                &NoteRelations::default(),
            )
            .await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }
}

pub fn register(registry: &mut JobHandlerRegistry, pool: SqlitePool) -> AppResult<()> {
    registry.register(KIND, Arc::new(ArchiveHandler { pool }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        for statement in crate::sqlite::schema::ALL {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        for statement in crate::sqlite::schema::SCHEDULES_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schedule slice applies");
        }
        for statement in crate::sqlite::schema::WEBHOOK_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("the delivery queue a note update enqueues into applies");
        }
        for statement in crate::sqlite::schema::OPERATIONS_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("the maintenance window the writer checks applies");
        }
        pool
    }

    fn input(interval: i64, days: i32) -> ScheduleInput {
        ScheduleInput {
            task: "archiveBlinko".into(),
            interval_seconds: interval,
            enabled: true,
            archive_days: days,
        }
    }

    #[tokio::test]
    async fn upsert_creates_then_updates_one_row() {
        let pool = pool().await;
        let repository = Repository::new(pool.clone());
        let created = repository.upsert(&input(3600, 30)).await.expect("create");
        assert_eq!(created.task, "archiveBlinko");
        assert_eq!(created.archive_days, 30);
        assert!(created.next_run_at.ends_with('Z'), "RFC 3339: {created:?}");

        let updated = repository.upsert(&input(7200, 45)).await.expect("update");
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.interval_seconds, 7200);
        assert_eq!(updated.archive_days, 45);
        assert_eq!(repository.list().await.expect("list").len(), 1);
    }

    /// Changing the interval must re-base the next run; changing only the window must
    /// not, or editing "archive after 30 days" to 45 would postpone the run too.
    #[tokio::test]
    async fn next_run_moves_only_when_the_interval_changes() {
        let pool = pool().await;
        let repository = Repository::new(pool.clone());
        let created = repository.upsert(&input(3600, 30)).await.expect("create");
        let same_interval = repository.upsert(&input(3600, 45)).await.expect("update");
        assert_eq!(same_interval.next_run_at, created.next_run_at);

        let changed = repository.upsert(&input(7200, 45)).await.expect("update");
        assert_ne!(changed.next_run_at, created.next_run_at);
    }

    #[tokio::test]
    async fn delete_removes_the_row_and_is_safe_twice() {
        let pool = pool().await;
        let repository = Repository::new(pool.clone());
        repository.upsert(&input(3600, 30)).await.expect("create");
        repository.delete("archiveBlinko").await.expect("delete");
        assert!(repository.list().await.expect("list").is_empty());
        repository
            .delete("archiveBlinko")
            .await
            .expect("delete again");
    }

    #[tokio::test]
    async fn unsupported_task_is_refused() {
        let pool = pool().await;
        let repository = Repository::new(pool.clone());
        let error = repository
            .delete("somethingElse")
            .await
            .expect_err("must refuse");
        assert!(error.to_string().contains("unsupported schedule task"));
    }

    /// The handler must archive only notes older than the window, and must leave
    /// recycled notes alone even when they are old enough.
    #[tokio::test]
    async fn handler_archives_only_notes_older_than_the_window() {
        let pool = pool().await;
        let old = now_millis() - 40 * 86_400_000;
        let recent = now_millis() - 86_400_000;
        for (content, created, recycled) in [
            ("old", old, false),
            ("recent", recent, false),
            ("old recycled", old, true),
        ] {
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "notes"("content","accountId","createdAt","isRecycle")
                   VALUES(?,1,?,?)"#,
            )
            .bind(content)
            .bind(created)
            .bind(recycled)
            .execute(&pool)
            .await
            .expect("note");
        }

        let job = ClaimedJob {
            id: 1,
            kind: KIND.into(),
            payload: json!({"archive_days": 30}),
            payload_version: 1,
            attempts: 1,
            max_attempts: 5,
            lock_token: uuid::Uuid::nil(),
            lease_generation: 1,
            lease_expires_at_millis: now_millis() + 60_000,
        };
        // The handler validates the lease before touching a note, so the job must be
        // a live row - the same precondition a real worker guarantees.
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "jobs"("id","kind","payload","payload_version","state","lock_token","lease_generation","lease_expires_at")
               VALUES(1,'scheduled.archive','{"archive_days":30}',1,'running',?,1,?)"#,
        )
        .bind(uuid::Uuid::nil().to_string())
        .bind(now_millis() + 60_000)
        .execute(&pool)
        .await
        .expect("job");

        ArchiveHandler { pool: pool.clone() }
            .handle(&job)
            .await
            .expect("archives");

        let archived: Vec<(String, bool)> = sqlx::query_as::<_, (String, bool)>(
            r#"SELECT "content","isArchived" FROM "notes" ORDER BY "id""#,
        )
        .fetch_all(&pool)
        .await
        .expect("notes");
        assert_eq!(
            archived,
            vec![
                ("old".to_owned(), true),
                ("recent".to_owned(), false),
                ("old recycled".to_owned(), false),
            ]
        );
    }
}
