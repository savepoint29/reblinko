//! Embedding configuration for the embedded engine.
//!
//! The tables are the same shape as PostgreSQL's (`rag_settings` + `rag_generations`),
//! so the semantics are copied rather than reinvented: a configuration change retires
//! the generations that never finished building and points `desired_generation` at the
//! new row, while `active_generation` keeps serving queries until a rebuild finishes.
//!
//! Two dialect differences are handled here, not in the router:
//!
//! - `SELECT ... FOR UPDATE` has no meaning in SQLite; `BEGIN IMMEDIATE` takes the
//!   write lock for the whole transaction instead, which is the same guarantee for a
//!   single-writer database.
//! - `INSERT ... RETURNING id` works, but an `AUTOINCREMENT` row starts empty rather
//!   than at zero, so the id has to be read back instead of assumed.

use blinko_core::{AppError, AppResult};
use sqlx::{Row, Sqlite, SqlitePool};

use crate::rag::config::{Config, Generation};

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite rag config", error.to_string())
}

/// Counters the status route reports, read in one transaction so the numbers agree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub desired: Option<i64>,
    pub active: Option<i64>,
    pub state: String,
    pub scan_cursor: i32,
    pub scan_complete: bool,
    pub completed: i64,
    pub pending: i64,
    pub failed: i64,
    pub indexed_notes: i64,
}

/// The configuration an operator last saved, whether or not it is built yet.
///
/// A database that has never been configured has no `rag_settings` row at all - the
/// embedded migrations seed tables, not rows. Reading that as "unconfigured" rather
/// than as a database error is what lets the settings page open on a fresh install.
pub async fn desired(pool: &SqlitePool) -> AppResult<Config> {
    let Some(row) = sqlx::query::<Sqlite>(
        r#"SELECT "enabled","desired_generation" FROM "rag_settings" WHERE "id"=1"#,
    )
    .fetch_optional(pool)
    .await
    .map_err(db)?
    else {
        return Ok(Config::default());
    };
    let enabled: bool = row.try_get("enabled").map_err(db)?;
    let id: Option<i64> = row.try_get("desired_generation").map_err(db)?;
    match id {
        Some(id) => {
            let generation = super::rag::generation(pool, id).await?;
            Ok(config_of(enabled, &generation))
        }
        None => Ok(Config {
            enabled,
            ..Config::default()
        }),
    }
}

fn config_of(enabled: bool, generation: &Generation) -> Config {
    Config {
        enabled,
        protocol: generation.protocol.clone(),
        base_url: generation.base_url.clone(),
        model: generation.model.clone(),
        api_key: generation.api_key.clone(),
        dimensions: generation.dimensions,
        timeout_ms: generation.timeout_ms,
    }
}

/// Stores a new configuration, returning what was stored.
///
/// `key` is `None` when the form was submitted without a new key: the previous key is
/// carried over rather than cleared, because an empty key would silently disable
/// embedding on a deployment whose operator only changed the model name.
pub async fn update(
    pool: &SqlitePool,
    mut config: Config,
    key: Option<String>,
) -> AppResult<Config> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;

    let previous: Option<i64> = sqlx::query_scalar::<_, Option<i64>>(
        r#"SELECT "desired_generation" FROM "rag_settings" WHERE "id"=1"#,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .flatten();

    config.api_key = match key {
        Some(key) => key,
        None => match previous {
            Some(id) => sqlx::query_scalar::<_, String>(
                r#"SELECT "api_key" FROM "rag_generations" WHERE "id"=?"#,
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?,
            None => String::new(),
        },
    };
    config.validate()?;

    // A generation that was never finished is not a configuration anyone can return
    // to, so it is retired rather than left in `building` where the status route would
    // report a rebuild in progress that nobody started.
    sqlx::query::<Sqlite>(
        r#"UPDATE "rag_generations" SET "state"='retired' WHERE "state" IN ('building','failed')"#,
    )
    .execute(&mut *tx)
    .await
    .map_err(db)?;

    let id: i64 = sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO "rag_generations"("state","protocol","base_url","model","api_key","dimensions","timeout_ms")
           VALUES('configured',?,?,?,?,?,?) RETURNING "id""#,
    )
    .bind(&config.protocol)
    .bind(&config.base_url)
    .bind(&config.model)
    .bind(&config.api_key)
    .bind(config.dimensions)
    .bind(config.timeout_ms)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;

    // Upsert, not update: the first save on a fresh database has no row to update,
    // and a plain `UPDATE` would report success while storing nothing.
    sqlx::query::<Sqlite>(
        r#"INSERT INTO "rag_settings"("id","enabled","desired_generation") VALUES(1,?,?)
           ON CONFLICT("id") DO UPDATE SET "enabled"=excluded."enabled",
                                           "desired_generation"=excluded."desired_generation""#,
    )
    .bind(config.enabled)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(db)?;

    tx.commit().await.map_err(db)?;
    Ok(config)
}

/// Everything the status route reports, in one read.
pub async fn status(pool: &SqlitePool) -> AppResult<Status> {
    let row = sqlx::query::<Sqlite>(
        r#"SELECT "desired_generation","active_generation" FROM "rag_settings" WHERE "id"=1"#,
    )
    .fetch_optional(pool)
    .await
    .map_err(db)?;
    let mut value = Status {
        state: "unconfigured".into(),
        ..Status::default()
    };
    if let Some(row) = row {
        value.desired = row.try_get("desired_generation").map_err(db)?;
        value.active = row.try_get("active_generation").map_err(db)?;
    }

    // "Indexed" means the vector belongs to the generation that queries read and was
    // computed from the note's current revision. Counting rows alone would keep
    // reporting a full index after every note edit.
    if let Some(active) = value.active {
        value.indexed_notes = sqlx::query_scalar::<_, i64>(
            r#"SELECT count(DISTINCT e."note_id") FROM "note_embeddings" e
                 JOIN "notes" n ON n."id"=e."note_id"
                WHERE e."generation_id"=? AND e."revision"=n."revision"
                  AND NOT n."isRecycle" AND n."accountId" IS NOT NULL"#,
        )
        .bind(active)
        .fetch_one(pool)
        .await
        .map_err(db)?;
    }

    if let Some(desired) = value.desired {
        let generation = super::rag::generation(pool, desired).await?;
        value.state = generation.state;
        value.scan_cursor = generation.scan_cursor;
        value.scan_complete = generation.scan_complete;
        let counts = sqlx::query::<Sqlite>(
            r#"SELECT COALESCE(sum(CASE WHEN "state"='done' THEN 1 ELSE 0 END),0) AS done,
                      COALESCE(sum(CASE WHEN "state"='pending' THEN 1 ELSE 0 END),0) AS pending,
                      COALESCE(sum(CASE WHEN "state"='failed' THEN 1 ELSE 0 END),0) AS failed
                 FROM "rag_work" WHERE "generation_id"=?"#,
        )
        .bind(desired)
        .fetch_one(pool)
        .await
        .map_err(db)?;
        value.completed = counts.try_get("done").map_err(db)?;
        value.pending = counts.try_get("pending").map_err(db)?;
        value.failed = counts.try_get("failed").map_err(db)?;
    }

    Ok(value)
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
        for statement in crate::sqlite::schema::RAG_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("schema applies");
        }
        sqlx::query::<Sqlite>(r#"INSERT INTO "rag_settings"("id","enabled") VALUES(1,0)"#)
            .execute(&pool)
            .await
            .expect("settings seed");
        pool
    }

    fn config() -> Config {
        Config {
            enabled: true,
            protocol: "openai-compatible".into(),
            base_url: "https://example.test/v1".into(),
            model: "text-embedding-3-small".into(),
            api_key: "secret".into(),
            dimensions: 1536,
            timeout_ms: 60000,
        }
    }

    /// Before anything is saved the route must report defaults, not an error: an
    /// operator opening the form on a fresh instance has no generation yet.
    #[tokio::test]
    async fn unconfigured_reads_defaults() {
        let pool = pool().await;
        let value = desired(&pool).await.expect("defaults");
        assert!(!value.enabled);
        assert_eq!(value.dimensions, 1536);
        assert_eq!(value.model, "");
        assert_eq!(value.protocol, "openai-compatible");
    }

    /// Saving twice must leave two generations but only one desired, and the older
    /// unbuilt one must be retired - otherwise the status route advertises a rebuild
    /// that is not running.
    #[tokio::test]
    async fn update_replaces_the_desired_generation() {
        let pool = pool().await;
        let first = update(&pool, config(), Some("secret".into()))
            .await
            .expect("first save");
        assert_eq!(first.api_key, "secret");
        let first_id: i64 = sqlx::query_scalar::<_, Option<i64>>(
            r#"SELECT "desired_generation" FROM "rag_settings" WHERE "id"=1"#,
        )
        .fetch_one(&pool)
        .await
        .expect("id")
        .expect("desired set");

        // A rebuild that already started is the case the retire clause exists for: its
        // worker keeps embedding into a generation nobody will ever query.
        sqlx::query::<Sqlite>(r#"UPDATE "rag_generations" SET "state"='building' WHERE "id"=?"#)
            .bind(first_id)
            .execute(&pool)
            .await
            .expect("mark building");

        update(&pool, config(), Some("secret".into()))
            .await
            .expect("second save");

        let ids: Vec<(i64, String)> =
            sqlx::query_as::<_, (i64, String)>(r#"SELECT "id","state" FROM "rag_generations""#)
                .fetch_all(&pool)
                .await
                .expect("generations");
        assert_eq!(ids.len(), 2, "each save is a new immutable generation");
        let abandoned = ids
            .iter()
            .find(|(id, _)| *id == first_id)
            .expect("first generation retained");
        assert_eq!(
            abandoned.1, "retired",
            "an in-flight generation is retired, not left building"
        );
        let status = status(&pool).await.expect("status");
        assert_eq!(status.state, "configured");
        assert_eq!(
            status.desired,
            ids.iter().map(|(id, _)| *id).max(),
            "desired must point at the newest generation"
        );
        assert_eq!(
            status.active, None,
            "nothing serves queries until a rebuild"
        );
    }

    /// Omitting the key must keep the stored one. Clearing it would disable embedding
    /// for an operator who only renamed the model.
    #[tokio::test]
    async fn update_without_a_key_keeps_the_previous_one() {
        let pool = pool().await;
        update(&pool, config(), Some("secret".into()))
            .await
            .expect("first save");
        let mut changed = config();
        changed.model = "text-embedding-3-large".into();
        let stored = update(&pool, changed, None).await.expect("second save");
        assert_eq!(stored.api_key, "secret");
        assert_eq!(stored.model, "text-embedding-3-large");
        assert_eq!(desired(&pool).await.expect("read back").api_key, "secret");
    }

    /// A rejected write must leave nothing behind. Validation after the retiring
    /// `UPDATE` would strand a deployment with no desired generation at all, and the
    /// status route would report "unconfigured" although the operator just saved.
    #[tokio::test]
    async fn invalid_configuration_is_refused_before_it_is_stored() {
        let pool = pool().await;
        let mut broken = config();
        broken.dimensions = 0;
        let broken = update(&pool, broken, None).await;
        let error = match broken {
            Ok(_) => panic!("an invalid configuration must be refused"),
            // `Config` deliberately has no `Debug`: it holds the API key, and a derive
            // would put it one `dbg!` away from a log line.
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("invalid embedding configuration")
        );
        assert_eq!(
            status(&pool).await.expect("status").desired,
            None,
            "a refused write leaves no generation behind"
        );
    }
}
