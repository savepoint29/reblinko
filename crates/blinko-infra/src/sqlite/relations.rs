//! Relation writes for the SQLite note slice: tags, note-to-note references and
//! attachment links.
//!
//! PostgreSQL implements the same three operations in `tags/indexer.rs`,
//! `references/repository.rs` and `attachments/repository.rs`, each taking a
//! `PgConnection`. The semantics are copied deliberately; the SQL is not.
//!
//! Differences that matter and are therefore handled explicitly rather than
//! translated statement-for-statement:
//!
//! - PostgreSQL serialises saves per account with `pg_advisory_xact_lock`. SQLite
//!   has one writer at a time for the whole database, so the lock is implicit.
//! - PostgreSQL's tag uniqueness lives in an index over `COALESCE("accountId",0)`;
//!   SQLite can look that index up but **cannot** name it as an `ON CONFLICT`
//!   target (expression indexes are not valid conflict targets). The insert is
//!   therefore `ON CONFLICT DO NOTHING` without a target, followed by a select.
//!   Writing the target would fail at runtime, not at compile time.
//! - PostgreSQL's tag garbage collection is silenced during organisation
//!   refreshes through a session setting. SQLite has no equivalent trigger, so
//!   there is nothing to silence.

use blinko_core::{AppError, AppResult};
use sqlx::Sqlite;

use crate::tags::extract_tag_paths;

fn db(scope: &'static str, error: sqlx::Error) -> AppError {
    AppError::unavailable(scope, error.to_string())
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Replace `#tag/path` links for one note with the ones present in `content`.
///
/// Missing tags are created, existing ones reused; tags that no longer appear are
/// unlinked and then deleted when nothing else references them. That last step is
/// not cosmetic: leaving orphans behind makes the tag list grow on every edit.
pub async fn sync_note_tags(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    account_id: i64,
    note_id: i64,
    content: &str,
) -> AppResult<()> {
    let mut desired: Vec<i64> = Vec::new();
    for path in extract_tag_paths(content) {
        let mut parent = 0_i64;
        for name in path {
            let now = now_millis();
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "tag"("name","parent","accountId","updatedAt")
                   VALUES(?,?,?,?)
                   ON CONFLICT DO NOTHING"#,
            )
            .bind(&name)
            .bind(parent)
            .bind(account_id)
            .bind(now)
            .execute(&mut **tx)
            .await
            .map_err(|error| db("sqlite tag sync", error))?;

            let id: i64 = sqlx::query_scalar::<Sqlite, i64>(
                r#"SELECT "id" FROM "tag"
                    WHERE COALESCE("accountId",0) = ? AND "parent" = ? AND "name" = ?
                    LIMIT 1"#,
            )
            .bind(account_id)
            .bind(parent)
            .bind(&name)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| db("sqlite tag sync", error))?;

            if !desired.contains(&id) {
                desired.push(id);
            }
            parent = id;
        }
    }

    let old: Vec<i64> =
        sqlx::query_scalar::<Sqlite, i64>(r#"SELECT "tagId" FROM "tagsToNote" WHERE "noteId" = ?"#)
            .bind(note_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(|error| db("sqlite tag sync", error))?;

    for tag_id in &desired {
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "tagsToNote"("noteId","tagId") VALUES(?,?)
               ON CONFLICT DO NOTHING"#,
        )
        .bind(note_id)
        .bind(tag_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| db("sqlite tag sync", error))?;
    }

    for tag_id in old.iter().filter(|id| !desired.contains(id)) {
        sqlx::query::<Sqlite>(r#"DELETE FROM "tagsToNote" WHERE "noteId" = ? AND "tagId" = ?"#)
            .bind(note_id)
            .bind(tag_id)
            .execute(&mut **tx)
            .await
            .map_err(|error| db("sqlite tag sync", error))?;

        sqlx::query::<Sqlite>(
            r#"DELETE FROM "tag"
                WHERE "id" = ? AND "accountId" = ?
                  AND NOT EXISTS (SELECT 1 FROM "tagsToNote" ttn WHERE ttn."tagId" = "tag"."id")"#,
        )
        .bind(tag_id)
        .bind(account_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| db("sqlite tag sync", error))?;
    }

    Ok(())
}

/// Rewrite the outgoing references of `from_note_id`.
///
/// Both ends are ownership-checked before anything is deleted, so a bad id leaves
/// the previous links intact instead of half-applying the change.
pub async fn sync_references(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    account_id: i64,
    from_note_id: i64,
    to_note_ids: &[i64],
) -> AppResult<()> {
    let mut ids: Vec<i64> = to_note_ids
        .iter()
        .copied()
        .filter(|id| *id != from_note_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();

    let owns: Option<i64> = sqlx::query_scalar::<Sqlite, i64>(
        r#"SELECT "id" FROM "notes" WHERE "id" = ? AND "accountId" = ?"#,
    )
    .bind(from_note_id)
    .bind(account_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| db("sqlite references", error))?;
    if owns.is_none() {
        return Err(AppError::NotFound("note not found".into()));
    }

    if !ids.is_empty() {
        let placeholders = placeholders(ids.len());
        let sql = format!(
            r#"SELECT count(*) FROM "notes" WHERE "id" IN ({placeholders}) AND "accountId" = ?"#
        );
        let mut query = sqlx::query_scalar::<Sqlite, i64>(&sql);
        for id in &ids {
            query = query.bind(id);
        }
        let found: i64 = query
            .bind(account_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| db("sqlite references", error))?;
        if usize::try_from(found).unwrap_or(usize::MAX) != ids.len() {
            return Err(AppError::NotFound("referenced note not found".into()));
        }
    }

    sqlx::query::<Sqlite>(r#"DELETE FROM "noteReference" WHERE "fromNoteId" = ?"#)
        .bind(from_note_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| db("sqlite references", error))?;

    for id in ids {
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "noteReference"("fromNoteId","toNoteId") VALUES(?,?)
               ON CONFLICT DO NOTHING"#,
        )
        .bind(from_note_id)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(|error| db("sqlite references", error))?;
    }

    Ok(())
}

/// Point attachments at `note_id`.
///
/// All-or-nothing: if any requested path is not a ready, non-folder attachment
/// reachable by this account, nothing is linked. Partial success here would look
/// like a note that lost some of its files.
pub async fn link_attachments(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    account_id: i64,
    note_id: i64,
    paths: &[String],
) -> AppResult<()> {
    super::attachments::link_paths_in_transaction(tx, account_id, note_id, paths).await
}

fn placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(",")
}
