//! Backend assembly: one place that turns a connection pool into the port
//! implementations the application layer talks to.
//!
//! This is the piece A0 deferred. It was deferred for a good reason - a
//! single-variant enum cannot be validated by any test - and it lands now because
//! there *is* a second backend with real repositories to validate it against.
//!
//! Scope is deliberately the ports, not the HTTP layer. `AppState` still carries
//! `Database` and several services bind `PgPool` directly (`OAuthService`,
//! `mcp_client`, `rag` statistics, `operations`); replacing those is A3 work, as
//! recorded in `docs/A0_AUDIT.md` §7. What exists here is the seam that A3 will
//! widen: `Repositories` is built from either pool and nothing above it needs to
//! know which one it got.
//!
//! ## The generation snapshot
//!
//! `SqliteNoteRepository` needs the active embedding generation to decide whether a
//! note write enqueues work. That value is read **once**, when the repositories are
//! assembled, and is therefore a snapshot. Call `repositories()` again after
//! publishing a generation to pick up the change - `rag_lifecycle::finalize` is what
//! moves `rag_settings.active_generation`, and it runs in the worker, not here.
//! Recording the limitation is deliberate: silently embedding against a retired
//! generation would produce vectors that can never be searched.

use std::sync::Arc;

use blinko_core::{
    AppResult,
    ports::{
        agent::AgentExecutionRepository, auth::AccountRepository,
        conversations::ConversationRepository, notes::NoteRepository, rag::RagRepository,
        setup::SetupRepository,
    },
};
use sqlx::{PgPool, Row, Sqlite, SqlitePool};

use crate::{
    barrier::{PostgresWriteBarrier, WriteBarrier},
    notes::PostgresNoteRepository,
    queue::{JobQueue, PostgresJobQueue},
    rag::repository::PostgresRagRepository,
    sqlite::{
        notes::{ActiveGeneration, SqliteNoteRepository},
        queue::{SqliteJobQueue, SqliteWriteBarrier},
        rag::SqliteRagRepository,
    },
};

/// Which database the process is running against.
#[derive(Clone, Debug)]
pub enum Backend {
    Postgres(PgPool),
    /// Raw prototype pool assembly. Managed callers must use
    /// `SqliteDatabase::repositories` to retain its shared maintenance barrier.
    Sqlite(SqlitePool),
}

/// One instance of every port the application needs.
///
/// Trait objects rather than generics: the call sites (services, routers) are
/// written against the ports, and making them generic over the backend would push
/// the choice into every signature for no benefit.
#[derive(Clone)]
pub struct Repositories {
    pub accounts: Arc<dyn AccountRepository>,
    pub setup: Arc<dyn SetupRepository>,
    pub conversations: Arc<dyn ConversationRepository>,
    pub agent: Arc<dyn AgentExecutionRepository>,
    pub tags: Arc<dyn blinko_core::ports::tags::TagRepository>,
    pub references: Arc<dyn blinko_core::ports::references::ReferenceRepository>,
    pub comments: Arc<dyn blinko_core::ports::comments::CommentRepository>,
    pub shares: Arc<dyn blinko_core::ports::share::ShareRepository>,
    pub attachments: Arc<dyn blinko_core::ports::attachments::AttachmentRepository>,
    pub attachment_order:
        Arc<dyn blinko_core::application::attachment_order::AttachmentOrderRepository>,
    pub agent_notes: Arc<dyn blinko_core::ports::agent::AgentNoteToolRepository>,
    pub notes: Arc<dyn NoteRepository>,
    pub rag: Arc<dyn RagRepository>,
    pub queue: Arc<dyn JobQueue>,
    pub barrier: Arc<dyn WriteBarrier>,
}

impl Backend {
    /// Builds the repository set for this backend.
    ///
    /// Fallible only for SQLite: the generation snapshot needs a query. PostgreSQL
    /// repositories are constructed from the pool alone, which is why the old
    /// `Database` struct never had to be async to hand out a repository.
    pub async fn repositories(&self) -> AppResult<Repositories> {
        match self {
            Self::Postgres(pool) => Ok(Repositories {
                tags: Arc::new(crate::tags::PostgresTagRepository::new(pool.clone())),
                references: Arc::new(crate::references::PostgresReferenceRepository::new(
                    pool.clone(),
                )),
                comments: Arc::new(crate::comments::PostgresCommentRepository::new(
                    pool.clone(),
                )),
                shares: Arc::new(crate::share::PostgresShareRepository::new(pool.clone())),
                attachments: Arc::new(crate::attachments::PostgresAttachmentRepository::new(
                    pool.clone(),
                )),
                attachment_order: Arc::new(crate::attachment_order::PostgresAttachmentOrder::new(
                    pool.clone(),
                )),
                agent_notes: Arc::new(crate::agent::PostgresAgentNoteTools::new(pool.clone())),

                accounts: Arc::new(crate::auth::PostgresAccountRepository::new(pool.clone())),
                setup: Arc::new(crate::setup::PostgresSetupRepository::new(pool.clone())),
                conversations: Arc::new(crate::conversations::PostgresConversationRepository::new(
                    pool.clone(),
                )),
                agent: Arc::new(crate::agent::PostgresAgentRepository::new(pool.clone())),
                notes: Arc::new(PostgresNoteRepository::new(pool.clone())),
                rag: Arc::new(PostgresRagRepository { pool: pool.clone() }),
                queue: Arc::new(PostgresJobQueue::new(pool.clone())),
                barrier: Arc::new(PostgresWriteBarrier::new(pool.clone())),
            }),
            Self::Sqlite(pool) => sqlite_repositories(pool, false).await,
        }
    }
}

/// Managed callers enable write hooks only after the complete schema is verified.
pub(crate) async fn sqlite_repositories(
    pool: &SqlitePool,
    automatic_organization: bool,
) -> AppResult<Repositories> {
    let generation = active_generation(pool).await?;
    Ok(Repositories {
        tags: Arc::new(crate::sqlite::tags::SqliteTagRepository::new(pool.clone())),
        references: Arc::new(crate::sqlite::references::SqliteReferenceRepository::new(
            pool.clone(),
        )),
        comments: Arc::new(crate::sqlite::comments::SqliteCommentRepository::new(
            pool.clone(),
        )),
        shares: Arc::new(crate::sqlite::share::SqliteShareRepository::new(
            pool.clone(),
        )),
        attachments: Arc::new(crate::sqlite::attachments::SqliteAttachmentRepository::new(
            pool.clone(),
        )),
        attachment_order: Arc::new(crate::sqlite::attachments::SqliteAttachmentOrder::new(
            pool.clone(),
        )),
        agent_notes: Arc::new(crate::sqlite::agent::SqliteAgentNoteTools::new(
            pool.clone(),
        )),

        accounts: Arc::new(crate::sqlite::auth::SqliteAccountRepository::new(
            pool.clone(),
        )),
        setup: Arc::new(crate::sqlite::auth::SqliteSetupRepository::new(
            pool.clone(),
        )),
        conversations: Arc::new(
            crate::sqlite::conversations::SqliteConversationRepository::new(pool.clone()),
        ),
        agent: Arc::new(crate::sqlite::agent::SqliteAgentRepository::new(
            pool.clone(),
        )),
        notes: Arc::new(SqliteNoteRepository {
            pool: pool.clone(),
            active_generation: generation,
            automatic_organization,
        }),
        rag: Arc::new(SqliteRagRepository::new(pool.clone())),
        queue: Arc::new(SqliteJobQueue::new(pool.clone())),
        barrier: Arc::new(SqliteWriteBarrier::new()),
    })
}

/// Reads `rag_settings.active_generation` and the fields the job payload needs.
///
/// `active`, not `desired`: a generation still building must not receive writes,
/// because its vectors would be published before its scan completes.
async fn active_generation(pool: &SqlitePool) -> AppResult<Option<ActiveGeneration>> {
    let row = sqlx::query::<Sqlite>(
        r#"SELECT g."id", g."model", g."dimensions", g."chunk_version"
             FROM "rag_settings" s
             JOIN "rag_generations" g ON g."id" = s."active_generation"
            WHERE s."id" = 1 AND s."enabled""#,
    )
    .fetch_optional(pool)
    .await
    .map_err(|error| blinko_core::AppError::unavailable("sqlite backend", error.to_string()))?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(ActiveGeneration {
        id: row.try_get("id").map_err(|error| {
            blinko_core::AppError::unavailable("sqlite backend", error.to_string())
        })?,
        model: row.try_get("model").map_err(|error| {
            blinko_core::AppError::unavailable("sqlite backend", error.to_string())
        })?,
        dimensions: row.try_get("dimensions").map_err(|error| {
            blinko_core::AppError::unavailable("sqlite backend", error.to_string())
        })?,
        chunk_version: row.try_get("chunk_version").map_err(|error| {
            blinko_core::AppError::unavailable("sqlite backend", error.to_string())
        })?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use blinko_core::domain::note::{NewNote, NoteListQuery};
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
        for statement in crate::sqlite::schema::WEBHOOK_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("webhook schema applies");
        }
        pool
    }

    #[tokio::test]
    async fn a_sqlite_backend_satisfies_the_note_port() {
        let pool = pool().await;
        let repositories = Backend::Sqlite(pool.clone())
            .repositories()
            .await
            .expect("assemble");

        let created = repositories
            .notes
            .create_owned(
                7,
                &NewNote {
                    content: "through the port".to_owned(),
                    ..NewNote::default()
                },
            )
            .await
            .expect("create");
        let listed = repositories
            .notes
            .list_owned(7, &NoteListQuery::default())
            .await
            .expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
    }

    #[tokio::test]
    async fn no_active_generation_means_writes_do_not_enqueue() {
        let pool = pool().await;
        let repositories = Backend::Sqlite(pool.clone())
            .repositories()
            .await
            .expect("assemble");
        repositories
            .notes
            .create_owned(
                7,
                &NewNote {
                    content: "not indexed".to_owned(),
                    ..NewNote::default()
                },
            )
            .await
            .expect("create");

        let jobs: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "jobs""#)
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(jobs, 0);
    }

    #[tokio::test]
    async fn a_published_generation_makes_writes_enqueue() {
        let pool = pool().await;
        let generation: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "rag_generations"("state","base_url","model","dimensions","chunk_version","scan_complete")
               VALUES('active','https://example.test/v1','m',3,1,1) RETURNING "id""#,
        )
        .fetch_one(&pool)
        .await
        .expect("generation");
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "rag_settings"("id","enabled","active_generation") VALUES(1,1,?)
               ON CONFLICT("id") DO UPDATE SET "enabled"=1,"active_generation"=excluded."active_generation""#,
        )
        .bind(generation)
        .execute(&pool)
        .await
        .expect("settings");

        let repositories = Backend::Sqlite(pool.clone())
            .repositories()
            .await
            .expect("assemble");
        repositories
            .notes
            .create_owned(
                7,
                &NewNote {
                    content: "indexed".to_owned(),
                    ..NewNote::default()
                },
            )
            .await
            .expect("create");

        let jobs: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "jobs""#)
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(jobs, 1);
    }

    #[tokio::test]
    async fn the_rag_port_returns_nothing_before_a_vector_exists() {
        let pool = pool().await;
        let repositories = Backend::Sqlite(pool.clone())
            .repositories()
            .await
            .expect("assemble");
        let hits = repositories
            .rag
            .search_owned(7, 1, &[1.0, 0.0, 0.0], 10)
            .await
            .expect("search");
        assert!(hits.is_empty());
    }
}
