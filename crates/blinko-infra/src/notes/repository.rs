use async_trait::async_trait;
use blinko_contract::jobs::attachment_object_delete_job;
use blinko_core::{
    AppError, AppResult,
    domain::note::{
        NewNote, Note, NoteListQuery, NoteOrderDirection, NotePatch, NoteRelations, NoteTimeOrder,
    },
    ports::notes::NoteRepository,
};
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::{
    jobs::enqueue_job,
    webhook::{enqueue_note_webhook, note_webhook_data},
};

pub(crate) const NOTE_COLUMNS: &str = r#"
    "id",
    "type" AS note_type,
    "content",
    "isArchived" AS is_archived,
    "isRecycle" AS is_recycle,
    "isShare" AS is_share,
    "isTop" AS is_top,
    "isReviewed" AS is_reviewed,
    "sharePassword" AS share_password,
    "shareEncryptedUrl" AS share_encrypted_url,
    (EXTRACT(EPOCH FROM "shareExpiryDate") * 1000)::BIGINT AS share_expiry_millis,
    "shareMaxView" AS share_max_view,
    "shareViewCount" AS share_view_count,
    "metadata",
    "accountId" AS account_id,
    "sortOrder" AS sort_order,
    (EXTRACT(EPOCH FROM "createdAt") * 1000)::BIGINT AS created_at_millis,
    (EXTRACT(EPOCH FROM "updatedAt") * 1000)::BIGINT AS updated_at_millis
"#;

#[derive(Clone, Debug)]
pub struct PostgresNoteRepository {
    pool: PgPool,
}

impl PostgresNoteRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, FromRow)]
pub(crate) struct NoteRow {
    id: i32,
    note_type: i32,
    content: String,
    is_archived: bool,
    is_recycle: bool,
    is_share: bool,
    is_top: bool,
    is_reviewed: bool,
    share_password: String,
    share_encrypted_url: Option<String>,
    share_expiry_millis: Option<i64>,
    share_max_view: Option<i32>,
    share_view_count: Option<i32>,
    metadata: Option<Value>,
    account_id: Option<i32>,
    sort_order: i32,
    created_at_millis: i64,
    updated_at_millis: i64,
}

#[derive(Debug, FromRow)]
struct NoteHistorySource {
    content: String,
    note_type: i32,
    is_archived: bool,
    is_recycle: bool,
    is_share: bool,
    is_top: bool,
}

impl From<NoteRow> for Note {
    fn from(row: NoteRow) -> Self {
        Self {
            id: i64::from(row.id),
            note_type: row.note_type,
            content: row.content,
            is_archived: row.is_archived,
            is_recycle: row.is_recycle,
            is_share: row.is_share,
            is_top: row.is_top,
            is_reviewed: row.is_reviewed,
            share_password: row.share_password,
            share_encrypted_url: row.share_encrypted_url,
            share_expiry_millis: row.share_expiry_millis,
            share_max_view: row.share_max_view,
            share_view_count: row.share_view_count,
            metadata: row.metadata,
            account_id: row.account_id.map(i64::from),
            sort_order: row.sort_order,
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
        }
    }
}

#[async_trait]
impl NoteRepository for PostgresNoteRepository {
    async fn list_owned(&self, account_id: i64, query: &NoteListQuery) -> AppResult<Vec<Note>> {
        let account_id = postgres_id(account_id, "account")?;
        let archived = if query.is_recycle {
            None
        } else {
            query.is_archived
        };
        let order_column = match query.time_order {
            NoteTimeOrder::CreatedAt => r#""createdAt""#,
            NoteTimeOrder::UpdatedAt => r#""updatedAt""#,
        };
        let direction = match query.direction {
            NoteOrderDirection::Asc => "ASC",
            NoteOrderDirection::Desc => "DESC",
        };
        let search_text = query
            .search_text
            .as_deref()
            .filter(|value| !value.is_empty());
        // Blinko 1.8.8 only applies isShare when searchText is empty.
        let is_share = search_text.is_none().then_some(query.is_share).flatten();
        let tag_id = query.tag_id.map(|id| postgres_id(id, "tag")).transpose()?;

        let sql = format!(
            r#"
            SELECT {NOTE_COLUMNS}
            FROM "notes"
            WHERE ("accountId" = $1 OR EXISTS (SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"="notes"."id" AND s."accountId"=$1))
              AND "isRecycle" = $2
              AND ($3::BOOLEAN IS NULL OR "isArchived" = $3)
              AND ($4::INTEGER IS NULL OR "type" = $4)
              AND ($5::BOOLEAN IS NULL OR "isShare" = $5)
              AND (
                    $6::INTEGER IS NULL
                    OR EXISTS (
                        SELECT 1
                        FROM "tagsToNote" ttn
                        WHERE ttn."noteId" = "notes"."id"
                          AND ttn."tagId" = $6
                    )
                  )
              AND (
                    NOT $7::BOOLEAN
                    OR NOT EXISTS (
                        SELECT 1
                        FROM "tagsToNote" ttn
                        WHERE ttn."noteId" = "notes"."id"
                    )
                  )
              AND (
                    NOT $8::BOOLEAN
                    OR EXISTS (
                        SELECT 1 FROM "attachments" a
                        WHERE a."noteId" = "notes"."id" AND a."storageState" = 'ready'
                    )
                    OR EXISTS (
                        SELECT 1 FROM note_attachments na
                        JOIN "attachments" a ON a.id = na.attachment_id
                        WHERE na.note_id = "notes"."id" AND a."storageState" = 'ready'
                    )
                  )
              AND (
                    $9::TEXT IS NULL
                    OR $10::TEXT IS NULL
                    OR "createdAt" BETWEEN $9::TEXT::TIMESTAMPTZ AND $10::TEXT::TIMESTAMPTZ
                  )
              AND CASE
                    WHEN $11::BOOLEAN THEN (
                        "content" ILIKE '%- [ ]%'
                        OR "content" ILIKE '%- [x]%'
                        OR "content" ILIKE '%* [ ]%'
                        OR "content" ILIKE '%* [x]%'
                    )
                    WHEN $12::BOOLEAN THEN (
                        "content" ILIKE '%http://%'
                        OR "content" ILIKE '%https://%'
                    )
                    WHEN $13::TEXT IS NOT NULL THEN (
                        "content" ILIKE '%' || $13::TEXT || '%'
                        OR EXISTS (
                            SELECT 1
                            FROM "attachments" a
                            WHERE (a."noteId" = "notes"."id" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id="notes".id AND na.attachment_id=a.id))
                              AND a."storageState" = 'ready'
                              AND a."path" ILIKE '%' || $13::TEXT || '%'
                        )
                    )
                    ELSE TRUE
                  END
            ORDER BY "isTop" DESC, "sortOrder" ASC, {order_column} {direction}
            LIMIT $14 OFFSET $15
            "#
        );

        sqlx::query_as::<_, NoteRow>(&sql)
            .bind(account_id)
            .bind(query.is_recycle)
            .bind(archived)
            .bind(query.note_type)
            .bind(is_share)
            .bind(tag_id)
            .bind(query.without_tag)
            .bind(query.with_file)
            .bind(query.start_date.as_deref())
            .bind(query.end_date.as_deref())
            .bind(query.has_todo)
            .bind(query.with_link)
            .bind(search_text)
            .bind(i64::from(query.normalized_size()))
            .bind(query.offset())
            .fetch_all(&self.pool)
            .await
            .map(|rows| rows.into_iter().map(Into::into).collect())
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))
    }

    async fn find_owned(&self, account_id: i64, note_id: i64) -> AppResult<Option<Note>> {
        let account_id = postgres_id(account_id, "account")?;
        let note_id = postgres_id(note_id, "note")?;
        let sql = format!(
            r#"
            SELECT {NOTE_COLUMNS}
            FROM "notes"
            WHERE "id" = $1 AND ("accountId" = $2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"="notes"."id" AND s."accountId"=$2))
            LIMIT 1
            "#
        );

        sqlx::query_as::<_, NoteRow>(&sql)
            .bind(note_id)
            .bind(account_id)
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))
    }

    async fn create_with_relations(
        &self,
        account_id: i64,
        note: &NewNote,
        relations: &NoteRelations,
    ) -> AppResult<Note> {
        blinko_core::domain::note::validate_note_dates(
            note.created_at_millis,
            note.updated_at_millis,
        )?;
        let account_id = postgres_id(account_id, "account")?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        let created = create_in_transaction(&mut tx, account_id, note, relations).await?;

        tx.commit()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

        Ok(created)
    }

    async fn update_with_relations(
        &self,
        account_id: i64,
        note_id: i64,
        patch: &NotePatch,
        relations: &NoteRelations,
    ) -> AppResult<Option<Note>> {
        let account_id = postgres_id(account_id, "account")?;
        let note_id = postgres_id(note_id, "note")?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        // Acquire the generation barrier before any explicit note/attachment row
        // locks, matching the P7 statement trigger and index publisher lock order.
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

        let candidate: Option<i32> =
            sqlx::query_scalar(r#"SELECT "accountId" FROM "notes" WHERE "id"=$1"#)
                .bind(note_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|error| AppError::unavailable("postgres shared notes", error.to_string()))?
                .flatten();
        let Some(candidate) = candidate else {
            return Ok(None);
        };
        // Preserve existing generation → tag scope → note row lock order.
        crate::tags::serialize_save(&mut tx, candidate).await?;
        let owner: Option<i32> =
            sqlx::query_scalar(r#"SELECT "accountId" FROM "notes" WHERE "id"=$1 FOR UPDATE"#)
                .bind(note_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|error| AppError::unavailable("postgres shared notes", error.to_string()))?
                .flatten();
        let Some(owner) = owner else { return Ok(None) };
        if owner != candidate {
            return Err(AppError::unavailable("notes", "note owner changed; retry"));
        }
        if owner != account_id {
            let allowed:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "noteInternalShare" WHERE "noteId"=$1 AND "accountId"=$2 AND "canEdit")"#).bind(note_id).bind(account_id).fetch_one(&mut *tx).await.map_err(|error|AppError::unavailable("postgres shared notes",error.to_string()))?;
            if !allowed {
                return Ok(None);
            };
            if patch.is_archived.is_some()
                || patch.is_recycle.is_some()
                || patch.is_share.is_some()
                || patch.is_top.is_some()
                || patch.is_reviewed.is_some()
                || patch.sort_order.is_some()
                || patch.created_at_millis.is_some()
                || patch.updated_at_millis.is_some()
            {
                return Err(AppError::Forbidden(
                    "shared editor cannot change owner-only note state".into(),
                ));
            }
        }
        if owner != account_id {
            // Shared editors may retain existing links, but cannot import resources
            // from another private note owned by the sharing account.
            let linked: Vec<String> = sqlx::query_scalar(
                r#"SELECT path FROM attachments WHERE ("noteId"=$1 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=attachments.id)) AND "storageState"='ready'
                   UNION SELECT '/api/v2/resources/' || id::text || '/content' FROM attachments WHERE ("noteId"=$1 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=attachments.id)) AND "storageState"='ready'
                   UNION SELECT f.source_path FROM file_operations f JOIN attachments a ON a.id=f.attachment_id
                   WHERE (a."noteId"=$1 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=a.id)) AND a."storageState"='ready' AND f.state='completed'
                     AND NOT EXISTS(SELECT 1 FROM attachments current WHERE current.path=f.source_path)
                     AND NOT EXISTS(SELECT 1 FROM file_operations conflict WHERE conflict.source_path=f.source_path AND conflict.state='completed' AND conflict.attachment_id<>a.id)"#,
            )
            .bind(note_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|error| {
                AppError::unavailable("postgres shared attachments", error.to_string())
            })?;
            if relations
                .attachment_paths
                .iter()
                .any(|path| !linked.contains(path))
            {
                return Err(AppError::Forbidden(
                    "shared editor cannot add attachment links".into(),
                ));
            }
        }
        let account_id = owner;
        let note = update_in_transaction(&mut tx, account_id, note_id, patch, relations).await?;
        tx.commit()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        Ok(note)
    }

    async fn trash_many_owned(&self, account_id: i64, ids: &[i64]) -> AppResult<usize> {
        let account_id = postgres_id(account_id, "account")?;
        let ids = ids
            .iter()
            .map(|id| postgres_id(*id, "note"))
            .collect::<AppResult<Vec<_>>>()?;
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        sqlx::query("SELECT id FROM rag_settings WHERE id = 1 FOR SHARE")
            .execute(&mut *transaction)
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        let owned: Vec<i32> = sqlx::query_scalar(
            r#"SELECT "id" FROM "notes" WHERE "accountId" = $1 AND "id" = ANY($2)
               ORDER BY "id" FOR UPDATE"#,
        )
        .bind(account_id)
        .bind(&ids)
        .fetch_all(&mut *transaction)
        .await
        .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        if owned.len() != ids.len() {
            return Err(AppError::NotFound("note not found".to_owned()));
        }
        let sql = format!(
            r#"UPDATE "notes" SET "isRecycle" = TRUE, "updatedAt" = NOW()
            WHERE "accountId" = $1 AND "id" = ANY($2) RETURNING {NOTE_COLUMNS}"#
        );
        let rows = sqlx::query_as::<_, NoteRow>(&sql)
            .bind(account_id)
            .bind(&ids)
            .fetch_all(&mut *transaction)
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        for row in rows {
            let note = Note::from(row);
            enqueue_note_webhook(
                &mut transaction,
                "update",
                "blinko.note.update",
                note_webhook_data(&note),
            )
            .await?;
        }
        transaction
            .commit()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        Ok(owned.len())
    }

    async fn update_many_owned(
        &self,
        account_id: i64,
        updates: &[(i64, NotePatch)],
        append_tag: Option<&str>,
    ) -> AppResult<usize> {
        let account = postgres_id(account_id, "account")?;
        let ids = updates
            .iter()
            .map(|(id, _)| postgres_id(*id, "note"))
            .collect::<AppResult<Vec<_>>>()?;
        let mut tx = self.pool.begin().await.map_err(batch_db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(batch_db)?;
        crate::tags::serialize_save(&mut tx, account).await?;
        let owned:Vec<i32>=sqlx::query_scalar(r#"SELECT "id" FROM "notes" WHERE "accountId"=$1 AND "id"=ANY($2) ORDER BY "id" FOR UPDATE"#).bind(account).bind(&ids).fetch_all(&mut *tx).await.map_err(batch_db)?;
        if owned.len() != ids.len() {
            return Err(AppError::NotFound("note not found".into()));
        }
        for (id, patch) in updates {
            let mut patch = patch.clone();
            if let Some(tag) = append_tag {
                let content: String =
                    sqlx::query_scalar(r#"SELECT "content" FROM "notes" WHERE "id"::bigint=$1"#)
                        .bind(id)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(batch_db)?;
                patch.content = Some(format!("{content} #{tag}"));
            }
            update_in_transaction(
                &mut tx,
                account,
                postgres_id(*id, "note")?,
                &patch,
                &NoteRelations::default(),
            )
            .await?
            .ok_or_else(|| AppError::NotFound("note not found".into()))?;
        }
        tx.commit().await.map_err(batch_db)?;
        Ok(updates.len())
    }
    async fn delete_many_owned(
        &self,
        account_id: i64,
        ids: &[i64],
        recycled_only: bool,
    ) -> AppResult<usize> {
        let account = postgres_id(account_id, "account")?;
        let ids = ids
            .iter()
            .map(|id| postgres_id(*id, "note"))
            .collect::<AppResult<Vec<_>>>()?;
        let mut tx = self.pool.begin().await.map_err(batch_db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(batch_db)?;
        crate::tags::serialize_save(&mut tx, account).await?;
        let owned:Vec<i32>=sqlx::query_scalar(r#"SELECT "id" FROM "notes" WHERE "accountId"=$1 AND (($3 AND "isRecycle") OR (NOT $3 AND "id"=ANY($2))) ORDER BY "id" FOR UPDATE"#).bind(account).bind(&ids).bind(recycled_only).fetch_all(&mut *tx).await.map_err(batch_db)?;
        if !recycled_only && owned.len() != ids.len() {
            return Err(AppError::NotFound("note not found".into()));
        }
        for id in &owned {
            if !delete_in_transaction(&mut tx, account, *id).await? {
                return Err(AppError::NotFound("note not found".into()));
            }
        }
        tx.commit().await.map_err(batch_db)?;
        Ok(owned.len())
    }
    async fn delete_owned(&self, account_id: i64, note_id: i64) -> AppResult<bool> {
        let account_id = postgres_id(account_id, "account")?;
        let note_id = postgres_id(note_id, "note")?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        // Acquire the generation barrier before any explicit note/attachment row
        // locks, matching the P7 statement trigger and index publisher lock order.
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

        crate::tags::serialize_save(&mut tx, account_id).await?;
        let locked: Option<i32> = sqlx::query_scalar(
            r#"SELECT "id" FROM "notes" WHERE "id"=$1 AND "accountId"=$2 FOR UPDATE"#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(batch_db)?;
        if locked.is_none() {
            return Ok(false);
        }
        let deleted = delete_in_transaction(&mut tx, account_id, note_id).await?;

        tx.commit()
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

        Ok(deleted)
    }
}

#[derive(Debug, FromRow)]
struct AttachmentDeleteCandidate {
    id: i32,
    path: String,
    account_id: Option<i32>,
}

fn postgres_id(id: i64, kind: &str) -> AppResult<i32> {
    i32::try_from(id)
        .map_err(|_| AppError::Internal(format!("{kind} id is outside PostgreSQL INTEGER range")))
}

async fn save_relations(
    connection: &mut sqlx::PgConnection,
    account_id: i32,
    note: &Note,
    relations: &NoteRelations,
    index_tags: bool,
) -> AppResult<()> {
    if index_tags {
        crate::tags::sync_note_tags_in_transaction(
            connection,
            account_id.into(),
            note.id,
            &note.content,
        )
        .await?;
    }
    if let Some(ids) = &relations.references {
        crate::references::sync_in_transaction(connection, account_id.into(), note.id, ids).await?;
    }
    crate::attachments::link_paths_in_transaction(
        connection,
        account_id,
        note.id as i32,
        &relations.attachment_paths,
    )
    .await
}

pub(crate) async fn update_in_transaction(
    tx: &mut sqlx::PgConnection,
    account_id: i32,
    note_id: i32,
    patch: &NotePatch,
    relations: &NoteRelations,
) -> AppResult<Option<Note>> {
    blinko_core::domain::note::validate_note_dates(
        patch.created_at_millis,
        patch.updated_at_millis,
    )?;
    if let Some(new_content) = patch.content.as_deref() {
        let existing = sqlx::query_as::<_, NoteHistorySource>(
            r#"
                SELECT
                    "content",
                    "type" AS note_type,
                    "isArchived" AS is_archived,
                    "isRecycle" AS is_recycle,
                    "isShare" AS is_share,
                    "isTop" AS is_top
                FROM "notes"
                WHERE "id" = $1 AND "accountId" = $2
                FOR UPDATE
                "#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

        let Some(existing) = existing else {
            return Ok(None);
        };

        if new_content != existing.content {
            let latest_version: Option<i32> = sqlx::query_scalar(
                r#"
                    SELECT MAX("version")
                    FROM "noteHistory"
                    WHERE "noteId" = $1
                    "#,
            )
            .bind(note_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

            let metadata = serde_json::json!({
                "type": existing.note_type,
                "isArchived": existing.is_archived,
                "isTop": existing.is_top,
                "isShare": existing.is_share,
                "isRecycle": existing.is_recycle,
            });

            sqlx::query(
                r#"
                    INSERT INTO "noteHistory" (
                        "noteId",
                        "content",
                        "metadata",
                        "version",
                        "accountId"
                    )
                    VALUES ($1, $2, $3, $4, $5)
                    "#,
            )
            .bind(note_id)
            .bind(&existing.content)
            .bind(metadata)
            .bind(latest_version.unwrap_or(0) + 1)
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
        }
    }

    let sql = format!(
        r#"
            UPDATE "notes"
            SET
                "content" = COALESCE($3, "content"),
                "type" = COALESCE($4, "type"),
                "isArchived" = COALESCE($5, "isArchived"),
                "isRecycle" = COALESCE($6, "isRecycle"),
                "isShare" = COALESCE($7, "isShare"),
                "isTop" = COALESCE($8, "isTop"),
                "isReviewed" = COALESCE($9, "isReviewed"),
                "metadata" = CASE
                    WHEN $10::jsonb IS NULL THEN "metadata"
                    ELSE (COALESCE("metadata"::jsonb, '{{}}'::jsonb) || $10::jsonb)::json
                END,
                "sortOrder" = COALESCE($11, "sortOrder"),
                "createdAt" = COALESCE(to_timestamp($12::double precision / 1000), "createdAt"),
                "updatedAt" = COALESCE(to_timestamp($13::double precision / 1000), now())
            WHERE "id" = $1 AND "accountId" = $2
            RETURNING {NOTE_COLUMNS}
            "#
    );

    let note = sqlx::query_as::<_, NoteRow>(&sql)
        .bind(note_id)
        .bind(account_id)
        .bind(patch.content.as_deref())
        .bind(patch.note_type)
        .bind(patch.is_archived)
        .bind(patch.is_recycle)
        .bind(patch.is_share)
        .bind(patch.is_top)
        .bind(patch.is_reviewed)
        .bind(patch.metadata.clone())
        .bind(patch.sort_order)
        .bind(patch.created_at_millis.map(|v| v as f64))
        .bind(patch.updated_at_millis.map(|v| v as f64))
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?
        .map(Note::from);

    if let Some(updated) = note.as_ref() {
        save_relations(
            &mut *tx,
            account_id,
            updated,
            relations,
            patch.content.is_some(),
        )
        .await?;
        enqueue_note_webhook(
            &mut *tx,
            "update",
            "blinko.note.update",
            note_webhook_data(updated),
        )
        .await?;
    }

    Ok(note)
}

async fn delete_in_transaction(
    tx: &mut sqlx::PgConnection,
    account_id: i32,
    note_id: i32,
) -> AppResult<bool> {
    let attachments = sqlx::query_as::<_, AttachmentDeleteCandidate>(
        r#"
            SELECT
                "id",
                "path",
                "accountId" AS account_id
            FROM "attachments"
            WHERE ("noteId" = $1 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=attachments.id))
              AND ("noteId" IS NULL OR "noteId"=$1)
              AND NOT EXISTS(SELECT 1 FROM note_attachments na WHERE na.attachment_id=attachments.id AND na.note_id<>$1)
              AND "storageState" <> 'delete_pending'
              AND EXISTS (
                    SELECT 1
                    FROM "notes"
                    WHERE "id" = $1 AND "accountId" = $2
                  )
            ORDER BY "id" ASC
            FOR UPDATE
            "#,
    )
    .bind(note_id)
    .bind(account_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

    if !attachments.is_empty() {
        let ids = attachments
            .iter()
            .map(|attachment| attachment.id)
            .collect::<Vec<_>>();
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
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

        for attachment in &attachments {
            let job = attachment_object_delete_job(
                i64::from(attachment.id),
                attachment.account_id.map(i64::from),
                attachment.path.clone(),
                "note hard delete",
            );
            enqueue_job(&mut *tx, &job).await?;
        }
    }

    sqlx::query(
        r#"
            DELETE FROM "tagsToNote"
            WHERE "noteId" = $1
              AND EXISTS (
                  SELECT 1
                  FROM "notes"
                  WHERE "id" = $1 AND "accountId" = $2
              )
            "#,
    )
    .bind(note_id)
    .bind(account_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

    sqlx::query(
        r#"
            DELETE FROM "noteReference"
            WHERE ("fromNoteId" = $1 OR "toNoteId" = $1)
              AND EXISTS (
                  SELECT 1
                  FROM "notes"
                  WHERE "id" = $1 AND "accountId" = $2
              )
            "#,
    )
    .bind(note_id)
    .bind(account_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

    sqlx::query(
        r#"
            DELETE FROM "comments"
            WHERE "noteId" = $1
              AND EXISTS (
                  SELECT 1
                  FROM "notes"
                  WHERE "id" = $1 AND "accountId" = $2
              )
            "#,
    )
    .bind(note_id)
    .bind(account_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

    // Shared resources survive deletion of their historical primary note.
    sqlx::query(r#"UPDATE attachments SET "noteId"=NULL WHERE "noteId"=$1 AND EXISTS(SELECT 1 FROM note_attachments na WHERE na.attachment_id=attachments.id AND na.note_id<>$1) AND EXISTS(SELECT 1 FROM notes n WHERE n.id=$1 AND n."accountId"=$2)"#).bind(note_id).bind(account_id).execute(&mut *tx).await.map_err(|e| AppError::unavailable("postgres notes",e.to_string()))?;

    let deleted = sqlx::query(r#"DELETE FROM "notes" WHERE "id" = $1 AND "accountId" = $2"#)
        .bind(note_id)
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?
        .rows_affected()
        > 0;

    if deleted {
        enqueue_note_webhook(
            &mut *tx,
            "delete",
            "blinko.note.delete",
            serde_json::json!({ "ids": [i64::from(note_id)] }),
        )
        .await?;
    }

    Ok(deleted)
}

fn batch_db(e: sqlx::Error) -> AppError {
    AppError::unavailable("postgres note batches", e.to_string())
}

/// Reuses the ordinary note save path inside an owning application transaction.
pub(crate) async fn create_in_transaction(
    connection: &mut sqlx::PgConnection,
    account_id: i32,
    note: &NewNote,
    relations: &NoteRelations,
) -> AppResult<Note> {
    blinko_core::domain::note::validate_note_dates(note.created_at_millis, note.updated_at_millis)?;
    // Acquire the generation barrier before any explicit note/attachment row
    // locks, matching the P7 statement trigger and index publisher lock order.
    sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
        .execute(&mut *connection)
        .await
        .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;
    crate::tags::serialize_save(connection, account_id).await?;
    let sql = format!(
        r#"
            INSERT INTO "notes" (
                "content",
                "type",
                "accountId",
                "isShare",
                "isTop",
                "metadata",
                "sortOrder",
                "createdAt",
                "updatedAt"
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, COALESCE(to_timestamp($8::double precision / 1000), now()), COALESCE(to_timestamp($9::double precision / 1000), now()))
            RETURNING {NOTE_COLUMNS}
            "#
    );

    let created: Note = sqlx::query_as::<_, NoteRow>(&sql)
        .bind(&note.content)
        .bind(note.note_type)
        .bind(account_id)
        .bind(note.is_share)
        .bind(note.is_top)
        .bind(note.metadata.clone())
        .bind(note.sort_order)
        .bind(note.created_at_millis.map(|v| v as f64))
        .bind(note.updated_at_millis.map(|v| v as f64))
        .fetch_one(&mut *connection)
        .await
        .map(Into::into)
        .map_err(|error| AppError::unavailable("postgres notes", error.to_string()))?;

    save_relations(connection, account_id, &created, relations, true).await?;
    enqueue_note_webhook(
        connection,
        "create",
        "blinko.note.create",
        note_webhook_data(&created),
    )
    .await?;

    Ok(created)
}
