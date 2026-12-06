//! SQLite attachment catalog with durable storage relocation journals.
use async_trait::async_trait;
use blinko_contract::jobs::{attachment_object_cleanup_job, attachment_object_delete_job};
use blinko_core::{
    AppError, AppResult,
    domain::attachment::{Attachment, AttachmentAccess, AttachmentLocationUpdate, NewAttachment},
    ports::attachments::AttachmentRepository,
};

use sqlx::{FromRow, SqlitePool};

const ATTACHMENT_COLUMNS: &str = r#"
    "id",
    "isShare" AS is_share,
    "sharePassword" AS share_password,
    "name",
    "path",
    CAST("size" AS TEXT) AS size,
    "type" AS attachment_type,
    "noteId" AS note_id,
    "accountId" AS account_id,
    "sortOrder" AS sort_order,
    "createdAt" AS created_at_millis,
    "updatedAt" AS updated_at_millis,
    "perfixPath" AS prefix_path,
    "depth",
    "metadata"
"#;

const ATTACHMENT_COLUMNS_A: &str = r#"
    a."id",
    a."isShare" AS is_share,
    a."sharePassword" AS share_password,
    a."name",
    a."path",
    CAST(a."size" AS TEXT) AS size,
    a."type" AS attachment_type,
    a."noteId" AS note_id,
    a."accountId" AS account_id,
    a."sortOrder" AS sort_order,
    a."createdAt" AS created_at_millis,
    a."updatedAt" AS updated_at_millis,
    a."perfixPath" AS prefix_path,
    a."depth",
    a."metadata"
"#;

#[derive(Clone, Debug)]
pub struct SqliteAttachmentRepository {
    pool: SqlitePool,
}

impl SqliteAttachmentRepository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl AttachmentRepository for SqliteAttachmentRepository {
    async fn create_owned(
        &self,
        account_id: i64,
        attachment: &NewAttachment,
    ) -> AppResult<Option<Attachment>> {
        let account_id = pg_id(account_id, "account")?;
        let note_id = attachment.note_id.map(|id| pg_id(id, "note")).transpose()?;
        let size = attachment.size.to_string();

        let sql = if note_id.is_some() {
            format!(
                r#"
                INSERT INTO "attachments"
                    ("name", "path", "size", "type", "noteId", "accountId",
                     "perfixPath", "depth", "metadata", "storageState", "updatedAt")
                SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'ready', (CAST(strftime('%s','now') AS INTEGER)*1000)
                FROM "notes"
                WHERE "id" = ?5 AND "accountId" = ?6
                RETURNING {ATTACHMENT_COLUMNS}
                "#
            )
        } else {
            format!(
                r#"
                INSERT INTO "attachments"
                    ("name", "path", "size", "type", "noteId", "accountId",
                     "perfixPath", "depth", "metadata", "storageState", "updatedAt")
                VALUES (?1, ?2, ?3, ?4, NULL, ?6, ?7, ?8, ?9, 'ready', (CAST(strftime('%s','now') AS INTEGER)*1000))
                RETURNING {ATTACHMENT_COLUMNS}
                "#
            )
        };

        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(&attachment.name)
            .bind(&attachment.path)
            .bind(size)
            .bind(&attachment.attachment_type)
            .bind(note_id)
            .bind(account_id)
            .bind(&attachment.prefix_path)
            .bind(attachment.depth)
            .bind(
                attachment
                    .metadata
                    .as_ref()
                    .map(serde_json::Value::to_string),
            )
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(db_error)
    }

    async fn create_pending_owned(
        &self,
        account_id: i64,
        attachment: &NewAttachment,
    ) -> AppResult<Option<i64>> {
        let account_id = pg_id(account_id, "account")?;
        let note_id = attachment.note_id.map(|id| pg_id(id, "note")).transpose()?;
        let size = attachment.size.to_string();
        let sql = if note_id.is_some() {
            r#"
            INSERT INTO "attachments"
                ("name", "path", "size", "type", "noteId", "accountId",
                 "perfixPath", "depth", "metadata", "storageState", "updatedAt")
            SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', (CAST(strftime('%s','now') AS INTEGER)*1000)
            FROM "notes"
            WHERE "id" = ?5 AND "accountId" = ?6
            RETURNING "id"
            "#
        } else {
            r#"
            INSERT INTO "attachments"
                ("name", "path", "size", "type", "noteId", "accountId",
                 "perfixPath", "depth", "metadata", "storageState", "updatedAt")
            VALUES (?1, ?2, ?3, ?4, NULL, ?6, ?7, ?8, ?9, 'pending', (CAST(strftime('%s','now') AS INTEGER)*1000))
            RETURNING "id"
            "#
        };

        sqlx::query_scalar::<_, i64>(sql)
            .bind(&attachment.name)
            .bind(&attachment.path)
            .bind(size)
            .bind(&attachment.attachment_type)
            .bind(note_id)
            .bind(account_id)
            .bind(&attachment.prefix_path)
            .bind(attachment.depth)
            .bind(
                attachment
                    .metadata
                    .as_ref()
                    .map(serde_json::Value::to_string),
            )
            .fetch_optional(&self.pool)
            .await
            .map_err(db_error)
    }

    async fn mark_ready_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        size: u64,
    ) -> AppResult<Option<Attachment>> {
        let sql = format!(
            r#"
            UPDATE "attachments" AS a
            SET
                "size" = ?3,
                "storageState" = 'ready',
                "storageError" = NULL,
                "updatedAt" = (CAST(strftime('%s','now') AS INTEGER)*1000)
            WHERE a."id" = ?1
              AND a."accountId" = ?2
              AND a."storageState" = 'pending'
            RETURNING {ATTACHMENT_COLUMNS}
            "#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(pg_id(attachment_id, "attachment")?)
            .bind(pg_id(account_id, "account")?)
            .bind(size.to_string())
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(db_error)
    }

    async fn mark_failed_and_enqueue_cleanup(
        &self,
        account_id: i64,
        attachment_id: i64,
        reason: &str,
    ) -> AppResult<bool> {
        let account_id = pg_id(account_id, "account")?;
        let attachment_id = pg_id(attachment_id, "attachment")?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let path: Option<String> = sqlx::query_scalar(
            r#"
            UPDATE "attachments"
            SET
                "storageState" = 'failed',
                "storageError" = ?3,
                "updatedAt" = (CAST(strftime('%s','now') AS INTEGER)*1000)
            WHERE "id" = ?1
              AND "accountId" = ?2
              AND "storageState" <> 'delete_pending'
            RETURNING "path"
            "#,
        )
        .bind(attachment_id)
        .bind(account_id)
        .bind(reason)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;

        let Some(path) = path else {
            tx.rollback().await.map_err(db_error)?;
            return Ok(false);
        };
        let job = attachment_object_cleanup_job(attachment_id, Some(account_id), path, reason);
        enqueue_job_with_options(
            &mut tx,
            &job,
            &EnqueueOptions::idempotent(format!("{}:{}", job.kind, attachment_id)),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn find_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
    ) -> AppResult<Option<Attachment>> {
        let sql = format!(
            r#"
            SELECT {ATTACHMENT_COLUMNS_A}
            FROM "attachments" a
            WHERE a."id" = ?1
              AND a."storageState" = 'ready'
              AND {OWNED_PREDICATE}
            "#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(pg_id(attachment_id, "attachment")?)
            .bind(pg_id(account_id, "account")?)
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(db_error)
    }

    async fn find_owned_by_path(
        &self,
        account_id: i64,
        path: &str,
    ) -> AppResult<Option<Attachment>> {
        let sql = format!(
            r#"
            SELECT {ATTACHMENT_COLUMNS_A}
            FROM "attachments" a
            WHERE {PATH_PREDICATE}
              AND a."storageState" = 'ready'
              AND {OWNED_PREDICATE}
            ORDER BY a."id" ASC
            LIMIT 1
            "#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(path)
            .bind(pg_id(account_id, "account")?)
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(db_error)
    }

    async fn find_readable(
        &self,
        account: i64,
        attachment_id: i64,
    ) -> AppResult<Option<Attachment>> {
        let sql = format!(
            r#"SELECT {ATTACHMENT_COLUMNS_A} FROM attachments a LEFT JOIN notes n ON (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) WHERE a.id=?1 AND a."storageState"='ready' AND (a."accountId"=?2 OR n."accountId"=?2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"=n.id AND s."accountId"=?2)) ORDER BY n.id LIMIT 1"#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(pg_id(attachment_id, "attachment")?)
            .bind(account)
            .fetch_optional(&self.pool)
            .await
            .map(|r| r.map(Into::into))
            .map_err(db_error)
    }

    async fn find_readable_by_path(
        &self,
        account: i64,
        path: &str,
    ) -> AppResult<Option<Attachment>> {
        let sql = format!(
            r#"SELECT {ATTACHMENT_COLUMNS_A} FROM "attachments" a LEFT JOIN "notes" n ON (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) WHERE {PATH_PREDICATE} AND a."storageState"='ready' AND (a."accountId"=?2 OR n."accountId"=?2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"=n."id" AND s."accountId"=?2)) ORDER BY a."id" LIMIT 1"#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(path)
            .bind(account)
            .fetch_optional(&self.pool)
            .await
            .map(|r| r.map(Into::into))
            .map_err(db_error)
    }
    async fn find_access_by_path(&self, path: &str) -> AppResult<Option<AttachmentAccess>> {
        let sql = format!(
            r#"
            SELECT
                {ATTACHMENT_COLUMNS_A},
                n."accountId" AS note_account_id,
                (COALESCE(n."isShare", false) AND NOT COALESCE(n."isRecycle",false)
                 AND COALESCE(n."sharePassword",'')='' AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">(CAST(strftime('%s','now') AS INTEGER)*1000))
                 AND COALESCE(n."shareMaxView",0)<=0) AS note_is_share
            FROM "attachments" a
            LEFT JOIN notes n ON n.id=(SELECT nx.id FROM notes nx WHERE nx.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=nx.id AND na.attachment_id=a.id) ORDER BY (COALESCE(nx."isShare",0) AND NOT COALESCE(nx."isRecycle",0) AND COALESCE(nx."sharePassword",'')='' AND (nx."shareExpiryDate" IS NULL OR nx."shareExpiryDate"> (CAST(strftime('%s','now') AS INTEGER)*1000)) AND COALESCE(nx."shareMaxView",0)<=0) DESC,nx.id LIMIT 1)
            WHERE {PATH_PREDICATE}
              AND a."storageState" = 'ready'
            ORDER BY a."id" ASC
            LIMIT 1
            "#
        );
        sqlx::query_as::<_, AttachmentAccessRow>(&sql)
            .bind(path)
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(db_error)
    }

    async fn path_has_any_record(&self, path: &str) -> AppResult<bool> {
        sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM attachments WHERE path=?1) OR EXISTS(SELECT 1 FROM file_operations WHERE (source_path=?1 AND state='completed') OR (state='pending' AND ?1 IN (source_path,target_path)))"#)
            .bind(path)
            .fetch_one(&self.pool)
            .await
            .map_err(db_error)
    }

    async fn list_for_note(&self, account_id: i64, note_id: i64) -> AppResult<Vec<Attachment>> {
        let sql = format!(
            r#"
            SELECT {columns}
            FROM "attachments" a
            WHERE (a."noteId" = ?1 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=?1 AND na.attachment_id=a.id))
              AND a."storageState" = 'ready'
              AND EXISTS (
                    SELECT 1 FROM "notes" n
                    WHERE n.id=?1 AND (n."accountId"=?2 OR EXISTS(SELECT 1 FROM "noteInternalShare" ns WHERE ns."noteId"=n.id AND ns."accountId"=?2))
                  )
            ORDER BY COALESCE((SELECT sort_order FROM note_attachments na WHERE na.note_id=?1 AND na.attachment_id=a.id),a."sortOrder") ASC, a."id" ASC
            "#,
            columns = ATTACHMENT_COLUMNS_A.replace("a.\"noteId\" AS note_id", "?1 AS note_id").replace("a.\"sortOrder\" AS sort_order", "COALESCE((SELECT sort_order FROM note_attachments na WHERE na.note_id=?1 AND na.attachment_id=a.id),a.\"sortOrder\") AS sort_order")
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(pg_id(note_id, "note")?)
            .bind(pg_id(account_id, "account")?)
            .fetch_all(&self.pool)
            .await
            .map(|rows| rows.into_iter().map(Into::into).collect())
            .map_err(db_error)
    }

    async fn list_browser_owned(&self, account_id: i64) -> AppResult<Vec<Attachment>> {
        let sql = format!(
            r#"
            SELECT {ATTACHMENT_COLUMNS_A}
            FROM "attachments" a
            WHERE a."storageState" = 'ready'
              AND (
                a."accountId" = ?1
                OR EXISTS (
                    SELECT 1 FROM "notes" n
                    WHERE n."id" = a."noteId" AND n."accountId" = ?1
                )
            )
            ORDER BY a."sortOrder" ASC, a."updatedAt" DESC, a."id" ASC
            "#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(pg_id(account_id, "account")?)
            .fetch_all(&self.pool)
            .await
            .map(|rows| rows.into_iter().map(Into::into).collect())
            .map_err(db_error)
    }

    async fn list_prefix_owned(
        &self,
        account_id: i64,
        prefix_path: &str,
    ) -> AppResult<Vec<Attachment>> {
        let sql = format!(
            r#"
            SELECT {ATTACHMENT_COLUMNS_A}
            FROM "attachments" a
            WHERE a."storageState" = 'ready'
              AND {OWNED_PREDICATE}
              AND (
                    a."perfixPath" = ?1
                    OR a."perfixPath" LIKE ?1 || ',%'
                  )
            ORDER BY a."depth" ASC NULLS FIRST, a."id" ASC
            "#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(prefix_path)
            .bind(pg_id(account_id, "account")?)
            .fetch_all(&self.pool)
            .await
            .map(|rows| rows.into_iter().map(Into::into).collect())
            .map_err(db_error)
    }

    async fn find_many_owned(&self, account_id: i64, ids: &[i64]) -> AppResult<Vec<Attachment>> {
        let mut result = Vec::new();
        for id in ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
        {
            if let Some(a) = self.find_owned(account_id, id).await? {
                result.push(a);
            }
        }
        Ok(result)
    }

    async fn attach_paths_to_note(
        &self,
        account_id: i64,
        note_id: i64,
        paths: &[String],
    ) -> AppResult<Vec<Attachment>> {
        let account = pg_id(account_id, "account")?;
        let note = pg_id(note_id, "note")?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let owns: Option<i64> =
            sqlx::query_scalar(r#"SELECT id FROM notes WHERE id=?1 AND "accountId"=?2"#)
                .bind(note)
                .bind(account)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?;
        if owns.is_none() {
            return Err(AppError::NotFound("note not found".into()));
        }
        link_paths_in_transaction(&mut tx, account, note, paths).await?;
        tx.commit().await.map_err(db_error)?;
        self.list_for_note(account_id, note_id).await
    }

    async fn relocate_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        update: &AttachmentLocationUpdate,
        storage: &dyn blinko_core::ports::storage::ObjectStorage,
    ) -> AppResult<Option<Attachment>> {
        super::relocation::relocate(self, &self.pool, account_id, attachment_id, update, storage)
            .await
    }

    async fn update_location_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        update: &AttachmentLocationUpdate,
    ) -> AppResult<Option<Attachment>> {
        let Some(current) = self.find_owned(account_id, attachment_id).await? else {
            return Ok(None);
        };
        if current.path != update.path {
            return Err(AppError::InvalidInput(
                "use durable relocation to change attachment paths".into(),
            ));
        }
        let sql = format!(
            r#"
            UPDATE "attachments" AS a
            SET
                "name" = ?3,
                "path" = ?4,
                "perfixPath" = ?5,
                "depth" = ?6,
                "updatedAt" = (CAST(strftime('%s','now') AS INTEGER)*1000)
            WHERE a."id" = ?1
              AND a."storageState" = 'ready'
              AND {OWNED_PREDICATE}
            RETURNING {ATTACHMENT_COLUMNS}
            "#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(pg_id(attachment_id, "attachment")?)
            .bind(pg_id(account_id, "account")?)
            .bind(&update.name)
            .bind(&update.path)
            .bind(&update.prefix_path)
            .bind(update.depth)
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(db_error)
    }

    async fn request_delete_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        reason: &str,
    ) -> AppResult<Option<Attachment>> {
        let account_id = pg_id(account_id, "account")?;
        let attachment_id = pg_id(attachment_id, "attachment")?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let sql = format!(
            r#"
            UPDATE "attachments" AS a
            SET
                "storageState" = 'delete_pending',
                "storageError" = NULL,
                "deletedAt" = (CAST(strftime('%s','now') AS INTEGER)*1000),
                "updatedAt" = (CAST(strftime('%s','now') AS INTEGER)*1000)
            WHERE a."id" = ?1
              AND a."storageState" = 'ready'
              AND {OWNED_PREDICATE}
            RETURNING {ATTACHMENT_COLUMNS}
            "#
        );
        let attachment = sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(attachment_id)
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;

        let Some(attachment) = attachment else {
            tx.rollback().await.map_err(db_error)?;
            return Ok(None);
        };
        let attachment: Attachment = attachment.into();
        let job = attachment_object_delete_job(
            attachment.id,
            attachment.account_id,
            attachment.path.clone(),
            reason,
        );
        enqueue_job_with_options(
            &mut tx,
            &job,
            &EnqueueOptions::idempotent(format!("{}:{}", job.kind, attachment_id)),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(Some(attachment))
    }

    async fn request_delete_many_owned(
        &self,
        account: i64,
        ids: &[i64],
        reason: &str,
    ) -> AppResult<u64> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let mut count = 0;
        for id in ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
        {
            let sql = format!(
                "UPDATE attachments AS a SET \"storageState\"='delete_pending',\"deletedAt\"={NOW},\"updatedAt\"={NOW} WHERE id=?1 AND {OWNED_PREDICATE} AND \"storageState\"='ready' RETURNING {ATTACHMENT_COLUMNS}"
            );
            if let Some(row) = sqlx::query_as::<_, AttachmentRow>(&sql)
                .bind(id)
                .bind(account)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?
            {
                let a: Attachment = row.into();
                let job = attachment_object_delete_job(a.id, a.account_id, a.path, reason);
                enqueue_job_with_options(
                    &mut tx,
                    &job,
                    &EnqueueOptions::idempotent(format!("{}:{}", job.kind, id)),
                )
                .await?;
                count += 1;
            }
        }
        tx.commit().await.map_err(db_error)?;
        Ok(count)
    }
}

// Match catalog paths exactly. A completed journal row is only a historical
// identity when no current catalog row or conflicting historical owner uses it.
// Pending intents must never publish aliases before catalog publication commits.
const PATH_PREDICATE: &str = r#"
(a.path=?1 OR (
    NOT EXISTS(SELECT 1 FROM attachments current WHERE current.path=?1)
    AND EXISTS(SELECT 1 FROM file_operations f WHERE f.source_path=?1
               AND f.state='completed' AND f.attachment_id=a.id)
    AND NOT EXISTS(SELECT 1 FROM file_operations conflict WHERE conflict.source_path=?1
                   AND conflict.state='completed' AND conflict.attachment_id<>a.id)
))
"#;

const OWNED_PREDICATE: &str = r#"
(
    a."accountId" = ?2
    OR EXISTS (
        SELECT 1 FROM "notes" n
        WHERE (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND n."accountId" = ?2
    )
)
"#;

#[derive(Debug, FromRow)]
struct AttachmentRow {
    id: i64,
    is_share: bool,
    share_password: String,
    name: String,
    path: String,
    size: String,
    attachment_type: String,
    note_id: Option<i64>,
    account_id: Option<i64>,
    sort_order: i32,
    created_at_millis: i64,
    updated_at_millis: i64,
    prefix_path: Option<String>,
    depth: Option<i32>,
    metadata: Option<String>,
}

impl From<AttachmentRow> for Attachment {
    fn from(row: AttachmentRow) -> Self {
        Self {
            id: row.id,
            is_share: row.is_share,
            share_password: row.share_password,
            name: row.name,
            path: row.path,
            size: row.size,
            attachment_type: row.attachment_type,
            note_id: row.note_id,
            account_id: row.account_id,
            sort_order: row.sort_order,
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
            prefix_path: row.prefix_path,
            depth: row.depth,
            metadata: row.metadata.and_then(|v| serde_json::from_str(&v).ok()),
        }
    }
}

#[derive(Debug, FromRow)]
struct AttachmentAccessRow {
    id: i64,
    is_share: bool,
    share_password: String,
    name: String,
    path: String,
    size: String,
    attachment_type: String,
    note_id: Option<i64>,
    account_id: Option<i64>,
    sort_order: i32,
    created_at_millis: i64,
    updated_at_millis: i64,
    prefix_path: Option<String>,
    depth: Option<i32>,
    metadata: Option<String>,
    note_account_id: Option<i64>,
    note_is_share: bool,
}

impl From<AttachmentAccessRow> for AttachmentAccess {
    fn from(row: AttachmentAccessRow) -> Self {
        Self {
            attachment: Attachment {
                id: row.id,
                is_share: row.is_share,
                share_password: row.share_password,
                name: row.name,
                path: row.path,
                size: row.size,
                attachment_type: row.attachment_type,
                note_id: row.note_id,
                account_id: row.account_id,
                sort_order: row.sort_order,
                created_at_millis: row.created_at_millis,
                updated_at_millis: row.updated_at_millis,
                prefix_path: row.prefix_path,
                depth: row.depth,
                metadata: row.metadata.and_then(|v| serde_json::from_str(&v).ok()),
            },
            note_account_id: row.note_account_id,
            note_is_share: row.note_is_share,
        }
    }
}

pub(super) fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite attachments", error.to_string())
}

fn pg_id(id: i64, _kind: &str) -> AppResult<i64> {
    Ok(id)
}

const NOW: &str = "(CAST(strftime('%s','now') AS INTEGER)*1000)";
struct EnqueueOptions {
    key: String,
}
impl EnqueueOptions {
    fn idempotent(key: String) -> Self {
        Self { key }
    }
}
async fn enqueue_job_with_options(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    job: &blinko_contract::jobs::JobSpec,
    options: &EnqueueOptions,
) -> AppResult<()> {
    sqlx::query("INSERT INTO jobs(kind,payload,payload_version,idempotency_key) VALUES(?1,?2,?3,?4) ON CONFLICT(idempotency_key) DO NOTHING")
        .bind(&job.kind).bind(job.payload.to_string()).bind(1_i64).bind(&options.key).execute(&mut **tx).await.map_err(db_error)?;
    Ok(())
}

pub(crate) async fn link_paths_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    account: i64,
    note: i64,
    paths: &[String],
) -> AppResult<()> {
    for (position, path) in paths.iter().enumerate() {
        let sql = format!(
            "SELECT a.id FROM attachments a WHERE (('/api/v2/resources/'||a.id||'/content')=?1 OR {PATH_PREDICATE}) AND a.\"storageState\"='ready' AND a.type<>'folder' AND {OWNED_PREDICATE}"
        );
        let ids: Vec<i64> = sqlx::query_scalar(&sql)
            .bind(path)
            .bind(account)
            .fetch_all(&mut *connection)
            .await
            .map_err(db_error)?;
        if ids.len() != 1 {
            return Err(AppError::NotFound(
                "attachment not found or not ready".into(),
            ));
        }
        sqlx::query("INSERT INTO note_attachments(note_id,attachment_id,sort_order) VALUES(?1,?2,?3) ON CONFLICT(note_id,attachment_id) DO UPDATE SET sort_order=excluded.sort_order").bind(note).bind(ids[0]).bind(position as i64).execute(&mut *connection).await.map_err(db_error)?;
        sqlx::query("UPDATE attachments SET \"noteId\"=COALESCE(\"noteId\",?1) WHERE id=?2")
            .bind(note)
            .bind(ids[0])
            .execute(&mut *connection)
            .await
            .map_err(db_error)?;
    }
    Ok(())
}
