use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::attachment_order::{AttachmentOrder, AttachmentOrderRepository},
};
use sqlx::{PgPool, Row};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone)]
pub struct PostgresAttachmentOrder {
    pool: PgPool,
}
impl PostgresAttachmentOrder {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn reorder_for_note(
        &self,
        actor: i64,
        note_id: i64,
        updates: &[AttachmentOrder],
    ) -> AppResult<()> {
        blinko_core::application::attachment_order::validate_order(updates)?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let note: i32 = note_id
            .try_into()
            .map_err(|_| AppError::InvalidInput("invalid note".into()))?;
        let owner: Option<i32> =
            sqlx::query_scalar(r#"SELECT "accountId" FROM notes WHERE id=$1 FOR UPDATE"#)
                .bind(note)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?
                .flatten();
        let editable:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "noteInternalShare" WHERE "noteId"=$1 AND "accountId"::bigint=$2 AND "canEdit")"#).bind(note).bind(actor).fetch_one(&mut *tx).await.map_err(db)?;
        if owner.map(i64::from) != Some(actor) && !editable {
            return Err(AppError::NotFound("note not found".into()));
        }
        let paths: Vec<&str> = updates.iter().map(|u| u.path.as_str()).collect();
        let rows:Vec<(i32,String,i32)>=sqlx::query_as(r#"SELECT a.id,a.path,a."sortOrder" FROM attachments a WHERE a.path=ANY($1) AND a."storageState"='ready' AND a.type<>'folder' AND (a."noteId"=$2 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=$2 AND na.attachment_id=a.id)) ORDER BY a.id FOR UPDATE OF a"#).bind(&paths).bind(note).fetch_all(&mut *tx).await.map_err(db)?;
        let mut by_path = BTreeMap::new();
        for (id, path, sort) in rows {
            if by_path.insert(path, (id, sort)).is_some() {
                return Err(AppError::InvalidInput(
                    "attachment path is ambiguous".into(),
                ));
            }
        }
        if by_path.len() != updates.len() {
            return Err(AppError::NotFound("attachment not found".into()));
        }
        for update in updates {
            sqlx::query("INSERT INTO note_attachments(note_id,attachment_id,sort_order) VALUES($1,$2,$3) ON CONFLICT(note_id,attachment_id) DO UPDATE SET sort_order=excluded.sort_order")
                .bind(note).bind(by_path[&update.path].0).bind(update.sort_order).execute(&mut *tx).await.map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }
}
fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("attachment order", e.to_string())
}
#[async_trait]
impl AttachmentOrderRepository for PostgresAttachmentOrder {
    async fn reorder(&self, actor: i64, updates: &[AttachmentOrder]) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let paths: Vec<&str> = updates.iter().map(|u| u.path.as_str()).collect();
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        // Match note-save lock order: generation barrier, notes, attachments.
        let linked_notes: Vec<i32> = sqlx::query_scalar(
            r#"SELECT DISTINCT "noteId" FROM attachments WHERE path=ANY($1) AND "noteId" IS NOT NULL ORDER BY "noteId""#,
        ).bind(&paths).fetch_all(&mut *tx).await.map_err(db)?;
        for note in &linked_notes {
            sqlx::query("SELECT id FROM notes WHERE id=$1 FOR UPDATE")
                .bind(note)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        let ambiguous: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments a WHERE a.path=ANY($1) AND (SELECT count(DISTINCT note_id) FROM (SELECT na.note_id FROM note_attachments na WHERE na.attachment_id=a.id UNION SELECT a.\"noteId\" WHERE a.\"noteId\" IS NOT NULL) memberships)>1)")
            .bind(&paths).fetch_one(&mut *tx).await.map_err(db)?;
        if ambiguous {
            return Err(AppError::InvalidInput(
                "note_id is required to reorder an attachment referenced by multiple notes".into(),
            ));
        }
        let rows=sqlx::query(r#"SELECT id,path,"noteId","accountId" FROM attachments WHERE path=ANY($1) AND "storageState"='ready' AND type<>'folder' ORDER BY id FOR UPDATE"#).bind(&paths).fetch_all(&mut *tx).await.map_err(db)?;
        if rows.len() != updates.len() {
            return Err(AppError::NotFound(
                "attachment not found or path is ambiguous".into(),
            ));
        }
        let mut by_path = BTreeMap::new();
        let mut notes = BTreeSet::new();
        for r in &rows {
            let path: String = r.get("path");
            if by_path.insert(path, r.get::<i32, _>("id")).is_some() {
                return Err(AppError::InvalidInput(
                    "attachment path is ambiguous".into(),
                ));
            }
            let note: Option<i32> = r.get("noteId");
            if let Some(n) = note {
                if !linked_notes.contains(&n) {
                    return Err(AppError::unavailable(
                        "attachment order",
                        "attachment link changed; retry",
                    ));
                }
                notes.insert(n);
            } else if r.get::<Option<i32>, _>("accountId").map(i64::from) != Some(actor) {
                return Err(AppError::NotFound("attachment not found".into()));
            }
        }
        for note in notes {
            let owner: Option<i32> =
                sqlx::query_scalar(r#"SELECT "accountId" FROM notes WHERE id=$1 FOR UPDATE"#)
                    .bind(note)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db)?
                    .flatten();
            if owner.map(i64::from) != Some(actor) {
                let editable:Option<bool>=sqlx::query_scalar(r#"SELECT "canEdit" FROM "noteInternalShare" WHERE "noteId"=$1 AND "accountId"::bigint=$2 FOR SHARE"#).bind(note).bind(actor).fetch_optional(&mut *tx).await.map_err(db)?;
                if editable != Some(true) {
                    return Err(AppError::NotFound("attachment not found".into()));
                }
            }
        }
        for update in updates {
            sqlx::query(r#"UPDATE attachments SET "sortOrder"=$2,"updatedAt"=now() WHERE id=$1"#)
                .bind(by_path[&update.path])
                .bind(update.sort_order)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        // Legacy callers order only the historical primary membership.
        for update in updates {
            sqlx::query(r#"INSERT INTO note_attachments(note_id,attachment_id,sort_order) SELECT "noteId",id,$2 FROM attachments WHERE id=$1 AND "noteId" IS NOT NULL ON CONFLICT(note_id,attachment_id) DO UPDATE SET sort_order=excluded.sort_order"#).bind(by_path[&update.path]).bind(update.sort_order).execute(&mut *tx).await.map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }
}
