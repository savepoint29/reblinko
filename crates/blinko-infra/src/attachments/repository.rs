use async_trait::async_trait;
use blinko_contract::jobs::{attachment_object_cleanup_job, attachment_object_delete_job};
use blinko_core::{
    AppError, AppResult,
    domain::attachment::{Attachment, AttachmentAccess, AttachmentLocationUpdate, NewAttachment},
    ports::attachments::AttachmentRepository,
};
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::jobs::{EnqueueOptions, enqueue_job_with_options};

const ATTACHMENT_COLUMNS: &str = r#"
    "id",
    "isShare" AS is_share,
    "sharePassword" AS share_password,
    "name",
    "path",
    "size"::TEXT AS size,
    "type" AS attachment_type,
    "noteId" AS note_id,
    "accountId" AS account_id,
    "sortOrder" AS sort_order,
    (EXTRACT(EPOCH FROM "createdAt") * 1000)::BIGINT AS created_at_millis,
    (EXTRACT(EPOCH FROM "updatedAt") * 1000)::BIGINT AS updated_at_millis,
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
    a."size"::TEXT AS size,
    a."type" AS attachment_type,
    a."noteId" AS note_id,
    a."accountId" AS account_id,
    a."sortOrder" AS sort_order,
    (EXTRACT(EPOCH FROM a."createdAt") * 1000)::BIGINT AS created_at_millis,
    (EXTRACT(EPOCH FROM a."updatedAt") * 1000)::BIGINT AS updated_at_millis,
    a."perfixPath" AS prefix_path,
    a."depth",
    a."metadata"
"#;

#[derive(Clone, Debug)]
pub struct PostgresAttachmentRepository {
    pool: PgPool,
}

impl PostgresAttachmentRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl AttachmentRepository for PostgresAttachmentRepository {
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
                SELECT $1, $2, $3::NUMERIC, $4, $5, $6, $7, $8, $9, 'ready', now()
                FROM "notes"
                WHERE "id" = $5 AND "accountId" = $6
                RETURNING {ATTACHMENT_COLUMNS}
                "#
            )
        } else {
            format!(
                r#"
                INSERT INTO "attachments"
                    ("name", "path", "size", "type", "noteId", "accountId",
                     "perfixPath", "depth", "metadata", "storageState", "updatedAt")
                VALUES ($1, $2, $3::NUMERIC, $4, NULL, $6, $7, $8, $9, 'ready', now())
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
            .bind(&attachment.metadata)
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
            SELECT $1, $2, $3::NUMERIC, $4, $5, $6, $7, $8, $9, 'pending', now()
            FROM "notes"
            WHERE "id" = $5 AND "accountId" = $6
            RETURNING "id"
            "#
        } else {
            r#"
            INSERT INTO "attachments"
                ("name", "path", "size", "type", "noteId", "accountId",
                 "perfixPath", "depth", "metadata", "storageState", "updatedAt")
            VALUES ($1, $2, $3::NUMERIC, $4, NULL, $6, $7, $8, $9, 'pending', now())
            RETURNING "id"
            "#
        };

        sqlx::query_scalar::<_, i32>(sql)
            .bind(&attachment.name)
            .bind(&attachment.path)
            .bind(size)
            .bind(&attachment.attachment_type)
            .bind(note_id)
            .bind(account_id)
            .bind(&attachment.prefix_path)
            .bind(attachment.depth)
            .bind(&attachment.metadata)
            .fetch_optional(&self.pool)
            .await
            .map(|id| id.map(i64::from))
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
            UPDATE "attachments" a
            SET
                "size" = $3::NUMERIC,
                "storageState" = 'ready',
                "storageError" = NULL,
                "updatedAt" = now()
            WHERE a."id" = $1
              AND a."accountId" = $2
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
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let path: Option<String> = sqlx::query_scalar(
            r#"
            UPDATE "attachments"
            SET
                "storageState" = 'failed',
                "storageError" = $3,
                "updatedAt" = now()
            WHERE "id" = $1
              AND "accountId" = $2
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
        let job = attachment_object_cleanup_job(
            i64::from(attachment_id),
            Some(i64::from(account_id)),
            path,
            reason,
        );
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
            WHERE a."id" = $1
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
            r#"SELECT {ATTACHMENT_COLUMNS_A} FROM attachments a LEFT JOIN notes n ON (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) WHERE a.id=$1 AND a."storageState"='ready' AND (a."accountId"::bigint=$2 OR n."accountId"::bigint=$2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"=n.id AND s."accountId"::bigint=$2)) ORDER BY n.id LIMIT 1"#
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
            r#"SELECT {ATTACHMENT_COLUMNS_A} FROM "attachments" a LEFT JOIN "notes" n ON (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) WHERE {PATH_PREDICATE} AND a."storageState"='ready' AND (a."accountId"::bigint=$2 OR n."accountId"::bigint=$2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"=n."id" AND s."accountId"::bigint=$2)) ORDER BY a."id" LIMIT 1"#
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
                 AND COALESCE(n."sharePassword",'')='' AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now())
                 AND COALESCE(n."shareMaxView",0)<=0) AS note_is_share
            FROM "attachments" a
            LEFT JOIN LATERAL (SELECT n.* FROM notes n WHERE (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) ORDER BY (COALESCE(n."isShare",false) AND NOT COALESCE(n."isRecycle",false) AND COALESCE(n."sharePassword",'')='' AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now()) AND COALESCE(n."shareMaxView",0)<=0) DESC, n.id LIMIT 1) n ON true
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
        sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM attachments WHERE path=$1) OR EXISTS(SELECT 1 FROM file_operations WHERE (source_path=$1 AND state='completed') OR (state='pending' AND $1 IN (source_path,target_path)))"#)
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
            WHERE (a."noteId" = $1 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=a.id))
              AND a."storageState" = 'ready'
              AND EXISTS (
                    SELECT 1 FROM "notes" n
                    WHERE n.id=$1 AND (n."accountId"=$2 OR EXISTS(SELECT 1 FROM "noteInternalShare" ns WHERE ns."noteId"=n.id AND ns."accountId"=$2))
                  )
            ORDER BY COALESCE((SELECT sort_order FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=a.id),a."sortOrder") ASC, a."id" ASC
            "#,
            columns = ATTACHMENT_COLUMNS_A.replace("a.\"noteId\" AS note_id", "$1::int AS note_id").replace("a.\"sortOrder\" AS sort_order", "COALESCE((SELECT sort_order FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=a.id),a.\"sortOrder\") AS sort_order")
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
                a."accountId" = $1
                OR EXISTS (
                    SELECT 1 FROM "notes" n
                    WHERE n."id" = a."noteId" AND n."accountId" = $1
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
                    a."perfixPath" = $1
                    OR a."perfixPath" LIKE $1 || ',%'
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

    async fn find_many_owned(
        &self,
        account_id: i64,
        attachment_ids: &[i64],
    ) -> AppResult<Vec<Attachment>> {
        let ids = attachment_ids
            .iter()
            .map(|id| pg_id(*id, "attachment"))
            .collect::<AppResult<Vec<_>>>()?;
        let sql = format!(
            r#"
            SELECT {ATTACHMENT_COLUMNS_A}
            FROM "attachments" a
            WHERE a."id" = ANY($1)
              AND a."storageState" = 'ready'
              AND {OWNED_PREDICATE}
            ORDER BY a."id" ASC
            "#
        );
        sqlx::query_as::<_, AttachmentRow>(&sql)
            .bind(&ids)
            .bind(pg_id(account_id, "account")?)
            .fetch_all(&self.pool)
            .await
            .map(|rows| rows.into_iter().map(Into::into).collect())
            .map_err(db_error)
    }

    async fn attach_paths_to_note(
        &self,
        account_id: i64,
        note_id: i64,
        paths: &[String],
    ) -> AppResult<Vec<Attachment>> {
        let account = pg_id(account_id, "account")?;
        let note = pg_id(note_id, "note")?;
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        crate::tags::serialize_save(&mut tx, account).await?;
        let owns: Option<i32> =
            sqlx::query_scalar(r#"SELECT id FROM notes WHERE id=$1 AND "accountId"=$2 FOR UPDATE"#)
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
        let sql = format!(
            r#"
            UPDATE "attachments" a
            SET
                "name" = $3,
                "path" = $4,
                "perfixPath" = $5,
                "depth" = $6,
                "updatedAt" = now()
            WHERE a."id" = $1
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
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let sql = format!(
            r#"
            UPDATE "attachments" a
            SET
                "storageState" = 'delete_pending',
                "storageError" = NULL,
                "deletedAt" = now(),
                "updatedAt" = now()
            WHERE a."id" = $1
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
        account_id: i64,
        attachment_ids: &[i64],
        reason: &str,
    ) -> AppResult<u64> {
        let account_id = pg_id(account_id, "account")?;
        let ids = attachment_ids
            .iter()
            .map(|id| pg_id(*id, "attachment"))
            .collect::<AppResult<Vec<_>>>()?;
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let select_sql = format!(
            r#"
            SELECT {ATTACHMENT_COLUMNS_A}
            FROM "attachments" a
            WHERE a."id" = ANY($1)
              AND a."storageState" = 'ready'
              AND {OWNED_PREDICATE}
            ORDER BY a."id" ASC
            FOR UPDATE
            "#
        );
        let attachments = sqlx::query_as::<_, AttachmentRow>(&select_sql)
            .bind(&ids)
            .bind(account_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
        if attachments.is_empty() {
            tx.rollback().await.map_err(db_error)?;
            return Ok(0);
        }
        let selected_ids = attachments.iter().map(|row| row.id).collect::<Vec<_>>();
        sqlx::query(
            r#"
            UPDATE "attachments"
            SET
                "storageState" = 'delete_pending',
                "storageError" = NULL,
                "deletedAt" = now(),
                "updatedAt" = now()
            WHERE "id" = ANY($1)
            "#,
        )
        .bind(&selected_ids)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        for row in attachments {
            let attachment: Attachment = row.into();
            let attachment_id = attachment.id;
            let job = attachment_object_delete_job(
                attachment_id,
                attachment.account_id,
                attachment.path,
                reason,
            );
            enqueue_job_with_options(
                &mut tx,
                &job,
                &EnqueueOptions::idempotent(format!("{}:{}", job.kind, attachment_id)),
            )
            .await?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(u64::try_from(selected_ids.len()).unwrap_or(u64::MAX))
    }
}

// Match catalog paths exactly. A completed journal row is only a historical
// identity when no current catalog row or conflicting historical owner uses it.
// Pending intents must never publish aliases before catalog publication commits.
const PATH_PREDICATE: &str = r#"
(a.path=$1 OR (
    NOT EXISTS(SELECT 1 FROM attachments current WHERE current.path=$1)
    AND EXISTS(SELECT 1 FROM file_operations f WHERE f.source_path=$1
               AND f.state='completed' AND f.attachment_id=a.id)
    AND NOT EXISTS(SELECT 1 FROM file_operations conflict WHERE conflict.source_path=$1
                   AND conflict.state='completed' AND conflict.attachment_id<>a.id)
))
"#;

const OWNED_PREDICATE: &str = r#"
(
    a."accountId" = $2
    OR EXISTS (
        SELECT 1 FROM "notes" n
        WHERE (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND n."accountId" = $2
    )
)
"#;

#[derive(Debug, FromRow)]
struct AttachmentRow {
    id: i32,
    is_share: bool,
    share_password: String,
    name: String,
    path: String,
    size: String,
    attachment_type: String,
    note_id: Option<i32>,
    account_id: Option<i32>,
    sort_order: i32,
    created_at_millis: i64,
    updated_at_millis: i64,
    prefix_path: Option<String>,
    depth: Option<i32>,
    metadata: Option<Value>,
}

impl From<AttachmentRow> for Attachment {
    fn from(row: AttachmentRow) -> Self {
        Self {
            id: i64::from(row.id),
            is_share: row.is_share,
            share_password: row.share_password,
            name: row.name,
            path: row.path,
            size: row.size,
            attachment_type: row.attachment_type,
            note_id: row.note_id.map(i64::from),
            account_id: row.account_id.map(i64::from),
            sort_order: row.sort_order,
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
            prefix_path: row.prefix_path,
            depth: row.depth,
            metadata: row.metadata,
        }
    }
}

#[derive(Debug, FromRow)]
struct AttachmentAccessRow {
    id: i32,
    is_share: bool,
    share_password: String,
    name: String,
    path: String,
    size: String,
    attachment_type: String,
    note_id: Option<i32>,
    account_id: Option<i32>,
    sort_order: i32,
    created_at_millis: i64,
    updated_at_millis: i64,
    prefix_path: Option<String>,
    depth: Option<i32>,
    metadata: Option<Value>,
    note_account_id: Option<i32>,
    note_is_share: bool,
}

impl From<AttachmentAccessRow> for AttachmentAccess {
    fn from(row: AttachmentAccessRow) -> Self {
        Self {
            attachment: Attachment {
                id: i64::from(row.id),
                is_share: row.is_share,
                share_password: row.share_password,
                name: row.name,
                path: row.path,
                size: row.size,
                attachment_type: row.attachment_type,
                note_id: row.note_id.map(i64::from),
                account_id: row.account_id.map(i64::from),
                sort_order: row.sort_order,
                created_at_millis: row.created_at_millis,
                updated_at_millis: row.updated_at_millis,
                prefix_path: row.prefix_path,
                depth: row.depth,
                metadata: row.metadata,
            },
            note_account_id: row.note_account_id.map(i64::from),
            note_is_share: row.note_is_share,
        }
    }
}

pub(super) fn db_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("postgres attachments", error.to_string())
}

fn pg_id(id: i64, kind: &str) -> AppResult<i32> {
    i32::try_from(id)
        .map_err(|_| AppError::Internal(format!("{kind} id is outside PostgreSQL INTEGER range")))
}

pub(crate) async fn link_paths_in_transaction(
    connection: &mut sqlx::PgConnection,
    account: i32,
    note: i32,
    paths: &[String],
) -> AppResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let desired: std::collections::BTreeSet<_> = paths.iter().cloned().collect();
    let rows:Vec<(i32,String)>=sqlx::query_as(r#"SELECT a.id,a.path FROM attachments a WHERE (('/api/v2/resources/' || a.id::text || '/content')=ANY($1) OR a.path=ANY($1) OR EXISTS(SELECT 1 FROM file_operations f WHERE f.attachment_id=a.id AND f.source_path=ANY($1) AND f.state='completed' AND NOT EXISTS(SELECT 1 FROM attachments current WHERE current.path=f.source_path) AND NOT EXISTS(SELECT 1 FROM file_operations conflict WHERE conflict.source_path=f.source_path AND conflict.state='completed' AND conflict.attachment_id<>a.id))) AND a."storageState"='ready' AND a.type<>'folder' AND (a."accountId"=$2 OR EXISTS(SELECT 1 FROM notes n WHERE (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND n."accountId"=$2)) ORDER BY a.id FOR UPDATE OF a"#).bind(paths).bind(account).fetch_all(&mut *connection).await.map_err(db_error)?;
    let ids: Vec<i32> = rows.iter().map(|(id, _)| *id).collect();
    let aliases: Vec<String> = sqlx::query_scalar("SELECT source_path FROM file_operations f WHERE f.attachment_id=ANY($1) AND f.source_path=ANY($2) AND f.state='completed' AND NOT EXISTS(SELECT 1 FROM attachments current WHERE current.path=f.source_path) AND NOT EXISTS(SELECT 1 FROM file_operations conflict WHERE conflict.source_path=f.source_path AND conflict.state='completed' AND conflict.attachment_id<>f.attachment_id)")
        .bind(&ids).bind(paths).fetch_all(&mut *connection).await.map_err(db_error)?;
    let actual: std::collections::BTreeSet<_> = rows
        .iter()
        .map(|(_, p)| p.clone())
        .filter(|p| desired.contains(p))
        .chain(
            rows.iter()
                .map(|(id, _)| format!("/api/v2/resources/{id}/content"))
                .filter(|p| desired.contains(p)),
        )
        .chain(aliases)
        .collect();
    if actual != desired {
        return Err(AppError::NotFound(
            "attachment not found or not ready".into(),
        ));
    }
    let ids: Vec<_> = rows.into_iter().map(|(id, _)| id).collect();
    sqlx::query(r#"INSERT INTO note_attachments(note_id,attachment_id,sort_order)
      SELECT $1,a.id,COALESCE((SELECT min(t.ordinality)-1 FROM unnest($3::text[]) WITH ORDINALITY AS t(path,ordinality)
        WHERE t.path=a.path OR t.path='/api/v2/resources/'||a.id::text||'/content'
          OR EXISTS(SELECT 1 FROM file_operations f WHERE f.attachment_id=a.id AND f.state='completed' AND f.source_path=t.path)),0)::int
      FROM attachments a WHERE a.id=ANY($2)
      ON CONFLICT(note_id,attachment_id) DO UPDATE SET sort_order=excluded.sort_order"#)
      .bind(note).bind(&ids).bind(paths).execute(&mut *connection).await.map_err(db_error)?;

    sqlx::query(r#"UPDATE attachments SET "noteId"=COALESCE("noteId",$1) WHERE id=ANY($2)"#)
        .bind(note)
        .bind(ids)
        .execute(&mut *connection)
        .await
        .map_err(db_error)?;
    Ok(())
}
