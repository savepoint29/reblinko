//! Attachment object cleanup on the embedded engine.
//!
//! The enqueue side already existed here - deleting a note or an attachment writes
//! `delete_pending` and a job in the same transaction - but no handler claimed the
//! kind, so every such job expired on its final attempt and left the row (and the
//! file) behind. The handler itself is shared with PostgreSQL; this module only
//! supplies the two statements it needs.

use std::sync::Arc;

use async_trait::async_trait;
use blinko_core::{AppError, AppResult, ports::storage::ObjectStorage};
use sqlx::{FromRow, Sqlite, SqlitePool};

use crate::{
    attachment_jobs::{AttachmentJobStore, AttachmentState, register_pair},
    worker::JobHandlerRegistry,
};

pub fn register(
    registry: &mut JobHandlerRegistry,
    pool: SqlitePool,
    storage: Arc<dyn ObjectStorage>,
) -> AppResult<()> {
    let store: Arc<dyn AttachmentJobStore> = Arc::new(SqliteAttachmentJobStore { pool });
    register_pair(registry, store, storage)
}

struct SqliteAttachmentJobStore {
    pool: SqlitePool,
}

#[derive(Debug, FromRow)]
struct AttachmentStateRow {
    id: i64,
    account_id: Option<i64>,
    path: String,
    storage_state: String,
}

#[async_trait]
impl AttachmentJobStore for SqliteAttachmentJobStore {
    async fn load(&self, attachment_id: i64) -> AppResult<Option<AttachmentState>> {
        sqlx::query_as::<Sqlite, AttachmentStateRow>(
            r#"SELECT "id" AS id,
                      "accountId" AS account_id,
                      "path" AS path,
                      "storageState" AS storage_state
               FROM "attachments"
               WHERE "id"=?1"#,
        )
        .bind(attachment_id)
        .fetch_optional(&self.pool)
        .await
        .map(|row| {
            row.map(|row| AttachmentState {
                id: row.id,
                account_id: row.account_id,
                path: row.path,
                storage_state: row.storage_state,
            })
        })
        .map_err(db)
    }

    async fn record_error(
        &self,
        state: &AttachmentState,
        expected_state: &str,
        message: &str,
    ) -> AppResult<()> {
        // `IS` rather than `=`: accountId is nullable, and `= NULL` matches nothing -
        // which would turn a failed deletion into a silent no-op that the operator
        // never sees in storageError.
        sqlx::query::<Sqlite>(
            r#"UPDATE "attachments"
               SET "storageError"=?5,
                   "updatedAt"=CAST(strftime('%s','now') AS INTEGER)*1000
               WHERE "id"=?1
                 AND "accountId" IS ?2
                 AND "path"=?3
                 AND "storageState"=?4"#,
        )
        .bind(state.id)
        .bind(state.account_id)
        .bind(&state.path)
        .bind(expected_state)
        .bind(message)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(db)
    }

    async fn hard_delete(&self, state: &AttachmentState, expected_state: &str) -> AppResult<()> {
        sqlx::query::<Sqlite>(
            r#"DELETE FROM "attachments"
               WHERE "id"=?1
                 AND "accountId" IS ?2
                 AND "path"=?3
                 AND "storageState"=?4"#,
        )
        .bind(state.id)
        .bind(state.account_id)
        .bind(&state.path)
        .bind(expected_state)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(db)
    }
}

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite attachment jobs", error.to_string())
}
