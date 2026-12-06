//! SQLite implementation of [`NoteRepository`].
//!
//! Scope: `find_owned`, `list_owned`, `create_with_relations`, `update_with_relations`
//! and `delete_owned`, including tag/reference/attachment relations. The advanced
//! list filters (`without_tag`, `with_file`, `with_link`, `has_todo`, date range)
//! and the bulk operations are **not** implemented, and they fail with an explicit
//! error rather than being silently ignored. A partial adapter that quietly drops a
//! filter or a relation is worse than one that refuses, because the caller cannot
//! tell the difference.
//!
//! ## Storage types
//!
//! Timestamps are stored as INTEGER epoch milliseconds, not as text timestamps.
//! The port contract already speaks milliseconds (`created_at_millis`), PostgreSQL
//! converts at the boundary, and SQLite doing the same in Rust keeps the mapping
//! exact - no parse round-trip, no locale or timezone ambiguity. `metadata` is
//! TEXT holding JSON, for the reason recorded in `SQLITE_DIALECT.md`: SQLite
//! accepts `CAST(x AS jsonb)` without doing anything, so it must never be relied on.
//!
//! ## Revision
//!
//! PostgreSQL bumps `revision` from a trigger. Here the write path does it and the
//! trigger in `schema.rs` only *asserts* it: content cannot change without the
//! counter moving. The assertion exists because the embedding coverage check reads
//! revision as proof that a vector matches the current content - if a future write
//! path forgot the bump, search would silently return stale text.

use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::note::{
        NewNote, Note, NoteListQuery, NoteOrderDirection, NotePatch, NoteRelations, NoteTimeOrder,
        validate_note_dates,
    },
    ports::notes::NoteRepository,
};
use serde_json::Value;
use sqlx::{Row, Sqlite, SqlitePool};

use super::rag_enqueue::{EnqueueRequest, enqueue_note};
use super::relations;
use super::webhook::enqueue_note_webhook;
use crate::webhook::note_webhook_data;

#[derive(Clone, Debug)]
pub struct SqliteNoteRepository {
    pub pool: SqlitePool,
    /// Active embedding generation, if the RAG index is configured. `None` means no
    /// enqueue happens, which mirrors PostgreSQL where the trigger only fires for a
    /// generation that exists.
    pub active_generation: Option<ActiveGeneration>,
    /// Managed schema only: atomically schedule enabled automatic organization.
    pub automatic_organization: bool,
}

/// The generation fields the embedding job payload needs.
#[derive(Clone, Debug)]
pub struct ActiveGeneration {
    pub id: i64,
    pub model: String,
    pub dimensions: i64,
    pub chunk_version: i64,
}

fn db(error: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite notes", error.to_string())
}

pub(crate) const COLUMNS: &str = r#"
    "id", "type", "content", "isArchived", "isRecycle", "isShare", "isTop",
    "isReviewed", "sharePassword", "shareEncryptedUrl", "shareExpiryDate",
    "shareMaxView", "shareViewCount", "metadata", "accountId", "sortOrder",
    "createdAt", "updatedAt"
"#;

pub(crate) fn note_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Note, AppError> {
    let metadata: Option<String> = row.try_get("metadata").map_err(db)?;
    Ok(Note {
        id: row.try_get("id").map_err(db)?,
        note_type: row.try_get("type").map_err(db)?,
        content: row.try_get("content").map_err(db)?,
        is_archived: row.try_get("isArchived").map_err(db)?,
        is_recycle: row.try_get("isRecycle").map_err(db)?,
        is_share: row.try_get("isShare").map_err(db)?,
        is_top: row.try_get("isTop").map_err(db)?,
        is_reviewed: row.try_get("isReviewed").map_err(db)?,
        share_password: row.try_get("sharePassword").map_err(db)?,
        share_encrypted_url: row.try_get("shareEncryptedUrl").map_err(db)?,
        share_expiry_millis: row.try_get("shareExpiryDate").map_err(db)?,
        share_max_view: row.try_get("shareMaxView").map_err(db)?,
        share_view_count: row.try_get("shareViewCount").map_err(db)?,
        metadata: metadata
            .map(|raw| serde_json::from_str::<Value>(&raw))
            .transpose()
            .map_err(|error| AppError::unavailable("sqlite notes", error.to_string()))?,
        account_id: row.try_get("accountId").map_err(db)?,
        sort_order: row.try_get("sortOrder").map_err(db)?,
        created_at_millis: row.try_get("createdAt").map_err(db)?,
        updated_at_millis: row.try_get("updatedAt").map_err(db)?,
    })
}

#[async_trait]
impl NoteRepository for SqliteNoteRepository {
    async fn list_owned(&self, account_id: i64, query: &NoteListQuery) -> AppResult<Vec<Note>> {
        // Same rule as PostgreSQL: archived is only applied outside the recycle bin.
        let archived = if query.is_recycle {
            None
        } else {
            query.is_archived
        };
        // Blinko 1.8.8 applies isShare only when there is no search text.
        let search_text = query
            .search_text
            .as_deref()
            .filter(|value| !value.is_empty());
        let is_share = if search_text.is_none() {
            query.is_share
        } else {
            None
        };
        let order_column = match query.time_order {
            NoteTimeOrder::CreatedAt => r#""createdAt""#,
            NoteTimeOrder::UpdatedAt => r#""updatedAt""#,
        };
        let direction = match query.direction {
            NoteOrderDirection::Asc => "ASC",
            NoteOrderDirection::Desc => "DESC",
        };

        // Built with placeholders rather than `$n IS NULL OR ...`, because SQLite has
        // no casts and a bound NULL would change the plan instead of disabling a
        // branch. Every fragment below is a constant; only values are bound.
        let mut sql = format!(
            r#"SELECT {COLUMNS} FROM "notes"
               WHERE ("accountId" = ?
                      OR EXISTS (SELECT 1 FROM "noteInternalShare" s
                                  WHERE s."noteId" = "notes"."id" AND s."accountId" = ?))
                 AND "isRecycle" = ?"#
        );
        let mut binds: Vec<Bind> = vec![
            Bind::Int(account_id),
            Bind::Int(account_id),
            Bind::Int(i64::from(query.is_recycle)),
        ];

        if let Some(archived) = archived {
            sql.push_str(r#" AND "isArchived" = ?"#);
            binds.push(Bind::Int(i64::from(archived)));
        }
        if let Some(note_type) = query.note_type {
            sql.push_str(r#" AND "type" = ?"#);
            binds.push(Bind::Int(i64::from(note_type)));
        }
        if let Some(is_share) = is_share {
            sql.push_str(r#" AND "isShare" = ?"#);
            binds.push(Bind::Int(i64::from(is_share)));
        }
        if let Some(tag_id) = query.tag_id {
            sql.push_str(
                r#" AND EXISTS (SELECT 1 FROM "tagsToNote" ttn
                                 WHERE ttn."noteId" = "notes"."id" AND ttn."tagId" = ?)"#,
            );
            binds.push(Bind::Int(tag_id));
        }
        if query.without_tag {
            sql.push_str(
                " AND NOT EXISTS(SELECT 1 FROM \"tagsToNote\" t WHERE t.\"noteId\"=notes.id)",
            );
        }
        if query.with_file {
            sql.push_str(" AND EXISTS(SELECT 1 FROM attachments a WHERE a.\"storageState\"='ready' AND (a.\"noteId\"=notes.id OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=notes.id AND na.attachment_id=a.id)))");
        }
        if let (Some(start), Some(end)) = (&query.start_date, &query.end_date) {
            let parse = |text: &str| -> AppResult<i64> {
                chrono::DateTime::parse_from_rfc3339(text)
                    .map(|d| d.timestamp_millis())
                    .or_else(|_| {
                        chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                            .map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis())
                    })
                    .map_err(|_| AppError::InvalidInput("invalid note date filter".into()))
            };
            sql.push_str(" AND \"createdAt\" BETWEEN ? AND ?");
            binds.push(Bind::Int(parse(start)?));
            binds.push(Bind::Int(parse(end)?));
        } else if query.start_date.is_some() || query.end_date.is_some() {
            // Legacy only activates the range when both endpoints are present.
            if query
                .start_date
                .as_ref()
                .or(query.end_date.as_ref())
                .is_some_and(|v| {
                    chrono::DateTime::parse_from_rfc3339(v).is_err()
                        && chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_err()
                })
            {
                return Err(AppError::InvalidInput("invalid note date filter".into()));
            }
        }
        if query.has_todo {
            sql.push_str(" AND (lower(content) LIKE '%- [ ]%' OR lower(content) LIKE '%- [x]%' OR lower(content) LIKE '%* [ ]%' OR lower(content) LIKE '%* [x]%')");
        } else if query.with_link {
            sql.push_str(
                " AND (lower(content) LIKE '%http://%' OR lower(content) LIKE '%https://%')",
            );
        }
        let search_text = search_text.filter(|_| !query.has_todo && !query.with_link);
        if let Some(text) = search_text
            .filter(|t| self.automatic_organization && t.is_ascii() && t.chars().count() >= 3)
        {
            sql.push_str(" AND (id IN (SELECT rowid FROM notes_search WHERE notes_search MATCH ?) OR EXISTS(SELECT 1 FROM attachments a WHERE a.\"storageState\"='ready' AND (a.\"noteId\"=notes.id OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=notes.id AND na.attachment_id=a.id)) AND instr(lower(a.path),lower(?))>0))");
            binds.push(Bind::Text(format!("\"{}\"", text.replace('"', "\"\""))));
            binds.push(Bind::Text(text.to_owned()));
        }

        sql.push_str(&format!(
            r#" ORDER BY "isTop" DESC, "sortOrder" ASC, {order_column} {direction}, id {direction}"#
        ));
        let size = i64::from(query.size.max(1));
        let offset = i64::from(query.page.saturating_sub(1)) * size;
        if search_text.is_none() {
            sql.push_str(" LIMIT ? OFFSET ?");
            binds.push(Bind::Int(size));
            binds.push(Bind::Int(offset));
        }

        let mut prepared = sqlx::query::<Sqlite>(&sql);
        for bind in binds {
            prepared = match bind {
                Bind::Int(value) => prepared.bind(value),
                Bind::Text(value) => prepared.bind(value),
            };
        }
        let rows = prepared.fetch_all(&self.pool).await.map_err(db)?;
        let notes = rows
            .iter()
            .map(note_from_row)
            .collect::<AppResult<Vec<_>>>()?;
        if let Some(text) = search_text {
            let text = text.to_lowercase();
            let mut matched = Vec::new();
            for note in notes {
                let mut matches = note.content.to_lowercase().contains(&text);
                if !matches && self.automatic_organization {
                    let paths:Vec<String>=sqlx::query_scalar("SELECT a.path FROM attachments a WHERE a.\"storageState\"='ready' AND (a.\"noteId\"=? OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=? AND na.attachment_id=a.id))").bind(note.id).bind(note.id).fetch_all(&self.pool).await.map_err(db)?;
                    matches = paths.iter().any(|p| p.to_lowercase().contains(&text));
                }
                if matches {
                    matched.push(note);
                }
            }
            Ok(matched
                .into_iter()
                .skip(offset as usize)
                .take(size as usize)
                .collect())
        } else {
            Ok(notes)
        }
    }

    async fn find_owned(&self, account_id: i64, note_id: i64) -> AppResult<Option<Note>> {
        let row = sqlx::query::<Sqlite>(&format!(
            r#"SELECT {COLUMNS} FROM "notes"
                WHERE "id" = ?
                  AND ("accountId" = ?
                       OR EXISTS (SELECT 1 FROM "noteInternalShare" s
                                   WHERE s."noteId" = "notes"."id" AND s."accountId" = ?))
                LIMIT 1"#
        ))
        .bind(note_id)
        .bind(account_id)
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;

        row.as_ref().map(note_from_row).transpose()
    }

    async fn create_with_relations(
        &self,
        account_id: i64,
        note: &NewNote,
        relations: &NoteRelations,
    ) -> AppResult<Note> {
        validate_note_dates(note.created_at_millis, note.updated_at_millis)?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let generation = if self.automatic_organization {
            active_generation_on(&mut tx).await?
        } else {
            self.active_generation.clone()
        };
        let created = create_on(
            &mut tx,
            account_id,
            note,
            relations,
            &generation,
            self.automatic_organization,
            NoteFlags::default(),
        )
        .await?;
        let id = created.id;
        tx.commit().await.map_err(db)?;

        self.find_owned(account_id, id).await?.ok_or_else(|| {
            AppError::unavailable("sqlite notes", "created note cannot be read back")
        })
    }

    async fn update_with_relations(
        &self,
        account_id: i64,
        note_id: i64,
        patch: &NotePatch,
        relations: &NoteRelations,
    ) -> AppResult<Option<Note>> {
        validate_note_dates(patch.created_at_millis, patch.updated_at_millis)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;

        let generation = if self.automatic_organization {
            active_generation_on(&mut tx).await?
        } else {
            self.active_generation.clone()
        };
        if !update_on(
            &mut tx,
            account_id,
            note_id,
            patch,
            relations,
            &generation,
            self.automatic_organization,
        )
        .await?
        {
            return Ok(None);
        }

        tx.commit().await.map_err(db)?;

        self.find_owned(account_id, note_id).await
    }

    async fn trash_many_owned(&self, account: i64, ids: &[i64]) -> AppResult<usize> {
        self.update_many_owned(
            account,
            &ids.iter()
                .map(|id| {
                    (
                        *id,
                        NotePatch {
                            is_recycle: Some(true),
                            ..Default::default()
                        },
                    )
                })
                .collect::<Vec<_>>(),
            None,
        )
        .await
    }
    async fn update_many_owned(
        &self,
        account: i64,
        updates: &[(i64, NotePatch)],
        append_tag: Option<&str>,
    ) -> AppResult<usize> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        validate_batch_owned(
            &mut tx,
            account,
            &updates.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        )
        .await?;
        let generation = active_generation_on(&mut tx).await?;
        for (id, patch) in updates {
            let mut patch = patch.clone();
            if let Some(tag) = append_tag {
                let content: String = sqlx::query_scalar("SELECT content FROM notes WHERE id=?")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db)?;
                patch.content = Some(format!("{content} #{tag}"));
            }
            if !update_on(
                &mut tx,
                account,
                *id,
                &patch,
                &NoteRelations::default(),
                &generation,
                self.automatic_organization,
            )
            .await?
            {
                return Err(AppError::NotFound("note not found".into()));
            }
        }
        tx.commit().await.map_err(db)?;
        Ok(updates.len())
    }
    async fn delete_many_owned(
        &self,
        account: i64,
        ids: &[i64],
        recycled_only: bool,
    ) -> AppResult<usize> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let ids = if recycled_only {
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM notes WHERE \"accountId\"=? AND \"isRecycle\" ORDER BY id",
            )
            .bind(account)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?
        } else {
            validate_batch_owned(&mut tx, account, ids).await?;
            ids.to_vec()
        };
        for id in &ids {
            delete_on(&mut tx, account, *id, self.automatic_organization).await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(ids.len())
    }
    async fn delete_owned(&self, account_id: i64, note_id: i64) -> AppResult<bool> {
        // PostgreSQL has `ON DELETE CASCADE` on every relation table. SQLite has no
        // foreign keys here (they are off by default and the schema does not declare
        // them), so the cleanup is explicit. A delete that leaves vectors behind is
        // worse than a delete that fails: search would keep returning deleted notes.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let deleted = delete_on(&mut tx, account_id, note_id, self.automatic_organization).await?;
        tx.commit().await.map_err(db)?;
        Ok(deleted)
    }
}

async fn validate_batch_owned(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    owner: i64,
    ids: &[i64],
) -> AppResult<()> {
    let unique: std::collections::BTreeSet<_> = ids.iter().copied().collect();
    if unique.len() != ids.len() {
        return Err(AppError::NotFound("note not found".into()));
    }
    for id in ids {
        let owned: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes WHERE id=? AND \"accountId\"=?)")
                .bind(id)
                .bind(owner)
                .fetch_one(&mut **tx)
                .await
                .map_err(db)?;
        if !owned {
            return Err(AppError::NotFound("note not found".into()));
        }
    }
    Ok(())
}
async fn delete_on(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    account_id: i64,
    note_id: i64,
    managed: bool,
) -> AppResult<bool> {
    let owned: Option<i64> = sqlx::query_scalar::<Sqlite, i64>(
        r#"SELECT "id" FROM "notes" WHERE "id" = ? AND "accountId" = ?"#,
    )
    .bind(note_id)
    .bind(account_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    if owned.is_none() {
        return Ok(false);
    }

    if managed {
        let candidates:Vec<(i64,Option<i64>,String)>=sqlx::query_as("SELECT a.id,a.\"accountId\",a.path FROM attachments a WHERE (a.\"noteId\"=? OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=? AND na.attachment_id=a.id)) AND (a.\"noteId\" IS NULL OR a.\"noteId\"=?) AND NOT EXISTS(SELECT 1 FROM note_attachments na WHERE na.attachment_id=a.id AND na.note_id<>?) AND a.\"storageState\"<>'delete_pending'")
                .bind(note_id).bind(note_id).bind(note_id).bind(note_id).fetch_all(&mut **tx).await.map_err(db)?;
        for (id, owner, path) in candidates {
            sqlx::query("UPDATE attachments SET \"storageState\"='delete_pending',\"deletedAt\"=?,\"updatedAt\"=? WHERE id=?").bind(now_millis()).bind(now_millis()).bind(id).execute(&mut **tx).await.map_err(db)?;
            let job = blinko_contract::jobs::attachment_object_delete_job(
                id,
                owner,
                path,
                "note hard delete",
            );
            sqlx::query("INSERT INTO jobs(kind,payload,payload_version,idempotency_key) VALUES(?,?,1,?) ON CONFLICT(idempotency_key) DO NOTHING").bind(job.kind).bind(job.payload.to_string()).bind(format!("note-delete:{note_id}:{id}")).execute(&mut **tx).await.map_err(db)?;
        }
    }
    for statement in [
        r#"DELETE FROM "noteHistory" WHERE "noteId" = ?"#,
        r#"DELETE FROM "tagsToNote" WHERE "noteId" = ?"#,
        r#"DELETE FROM "noteReference" WHERE "fromNoteId" = ? OR "toNoteId" = ?"#,
        r#"UPDATE "attachments" SET "noteId" = NULL WHERE "noteId" = ?"#,
        r#"DELETE FROM "note_embeddings" WHERE "note_id" = ?"#,
        r#"DELETE FROM "rag_work" WHERE "note_id" = ?"#,
        r#"DELETE FROM "noteInternalShare" WHERE "noteId" = ?"#,
    ] {
        let mut query = sqlx::query::<Sqlite>(statement).bind(note_id);
        if statement.contains("OR \"toNoteId\"") {
            query = query.bind(note_id);
        }
        query.execute(&mut **tx).await.map_err(db)?;
    }

    let result = sqlx::query::<Sqlite>(r#"DELETE FROM "notes" WHERE "id" = ?"#)
        .bind(note_id)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    let deleted = result.rows_affected() > 0;
    if deleted {
        enqueue_note_webhook(
            tx,
            "delete",
            "blinko.note.delete",
            serde_json::json!({ "ids": [note_id] }),
        )
        .await?;
    }
    Ok(deleted)
}

/// PostgreSQL's `metadata = COALESCE(metadata,'{}'::jsonb) || $patch`. Kept as a
/// shallow merge for the same reason: a caller that sets one key must not erase the
/// others. When either side is not an object the patch wins, which is what `||`
/// does for scalars and arrays.
fn merge_metadata(existing: Option<&str>, patch: &Value) -> AppResult<String> {
    let base = existing
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let merged = match (base, patch) {
        (Value::Object(mut left), Value::Object(right)) => {
            for (key, value) in right {
                left.insert(key.clone(), value.clone());
            }
            Value::Object(left)
        }
        (_, right) => right.clone(),
    };
    serde_json::to_string(&merged)
        .map_err(|error| AppError::unavailable("sqlite notes", error.to_string()))
}

enum Bind {
    Int(i64),
    Text(String),
}

fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// Shared by user edits and confirmed organization writes; the caller owns commit.
pub(crate) async fn update_on(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    account_id: i64,
    note_id: i64,
    patch: &NotePatch,
    relations: &NoteRelations,
    active_generation: &Option<ActiveGeneration>,
    organization: bool,
) -> AppResult<bool> {
    validate_note_dates(patch.created_at_millis, patch.updated_at_millis)?;
    let existing = sqlx::query::<Sqlite>(&format!(
        r#"SELECT {COLUMNS}, "revision" FROM "notes" WHERE "id" = ?"#
    ))
    .bind(note_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some(existing) = existing else {
        return Ok(false);
    };
    let current = note_from_row(&existing)?;
    let revision: i64 = existing.try_get("revision").map_err(db)?;
    let current_metadata: Option<String> = existing.try_get("metadata").map_err(db)?;

    // An ownerless note cannot be written by anyone: PostgreSQL's UPDATE is
    // scoped with `accountId = owner`, and `NULL = NULL` never matches there
    // either. Refusing explicitly beats a silent no-op.
    let Some(owner) = current.account_id else {
        return Ok(false);
    };

    if owner != account_id {
        let allowed: bool = sqlx::query_scalar::<Sqlite, bool>(
            r#"SELECT EXISTS(SELECT 1 FROM "noteInternalShare"
                                  WHERE "noteId" = ? AND "accountId" = ? AND "canEdit")"#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        if !allowed {
            return Ok(false);
        }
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
        // A shared editor may keep the links that already exist, but must not be
        // able to import a file from another private note of the sharing account.
        if !relations.attachment_paths.is_empty() {
            let linked: Vec<String> = sqlx::query_scalar::<Sqlite, String>(
                    r#"SELECT "path" FROM "attachments" WHERE "noteId" = ? AND "storageState" = 'ready'"#,
                )
                .bind(note_id)
                .fetch_all(&mut **tx)
                .await
                .map_err(db)?;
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
    }

    let content_changed = patch
        .content
        .as_deref()
        .is_some_and(|next| next != current.content);
    let recycle_changed = patch
        .is_recycle
        .is_some_and(|next| next != current.is_recycle);
    // Mirrors `rag_note_revision`: content, recycle flag or owner changes move
    // the counter; anything else leaves it alone. The SQLite trigger only
    // asserts this, it does not compute it, because a trigger cannot express
    // "otherwise keep the old value" without rewriting the row twice.
    let next_revision = if content_changed || recycle_changed {
        revision + 1
    } else {
        revision
    };

    if content_changed {
        // The history row records the *previous* content, as PostgreSQL does.
        let next_version: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT COALESCE(MAX("version"),0) + 1 FROM "noteHistory" WHERE "noteId" = ?"#,
        )
        .bind(note_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        let history_metadata = serde_json::json!({
            "type": current.note_type,
            "isArchived": current.is_archived,
            "isTop": current.is_top,
            "isShare": current.is_share,
            "isRecycle": current.is_recycle,
        })
        .to_string();
        sqlx::query::<Sqlite>(
                r#"INSERT INTO "noteHistory"("noteId","content","metadata","version","accountId","createdAt")
                   VALUES(?,?,?,?,?,?)"#,
            )
            .bind(note_id)
            .bind(&current.content)
            .bind(history_metadata)
            .bind(next_version)
            .bind(owner)
            .bind(now_millis())
            .execute(&mut **tx)
            .await
            .map_err(db)?;
    }

    // PostgreSQL merges metadata with `jsonb ||`, a shallow merge. Doing it in
    // SQLite with an UPDATE expression is not possible without a JSON1 build
    // flag, so the merge happens here - and it must stay a *merge*: replacing
    // the column would drop keys the caller did not mention.
    let metadata = match &patch.metadata {
        None => current_metadata,
        Some(value) => Some(merge_metadata(current_metadata.as_deref(), value)?),
    };

    let content = patch
        .content
        .clone()
        .unwrap_or_else(|| current.content.clone());
    let note_type = patch.note_type.unwrap_or(current.note_type);
    let is_archived = patch.is_archived.unwrap_or(current.is_archived);
    let is_recycle = patch.is_recycle.unwrap_or(current.is_recycle);
    let is_share = patch.is_share.unwrap_or(current.is_share);
    let is_top = patch.is_top.unwrap_or(current.is_top);
    let is_reviewed = patch.is_reviewed.unwrap_or(current.is_reviewed);
    let sort_order = patch.sort_order.unwrap_or(current.sort_order);
    let created_at = patch.created_at_millis.unwrap_or(current.created_at_millis);
    let updated_at = patch.updated_at_millis.unwrap_or_else(now_millis);

    sqlx::query::<Sqlite>(
        r#"UPDATE "notes" SET
                 "content" = ?, "type" = ?, "isArchived" = ?, "isRecycle" = ?, "isShare" = ?,
                 "isTop" = ?, "isReviewed" = ?, "metadata" = ?, "sortOrder" = ?,
                 "createdAt" = ?, "updatedAt" = ?, "revision" = ?
               WHERE "id" = ?"#,
    )
    .bind(&content)
    .bind(note_type)
    .bind(i64::from(is_archived))
    .bind(i64::from(is_recycle))
    .bind(i64::from(is_share))
    .bind(i64::from(is_top))
    .bind(i64::from(is_reviewed))
    .bind(&metadata)
    .bind(sort_order)
    .bind(created_at)
    .bind(updated_at)
    .bind(next_revision)
    .bind(note_id)
    .execute(&mut **tx)
    .await
    .map_err(db)?;

    // PostgreSQL reindexes tags whenever content was *submitted*, even if the
    // text is identical; references only when the caller supplied a set.
    if patch.content.is_some() {
        relations::sync_note_tags(tx, owner, note_id, &content).await?;
    }
    if let Some(ids) = &relations.references {
        relations::sync_references(tx, owner, note_id, ids).await?;
    }
    relations::link_attachments(tx, owner, note_id, &relations.attachment_paths).await?;

    // `rag_note_changed`: only a moved revision has consequences. A recycled,
    // ownerless or blank note loses its vectors and its pending work; otherwise
    // the note is re-enqueued at its new revision.
    if next_revision != revision {
        if is_recycle || content.trim().is_empty() {
            sqlx::query::<Sqlite>(r#"DELETE FROM "note_embeddings" WHERE "note_id" = ?"#)
                .bind(note_id)
                .execute(&mut **tx)
                .await
                .map_err(db)?;
            sqlx::query::<Sqlite>(r#"DELETE FROM "rag_work" WHERE "note_id" = ?"#)
                .bind(note_id)
                .execute(&mut **tx)
                .await
                .map_err(db)?;
        } else if let Some(generation) = active_generation {
            enqueue_note(
                tx,
                &EnqueueRequest {
                    generation_id: generation.id,
                    note_id,
                    revision: next_revision,
                    content: &content,
                    is_recycle: false,
                    account_id: Some(owner),
                    model: &generation.model,
                    dimensions: generation.dimensions,
                    chunk_version: generation.chunk_version,
                },
            )
            .await?;
        }
    }

    if (content_changed || recycle_changed) && organization {
        super::organization::Repository::note_changed_on(
            tx,
            owner,
            note_id,
            content_changed && !current.is_recycle && !is_recycle,
        )
        .await?;
    }

    // The webhook outbox is part of the same transaction as the write it reports:
    // a committed note change with no event, or an event for a rolled-back change,
    // would both be lies. PostgreSQL does this in `update_with_relations`; SQLite
    // has no plpgsql, so the write path carries it.
    let row = sqlx::query::<Sqlite>(&format!(r#"SELECT {COLUMNS} FROM "notes" WHERE "id" = ?"#))
        .bind(note_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    let updated = note_from_row(&row)?;
    enqueue_note_webhook(
        tx,
        "update",
        "blinko.note.update",
        note_webhook_data(&updated),
    )
    .await?;

    Ok(true)
}

pub(crate) async fn organization_update_on(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    owner: i32,
    note: i32,
    content: &str,
) -> AppResult<()> {
    let eligible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM notes WHERE id=? AND \"accountId\"=? AND NOT \"isRecycle\")",
    )
    .bind(note)
    .bind(owner)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if !eligible {
        return Err(AppError::Conflict("Note changed or is unavailable".into()));
    }
    let row = sqlx::query(r#"SELECT g.id,g.model,g.dimensions,g.chunk_version FROM rag_settings s JOIN rag_generations g ON g.id=s.active_generation WHERE s.id=1 AND s.enabled"#)
        .fetch_optional(&mut **tx).await.map_err(db)?;
    let generation = row
        .map(|r| -> AppResult<ActiveGeneration> {
            Ok(ActiveGeneration {
                id: r.try_get("id").map_err(db)?,
                model: r.try_get("model").map_err(db)?,
                dimensions: r.try_get("dimensions").map_err(db)?,
                chunk_version: r.try_get("chunk_version").map_err(db)?,
            })
        })
        .transpose()?;
    let patch = NotePatch {
        content: Some(content.to_owned()),
        ..Default::default()
    };
    if !update_on(
        tx,
        i64::from(owner),
        i64::from(note),
        &patch,
        &NoteRelations::default(),
        &generation,
        false,
    )
    .await?
    {
        return Err(AppError::Conflict("Note changed or is unavailable".into()));
    }
    Ok(())
}

async fn active_generation_on(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
) -> AppResult<Option<ActiveGeneration>> {
    let row=sqlx::query("SELECT g.id,g.model,g.dimensions,g.chunk_version FROM rag_settings s JOIN rag_generations g ON g.id=s.active_generation WHERE s.id=1 AND s.enabled")
        .fetch_optional(&mut **tx).await.map_err(db)?;
    row.map(|r| {
        Ok(ActiveGeneration {
            id: r.try_get("id").map_err(db)?,
            model: r.try_get("model").map_err(db)?,
            dimensions: r.try_get("dimensions").map_err(db)?,
            chunk_version: r.try_get("chunk_version").map_err(db)?,
        })
    })
    .transpose()
}
/// The note flags a caller sets at insert time.
///
/// `NewNote` cannot carry them: it is the shared create request, and every ordinary
/// create starts with all three false. An import is the one caller that must write a
/// note already archived, already recycled or already reviewed, because the portable
/// format carries those flags and dropping them would silently un-archive a note.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NoteFlags {
    pub is_archived: bool,
    pub is_recycle: bool,
    pub is_reviewed: bool,
}

async fn create_on(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    account_id: i64,
    note: &NewNote,
    relations: &NoteRelations,
    generation: &Option<ActiveGeneration>,
    automatic_organization: bool,
    flags: NoteFlags,
) -> AppResult<Note> {
    validate_note_dates(note.created_at_millis, note.updated_at_millis)?;
    let now = now_millis();
    let created_at = note.created_at_millis.unwrap_or(now);
    let updated_at = note.updated_at_millis.unwrap_or(now);
    let metadata = note
        .metadata
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| AppError::InvalidInput(format!("invalid metadata: {error}")))?;

    let id: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "notes"(
                 "type","content","isArchived","isRecycle","isShare","isTop","isReviewed",
                 "sharePassword","shareEncryptedUrl","shareExpiryDate","shareMaxView",
                 "shareViewCount","metadata","accountId","sortOrder","createdAt","updatedAt","revision")
               VALUES(?,?,?,?,?,?,?,'',NULL,NULL,NULL,NULL,?,?,?,?,?,0)
               RETURNING "id""#,
        )
        .bind(note.note_type)
        .bind(&note.content)
        .bind(i64::from(flags.is_archived))
        .bind(i64::from(flags.is_recycle))
        .bind(i64::from(note.is_share))
        .bind(i64::from(note.is_top))
        .bind(i64::from(flags.is_reviewed))
        .bind(&metadata)
        .bind(account_id)
        .bind(note.sort_order)
        .bind(created_at)
        .bind(updated_at)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;

    // Version 1 of the history, written in the same transaction as the note, as
    // the port contract requires.
    sqlx::query::<Sqlite>(
            r#"INSERT INTO "noteHistory"("noteId","content","metadata","version","accountId","createdAt")
               VALUES(?,?,?,1,?,?)"#,
        )
        .bind(id)
        .bind(&note.content)
        .bind(&metadata)
        .bind(account_id)
        .bind(created_at)
        .execute(&mut **tx)
        .await
        .map_err(db)?;

    // Relations are part of "one transaction" in the port contract, so a failed
    // tag/reference/attachment write must roll the note back rather than leave a
    // note whose links silently differ from the request.
    relations::sync_note_tags(tx, account_id, id, &note.content).await?;
    if let Some(ids) = &relations.references {
        relations::sync_references(tx, account_id, id, ids).await?;
    }
    relations::link_attachments(tx, account_id, id, &relations.attachment_paths).await?;

    // The embedding enqueue that PostgreSQL performs from a trigger.
    if let Some(generation) = generation {
        enqueue_note(
            tx,
            &EnqueueRequest {
                generation_id: generation.id,
                note_id: id,
                revision: 0,
                content: &note.content,
                is_recycle: false,
                account_id: Some(account_id),
                model: &generation.model,
                dimensions: generation.dimensions,
                chunk_version: generation.chunk_version,
            },
        )
        .await?;
    }

    if automatic_organization {
        super::organization::Repository::note_changed_on(tx, account_id, id, true).await?;
    }

    let row = sqlx::query(&format!("SELECT {COLUMNS} FROM notes WHERE id=?"))
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    let created = note_from_row(&row)?;
    enqueue_note_webhook(
        tx,
        "create",
        "blinko.note.create",
        note_webhook_data(&created),
    )
    .await?;
    Ok(created)
}
pub(crate) async fn create_in_transaction(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    owner: i64,
    note: &NewNote,
    relations: &NoteRelations,
) -> AppResult<Note> {
    let generation = active_generation_on(tx).await?;
    create_on(
        tx,
        owner,
        note,
        relations,
        &generation,
        true,
        NoteFlags::default(),
    )
    .await
}
/// Inserts a note that came from a portable import.
///
/// Two differences from [`create_in_transaction`], both deliberate:
///
/// - The portable flags are written as given. An imported note that was archived or
///   in the recycle bin must arrive in that state; creating it live and then updating
///   it would emit a create webhook and a revision bump that describe a state the
///   note never actually had.
/// - Automatic organization is suppressed, matching the PostgreSQL importer's
///   `blinko.organization_suppress` setting. Importing a thousand notes must not
///   enqueue a thousand LLM organization jobs the user never asked for.
pub(crate) async fn create_imported_in_transaction(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    owner: i64,
    note: &NewNote,
    flags: NoteFlags,
    relations: &NoteRelations,
) -> AppResult<Note> {
    let generation = active_generation_on(tx).await?;
    create_on(tx, owner, note, relations, &generation, false, flags).await
}
pub(crate) async fn update_in_transaction(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    owner: i64,
    note: i64,
    patch: &NotePatch,
    relations: &NoteRelations,
) -> AppResult<Option<Note>> {
    let generation = active_generation_on(tx).await?;
    if !update_on(tx, owner, note, patch, relations, &generation, true).await? {
        return Ok(None);
    }
    let row = sqlx::query(&format!("SELECT {COLUMNS} FROM notes WHERE id=?"))
        .bind(note)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    row.as_ref().map(note_from_row).transpose()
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
        for statement in crate::sqlite::schema::WEBHOOK_SLICE {
            sqlx::query::<Sqlite>(statement)
                .execute(&pool)
                .await
                .expect("webhook schema applies");
        }
        for statement in crate::sqlite::attachments::SCHEMA {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .expect("attachment schema applies");
        }
        pool
    }

    fn repo(pool: SqlitePool) -> SqliteNoteRepository {
        SqliteNoteRepository {
            pool,
            active_generation: None,
            automatic_organization: false,
        }
    }

    fn new_note(content: &str) -> NewNote {
        NewNote {
            content: content.to_owned(),
            ..NewNote::default()
        }
    }

    #[tokio::test]
    async fn create_then_find_round_trips_every_field() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let mut note = new_note("hello");
        note.note_type = 1;
        note.is_top = true;
        note.metadata = Some(serde_json::json!({"color": "amber"}));
        note.sort_order = 5;

        let created = notes
            .create_with_relations(7, &note, &NoteRelations::default())
            .await
            .expect("create");

        assert!(created.id > 0);
        assert_eq!(created.content, "hello");
        assert_eq!(created.note_type, 1);
        assert!(created.is_top);
        assert_eq!(created.sort_order, 5);
        assert_eq!(created.account_id, Some(7));
        assert_eq!(
            created.metadata.as_ref().expect("metadata")["color"],
            "amber"
        );
        assert!(!created.is_recycle);

        let found = notes.find_owned(7, created.id).await.expect("find");
        assert_eq!(found.expect("present").id, created.id);
    }

    #[tokio::test]
    async fn note_writes_queue_a_webhook_when_one_is_enabled() {
        let pool = pool().await;
        crate::sqlite::webhook::update_webhook_config(
            &pool,
            Some("https://example.test/hook".to_owned()),
            Some("s3cret".to_owned()),
            true,
        )
        .await
        .expect("enable webhook");
        let notes = repo(pool.clone());

        let created = notes
            .create_with_relations(7, &new_note("hook me"), &NoteRelations::default())
            .await
            .expect("create");
        notes
            .update_with_relations(
                7,
                created.id,
                &NotePatch {
                    content: Some("changed".to_owned()),
                    ..Default::default()
                },
                &NoteRelations::default(),
            )
            .await
            .expect("update");
        notes.delete_owned(7, created.id).await.expect("delete");

        // One event per write, in write order, and each one has its job. A missing
        // job would leave a delivery row that no worker can ever settle.
        let types: Vec<String> =
            sqlx::query_scalar(r#"SELECT "webhook_type" FROM "webhook_deliveries" ORDER BY rowid"#)
                .fetch_all(&pool)
                .await
                .expect("deliveries");
        assert_eq!(types, vec!["create", "update", "delete"]);

        let jobs: i64 =
            sqlx::query_scalar(r#"SELECT count(*) FROM "jobs" WHERE "kind" = 'webhook.delivery'"#)
                .fetch_one(&pool)
                .await
                .expect("jobs");
        assert_eq!(jobs, 3);
    }

    #[tokio::test]
    async fn history_version_one_is_written_with_the_note() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("body"), &NoteRelations::default())
            .await
            .expect("create");

        let (version, content): (i64, String) = sqlx::query_as::<Sqlite, (i64, String)>(
            r#"SELECT "version","content" FROM "noteHistory" WHERE "noteId"=?"#,
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .expect("history row");
        assert_eq!(version, 1);
        assert_eq!(content, "body");
    }

    #[tokio::test]
    async fn another_account_cannot_read_the_note() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("private"), &NoteRelations::default())
            .await
            .expect("create");

        assert!(
            notes
                .find_owned(8, created.id)
                .await
                .expect("find")
                .is_none()
        );
    }

    #[tokio::test]
    async fn internal_share_grants_read_access() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("shared"), &NoteRelations::default())
            .await
            .expect("create");
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "noteInternalShare"("noteId","accountId") VALUES(?,?)"#,
        )
        .bind(created.id)
        .bind(8)
        .execute(&pool)
        .await
        .expect("share row");

        assert!(
            notes
                .find_owned(8, created.id)
                .await
                .expect("find")
                .is_some()
        );
    }

    #[tokio::test]
    async fn create_enqueues_embedding_only_when_a_generation_is_active() {
        let pool = pool().await;
        let without = repo(pool.clone());
        without
            .create_with_relations(7, &new_note("no generation"), &NoteRelations::default())
            .await
            .expect("create");
        let jobs: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "jobs""#)
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(jobs, 0);

        let mut with = repo(pool.clone());
        with.active_generation = Some(ActiveGeneration {
            id: 1,
            model: "m".to_owned(),
            dimensions: 3,
            chunk_version: 1,
        });
        with.create_with_relations(7, &new_note("with generation"), &NoteRelations::default())
            .await
            .expect("create");

        let jobs: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "jobs""#)
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(jobs, 1);
    }

    #[tokio::test]
    async fn list_orders_by_top_then_sort_order_then_time() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        // `NoteListQuery::default()` orders by `updatedAt`, not `createdAt`. Leaving
        // `updated_at_millis` unset made all three notes fall back to the same
        // `now_millis()` value, so the third sort key compared equal and SQLite was
        // free to return them in row order - the test passed or failed depending on
        // whether the inserts crossed a millisecond boundary.
        let mut normal = new_note("normal");
        normal.created_at_millis = Some(2_000);
        normal.updated_at_millis = Some(2_000);
        let mut pinned = new_note("pinned");
        pinned.is_top = true;
        pinned.created_at_millis = Some(1_000);
        pinned.updated_at_millis = Some(1_000);
        let mut later = new_note("later");
        later.created_at_millis = Some(3_000);
        later.updated_at_millis = Some(3_000);

        for note in [&normal, &pinned, &later] {
            notes
                .create_with_relations(7, note, &NoteRelations::default())
                .await
                .expect("create");
        }

        let hits = notes
            .list_owned(7, &NoteListQuery::default())
            .await
            .expect("list");
        let contents: Vec<&str> = hits.iter().map(|note| note.content.as_str()).collect();
        // Pinned first, then newest-first among the rest.
        assert_eq!(contents, vec!["pinned", "later", "normal"]);
    }

    #[tokio::test]
    async fn list_respects_recycle_and_search() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        notes
            .create_with_relations(7, &new_note("Alpha Note"), &NoteRelations::default())
            .await
            .expect("create");
        notes
            .create_with_relations(7, &new_note("beta"), &NoteRelations::default())
            .await
            .expect("create");

        let searching = NoteListQuery {
            search_text: Some("alpha".to_owned()),
            ..Default::default()
        };
        let hits = notes.list_owned(7, &searching).await.expect("list");
        assert_eq!(hits.len(), 1, "search must be case-insensitive");
        assert_eq!(hits[0].content, "Alpha Note");

        let recycling = NoteListQuery {
            is_recycle: true,
            ..Default::default()
        };
        assert!(
            notes
                .list_owned(7, &recycling)
                .await
                .expect("list")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn todo_filter_excludes_plain_notes() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let query = NoteListQuery {
            has_todo: true,
            ..Default::default()
        };
        notes.create_owned(7, &new_note("plain")).await.unwrap();
        notes
            .create_owned(7, &new_note("- [ ] task"))
            .await
            .unwrap();
        let found = notes.list_owned(7, &query).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].content, "- [ ] task");
    }

    #[tokio::test]
    async fn delete_is_scoped_to_the_owner() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("mine"), &NoteRelations::default())
            .await
            .expect("create");

        assert!(!notes.delete_owned(8, created.id).await.expect("delete"));
        assert!(notes.delete_owned(7, created.id).await.expect("delete"));
        assert!(
            notes
                .find_owned(7, created.id)
                .await
                .expect("find")
                .is_none()
        );
    }

    #[tokio::test]
    async fn update_bumps_revision_and_keeps_the_previous_content_as_history() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("v1"), &NoteRelations::default())
            .await
            .expect("create");

        let patch = NotePatch {
            content: Some("v2".to_owned()),
            ..Default::default()
        };
        let updated = notes
            .update_with_relations(7, created.id, &patch, &NoteRelations::default())
            .await
            .expect("update")
            .expect("present");
        assert_eq!(updated.content, "v2");

        let revision: i64 =
            sqlx::query_scalar::<Sqlite, i64>(r#"SELECT "revision" FROM "notes" WHERE "id" = ?"#)
                .bind(created.id)
                .fetch_one(&pool)
                .await
                .expect("revision");
        assert_eq!(revision, 1, "content change must move the counter");

        let (version, content): (i64, String) = sqlx::query_as::<Sqlite, (i64, String)>(
            r#"SELECT "version","content" FROM "noteHistory"
                WHERE "noteId" = ? ORDER BY "version" DESC LIMIT 1"#,
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .expect("history");
        assert_eq!(version, 2);
        assert_eq!(content, "v1", "history stores the replaced content");
    }

    #[tokio::test]
    async fn a_metadata_only_update_does_not_touch_revision() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("same"), &NoteRelations::default())
            .await
            .expect("create");

        let patch = NotePatch {
            metadata: Some(serde_json::json!({"pinnedBy": "hand"})),
            ..Default::default()
        };
        notes
            .update_with_relations(7, created.id, &patch, &NoteRelations::default())
            .await
            .expect("update")
            .expect("present");

        let revision: i64 =
            sqlx::query_scalar::<Sqlite, i64>(r#"SELECT "revision" FROM "notes" WHERE "id" = ?"#)
                .bind(created.id)
                .fetch_one(&pool)
                .await
                .expect("revision");
        assert_eq!(revision, 0, "unchanged content must not re-embed");
    }

    #[tokio::test]
    async fn metadata_updates_merge_instead_of_replacing() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let mut note = new_note("body");
        note.metadata = Some(serde_json::json!({"color": "amber", "size": 2}));
        let created = notes
            .create_with_relations(7, &note, &NoteRelations::default())
            .await
            .expect("create");

        let patch = NotePatch {
            metadata: Some(serde_json::json!({"color": "blue"})),
            ..Default::default()
        };
        let updated = notes
            .update_with_relations(7, created.id, &patch, &NoteRelations::default())
            .await
            .expect("update")
            .expect("present");

        let metadata = updated.metadata.expect("metadata");
        assert_eq!(metadata["color"], "blue");
        assert_eq!(metadata["size"], 2, "unmentioned keys must survive");
    }

    #[tokio::test]
    async fn recycling_a_note_removes_its_vectors_and_pending_work() {
        let pool = pool().await;
        let mut notes = repo(pool.clone());
        notes.active_generation = Some(ActiveGeneration {
            id: 1,
            model: "m".to_owned(),
            dimensions: 3,
            chunk_version: 1,
        });
        let created = notes
            .create_with_relations(7, &new_note("indexed"), &NoteRelations::default())
            .await
            .expect("create");
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "note_embeddings"("generation_id","note_id","chunk_index","revision","content_hash","content","dimensions","embedding")
               VALUES(1,?,0,0,'h','indexed',3,x'00000000')"#,
        )
        .bind(created.id)
        .execute(&pool)
        .await
        .expect("embedding row");

        let patch = NotePatch {
            is_recycle: Some(true),
            ..Default::default()
        };
        notes
            .update_with_relations(7, created.id, &patch, &NoteRelations::default())
            .await
            .expect("update")
            .expect("present");

        let vectors: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "note_embeddings" WHERE "note_id" = ?"#,
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .expect("count");
        let work: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "rag_work" WHERE "note_id" = ?"#,
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(vectors, 0, "a recycled note must not stay searchable");
        assert_eq!(work, 0);
    }

    #[tokio::test]
    async fn a_shared_editor_cannot_change_owner_only_state() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("shared"), &NoteRelations::default())
            .await
            .expect("create");
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "noteInternalShare"("noteId","accountId","canEdit") VALUES(?,?,1)"#,
        )
        .bind(created.id)
        .bind(8)
        .execute(&pool)
        .await
        .expect("share row");

        // Editing content is allowed.
        let patch = NotePatch {
            content: Some("edited".to_owned()),
            ..Default::default()
        };
        assert!(
            notes
                .update_with_relations(8, created.id, &patch, &NoteRelations::default())
                .await
                .expect("update")
                .is_some()
        );

        // Changing the recycle flag is not.
        let forbidden = NotePatch {
            is_recycle: Some(true),
            ..Default::default()
        };
        let error = notes
            .update_with_relations(8, created.id, &forbidden, &NoteRelations::default())
            .await
            .expect_err("must refuse");
        assert!(error.to_string().contains("owner-only"), "got: {error}");
    }

    #[tokio::test]
    async fn content_tags_are_created_linked_and_garbage_collected() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(
                7,
                &new_note("see #work/rust and #ideas"),
                &NoteRelations::default(),
            )
            .await
            .expect("create");

        let tags: Vec<String> = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT t."name" FROM "tag" t
                JOIN "tagsToNote" ttn ON ttn."tagId" = t."id"
                WHERE ttn."noteId" = ? ORDER BY t."name""#,
        )
        .bind(created.id)
        .fetch_all(&pool)
        .await
        .expect("tags");
        // A path is materialised as one row per segment, so `#work/rust` yields
        // `work` and `rust`, linked by `parent` - not a single "work/rust" name.
        assert_eq!(tags, vec!["ideas", "rust", "work"]);

        let rust_parent: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT p."name" FROM "tag" c JOIN "tag" p ON p."id" = c."parent"
                WHERE c."name" = 'rust'"#,
        )
        .fetch_one(&pool)
        .await
        .expect("parent");
        assert_eq!(rust_parent, "work");

        let patch = NotePatch {
            content: Some("only #ideas left".to_owned()),
            ..Default::default()
        };
        notes
            .update_with_relations(7, created.id, &patch, &NoteRelations::default())
            .await
            .expect("update")
            .expect("present");

        let remaining: Vec<String> = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT t."name" FROM "tag" t
                JOIN "tagsToNote" ttn ON ttn."tagId" = t."id"
                WHERE ttn."noteId" = ?"#,
        )
        .bind(created.id)
        .fetch_all(&pool)
        .await
        .expect("tags");
        assert_eq!(remaining, vec!["ideas"]);

        // `work` lost its only child, so it must be gone as well - otherwise the tag
        // tree accumulates empty parents on every edit.
        let orphans: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "tag" WHERE "name" = 'work'"#,
        )
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(orphans, 0);
    }

    #[tokio::test]
    async fn references_are_rewritten_and_reject_foreign_notes() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let target = notes
            .create_with_relations(7, &new_note("target"), &NoteRelations::default())
            .await
            .expect("create");
        let source = notes
            .create_with_relations(
                7,
                &new_note("source"),
                &NoteRelations {
                    references: Some(vec![target.id]),
                    attachment_paths: Vec::new(),
                },
            )
            .await
            .expect("create");

        let linked: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "noteReference" WHERE "fromNoteId" = ? AND "toNoteId" = ?"#,
        )
        .bind(source.id)
        .bind(target.id)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(linked, 1);

        // A note owned by someone else must not be referenceable, and the failed
        // attempt must not clear the existing link.
        let foreign = notes
            .create_with_relations(8, &new_note("foreign"), &NoteRelations::default())
            .await
            .expect("create");
        let error = notes
            .update_with_relations(
                7,
                source.id,
                &NotePatch::default(),
                &NoteRelations {
                    references: Some(vec![foreign.id]),
                    attachment_paths: Vec::new(),
                },
            )
            .await
            .expect_err("must refuse");
        assert!(error.to_string().contains("referenced note not found"));

        let still_linked: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "noteReference" WHERE "fromNoteId" = ?"#,
        )
        .bind(source.id)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(still_linked, 1, "the old link must survive a rejected save");

        notes
            .update_with_relations(
                7,
                source.id,
                &NotePatch::default(),
                &NoteRelations {
                    references: Some(Vec::new()),
                    attachment_paths: Vec::new(),
                },
            )
            .await
            .expect("clear")
            .expect("present");
        let cleared: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "noteReference" WHERE "fromNoteId" = ?"#,
        )
        .bind(source.id)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(cleared, 0);
    }

    #[tokio::test]
    async fn attachment_links_are_all_or_nothing() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        for (path, state) in [("a.png", "ready"), ("b.png", "ready"), ("c.png", "pending")] {
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "attachments"("path","storageState","type","accountId","updatedAt")
                   VALUES(?,?,'file',7,0)"#,
            )
            .bind(path)
            .bind(state)
            .execute(&pool)
            .await
            .expect("attachment");
        }

        let created = notes
            .create_with_relations(
                7,
                &new_note("with file"),
                &NoteRelations {
                    references: None,
                    attachment_paths: vec!["a.png".to_owned(), "b.png".to_owned()],
                },
            )
            .await
            .expect("create");
        let linked: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "attachments" WHERE "noteId" = ?"#,
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(linked, 2);

        // One unavailable path must abort the whole link, not link the other one.
        let error = notes
            .update_with_relations(
                7,
                created.id,
                &NotePatch::default(),
                &NoteRelations {
                    references: None,
                    attachment_paths: vec![
                        "a.png".to_owned(),
                        "b.png".to_owned(),
                        "c.png".to_owned(),
                    ],
                },
            )
            .await
            .expect_err("must refuse");
        assert!(error.to_string().contains("not found or not ready"));
    }

    #[tokio::test]
    async fn deleting_a_note_removes_its_vectors() {
        let pool = pool().await;
        let notes = repo(pool.clone());
        let created = notes
            .create_with_relations(7, &new_note("gone soon"), &NoteRelations::default())
            .await
            .expect("create");
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "note_embeddings"("generation_id","note_id","chunk_index","revision","content_hash","content","dimensions","embedding")
               VALUES(1,?,0,0,'h','gone soon',3,x'00000000')"#,
        )
        .bind(created.id)
        .execute(&pool)
        .await
        .expect("embedding row");

        assert!(notes.delete_owned(7, created.id).await.expect("delete"));
        let vectors: i64 = sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "note_embeddings" WHERE "note_id" = ?"#,
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(vectors, 0);
    }
}
