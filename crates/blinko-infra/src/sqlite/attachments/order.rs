use super::repository::db_error;
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::attachment_order::{AttachmentOrder, AttachmentOrderRepository, validate_order},
};
use sqlx::SqlitePool;
#[derive(Clone)]
pub struct SqliteAttachmentOrder {
    pool: SqlitePool,
}
impl SqliteAttachmentOrder {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
    pub async fn reorder_for_note(
        &self,
        actor: i64,
        note: i64,
        updates: &[AttachmentOrder],
    ) -> AppResult<()> {
        self.apply(actor, Some(note), updates).await
    }
    async fn apply(
        &self,
        actor: i64,
        note: Option<i64>,
        updates: &[AttachmentOrder],
    ) -> AppResult<()> {
        validate_order(updates)?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        for u in updates {
            let rows:Vec<(i64,Option<i64>,Option<i64>)>=sqlx::query_as("SELECT id,\"noteId\",\"accountId\" FROM attachments WHERE path=?1 AND \"storageState\"='ready' AND type<>'folder'").bind(&u.path).fetch_all(&mut *tx).await.map_err(db_error)?;
            if rows.len() != 1 {
                return Err(AppError::NotFound(
                    "attachment not found or ambiguous".into(),
                ));
            }
            let (id, primary, owner) = rows[0];
            let memberships:Vec<i64>=sqlx::query_scalar("SELECT note_id FROM note_attachments WHERE attachment_id=?1 UNION SELECT \"noteId\" FROM attachments WHERE id=?1 AND \"noteId\" IS NOT NULL").bind(id).fetch_all(&mut *tx).await.map_err(db_error)?;
            if note.is_none() && memberships.len() > 1 {
                return Err(AppError::InvalidInput(
                    "note_id is required for multiple memberships".into(),
                ));
            }
            let selected = note.or(primary).or(memberships.first().copied());
            if let Some(n) = selected {
                if !memberships.contains(&n) {
                    return Err(AppError::NotFound("attachment not linked".into()));
                }
                let editable:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes n WHERE n.id=?1 AND (n.\"accountId\"=?2 OR EXISTS(SELECT 1 FROM \"noteInternalShare\" s WHERE s.\"noteId\"=n.id AND s.\"accountId\"=?2 AND s.\"canEdit\")))").bind(n).bind(actor).fetch_one(&mut *tx).await.map_err(db_error)?;
                if !editable {
                    return Err(AppError::NotFound("note not found".into()));
                }
                sqlx::query("INSERT INTO note_attachments(note_id,attachment_id,sort_order) VALUES(?1,?2,?3) ON CONFLICT(note_id,attachment_id) DO UPDATE SET sort_order=excluded.sort_order").bind(n).bind(id).bind(u.sort_order).execute(&mut *tx).await.map_err(db_error)?;
            } else if owner != Some(actor) {
                return Err(AppError::NotFound("attachment not found".into()));
            }
            if note.is_none() {
                sqlx::query("UPDATE attachments SET \"sortOrder\"=?2,\"updatedAt\"=(CAST(strftime('%s','now') AS INTEGER)*1000) WHERE id=?1").bind(id).bind(u.sort_order).execute(&mut *tx).await.map_err(db_error)?;
            }
        }
        tx.commit().await.map_err(db_error)?;
        Ok(())
    }
}
#[async_trait]
impl AttachmentOrderRepository for SqliteAttachmentOrder {
    async fn reorder(&self, actor: i64, updates: &[AttachmentOrder]) -> AppResult<()> {
        self.apply(actor, None, updates).await
    }
}
