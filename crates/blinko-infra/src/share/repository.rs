use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::{
        note::Note,
        reference::{NoteReferenceRelations, NoteReferenceSummary},
        share::{
            PublicShareDetail, PublicShareDetailError, PublicShareListQuery, PublicSharedNote,
            ShareAttachment, ShareNoteRequest, ShareOwner, ShareTagRelation,
        },
        tag::Tag,
    },
    ports::share::ShareRepository,
};
use rand::Rng;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

use crate::notes::{NOTE_COLUMNS, NoteRow};

#[derive(Clone, Debug)]
pub struct PostgresShareRepository {
    pool: PgPool,
}

impl PostgresShareRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn hydrate(
        &self,
        note: Note,
        with_tags: bool,
        with_references: bool,
    ) -> AppResult<PublicSharedNote> {
        let owner = match note.account_id {
            Some(account_id) => sqlx::query_as::<_, OwnerRow>(
                r#"
                    SELECT "id", "name", "nickname", "image"
                    FROM "accounts"
                    WHERE "id" = $1
                    "#,
            )
            .bind(pg_id(account_id, "account")?)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?
            .map(Into::into),
            None => None,
        };

        let attachments = sqlx::query_as::<_, AttachmentRow>(
            r#"
            SELECT
                "id",
                "isShare" AS is_share,
                "sharePassword" AS share_password,
                "name",
                "path",
                "size"::TEXT AS size,
                "type" AS attachment_type,
                $1::int AS note_id,
                "accountId" AS account_id,
                COALESCE((SELECT sort_order FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=attachments.id),"sortOrder") AS sort_order,
                (EXTRACT(EPOCH FROM "createdAt") * 1000)::BIGINT AS created_at_millis,
                (EXTRACT(EPOCH FROM "updatedAt") * 1000)::BIGINT AS updated_at_millis,
                "perfixPath" AS prefix_path,
                "depth",
                "metadata",
                ARRAY(SELECT DISTINCT f.source_path FROM file_operations f
                      WHERE f.attachment_id=attachments.id AND f.state='completed'
                        AND NOT EXISTS(SELECT 1 FROM attachments current WHERE current.path=f.source_path)
                        AND NOT EXISTS(SELECT 1 FROM file_operations conflict WHERE conflict.source_path=f.source_path AND conflict.state='completed' AND conflict.attachment_id<>f.attachment_id)
                      ORDER BY f.source_path) AS alias_paths
            FROM "attachments"
            WHERE ("noteId"=$1 OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=$1 AND na.attachment_id=attachments.id))
              AND "storageState" = 'ready'
            ORDER BY sort_order ASC, "id" ASC
            "#,
        )
        .bind(pg_id(note.id, "note")?)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?
        .into_iter()
        .map(Into::into)
        .collect();

        let tags = if with_tags {
            sqlx::query_as::<_, ShareTagRow>(
                r#"
                SELECT
                    rel."id",
                    rel."noteId" AS note_id,
                    rel."tagId" AS tag_id,
                    t."name" AS tag_name,
                    t."icon" AS tag_icon,
                    t."parent" AS tag_parent,
                    t."sortOrder" AS tag_sort_order,
                    t."accountId" AS tag_account_id,
                    (EXTRACT(EPOCH FROM t."createdAt") * 1000)::BIGINT AS tag_created_at_millis,
                    (EXTRACT(EPOCH FROM t."updatedAt") * 1000)::BIGINT AS tag_updated_at_millis
                FROM "tagsToNote" rel
                JOIN "tag" t ON t."id" = rel."tagId"
                WHERE rel."noteId" = $1
                ORDER BY rel."id" ASC
                "#,
            )
            .bind(pg_id(note.id, "note")?)
            .fetch_all(&self.pool)
            .await
            .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?
            .into_iter()
            .map(Into::into)
            .collect()
        } else {
            Vec::new()
        };

        let references = if with_references {
            self.load_references(note.id).await?
        } else {
            NoteReferenceRelations::default()
        };

        let comment_count: i64 =
            sqlx::query_scalar(r#"SELECT COUNT(*) FROM "comments" WHERE "noteId" = $1"#)
                .bind(pg_id(note.id, "note")?)
                .fetch_one(&self.pool)
                .await
                .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?;
        let history_count: i64 =
            sqlx::query_scalar(r#"SELECT COUNT(*) FROM "noteHistory" WHERE "noteId" = $1"#)
                .bind(pg_id(note.id, "note")?)
                .fetch_one(&self.pool)
                .await
                .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?;

        Ok(PublicSharedNote {
            note,
            owner,
            attachments,
            tags,
            references,
            comment_count,
            history_count,
        })
    }

    async fn load_references(&self, note_id: i64) -> AppResult<NoteReferenceRelations> {
        let note_id = pg_id(note_id, "note")?;
        let references = sqlx::query_as::<_, ReferenceRow>(
            r#"
            SELECT
                n."id" AS note_id,
                n."content",
                (EXTRACT(EPOCH FROM n."createdAt") * 1000)::BIGINT AS created_at_millis,
                (EXTRACT(EPOCH FROM n."updatedAt") * 1000)::BIGINT AS updated_at_millis
            FROM "noteReference" r
            JOIN "notes" n ON n."id" = r."toNoteId"
            WHERE r."fromNoteId" = $1
              AND n."isShare" AND NOT n."isRecycle" AND n."sharePassword" = ''
              AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate" > now())
              AND (n."shareMaxView" IS NULL OR n."shareMaxView" <= 0 OR COALESCE(n."shareViewCount",0) < n."shareMaxView")
            ORDER BY r."id" ASC
            "#,
        )
        .bind(note_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?
        .into_iter()
        .map(Into::into)
        .collect();

        let referenced_by = sqlx::query_as::<_, ReferenceRow>(
            r#"
            SELECT
                n."id" AS note_id,
                n."content",
                (EXTRACT(EPOCH FROM n."createdAt") * 1000)::BIGINT AS created_at_millis,
                (EXTRACT(EPOCH FROM n."updatedAt") * 1000)::BIGINT AS updated_at_millis
            FROM "noteReference" r
            JOIN "notes" n ON n."id" = r."fromNoteId"
            WHERE r."toNoteId" = $1
              AND n."isShare" AND NOT n."isRecycle" AND n."sharePassword" = ''
              AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate" > now())
              AND (n."shareMaxView" IS NULL OR n."shareMaxView" <= 0 OR COALESCE(n."shareViewCount",0) < n."shareMaxView")
            ORDER BY r."id" ASC
            "#,
        )
        .bind(note_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?
        .into_iter()
        .map(Into::into)
        .collect();

        Ok(NoteReferenceRelations {
            references,
            referenced_by,
        })
    }
}

#[async_trait]
impl ShareRepository for PostgresShareRepository {
    async fn public_access(
        &self,
        key: &str,
        password: Option<&str>,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        let row: Option<(i32,i32)> = sqlx::query_as(r#"SELECT n."accountId",n."id" FROM "notes" n WHERE n."shareEncryptedUrl"=$1 AND n."isShare" AND NOT n."isRecycle" AND n."sharePassword"=COALESCE($2,'') AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now()) AND (n."shareMaxView" IS NULL OR n."shareMaxView" <= 0 OR COALESCE(n."shareViewCount",0)<n."shareMaxView") AND ($3::BIGINT IS NULL OR EXISTS(SELECT 1 FROM "attachments" a WHERE a."id"=$3 AND (a."noteId"=n."id" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND a."accountId"=n."accountId" AND a."storageState"='ready'))"#)
            .bind(key).bind(password).bind(resource).fetch_optional(&self.pool).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        row.map(|(a, n)| (i64::from(a), i64::from(n)))
            .ok_or_else(|| AppError::NotFound("Share unavailable".into()))
    }
    async fn public_session_detail(&self, key: &str, ticket: &str) -> AppResult<PublicShareDetail> {
        let (_, id) = self.public_session_access(key, ticket, None).await?;
        let sql = format!("SELECT {NOTE_COLUMNS} FROM \"notes\" WHERE \"id\"=$1");
        let row = sqlx::query_as::<_, NoteRow>(&sql)
            .bind(pg_id(id, "note")?)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
        let note: Note = row.into();
        let has_password = !note.share_password.is_empty();
        Ok(PublicShareDetail {
            has_password,
            data: Some(self.hydrate(note, true, true).await?),
            error: None,
        })
    }
    async fn public_admit(
        &self,
        key: &str,
        password: Option<&str>,
        ticket: Option<&str>,
    ) -> AppResult<String> {
        if let Some(ticket) = ticket {
            self.public_session_access(key, ticket, None).await?;
            return Ok(ticket.into());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let note:Option<(i32,i64)>=sqlx::query_as(r#"SELECT "id","shareGeneration" FROM "notes" WHERE "shareEncryptedUrl"=$1 AND "sharePassword"=COALESCE($2,'') AND "isShare" AND NOT "isRecycle" AND ("shareExpiryDate" IS NULL OR "shareExpiryDate">now()) AND ("shareMaxView" IS NULL OR "shareMaxView"<=0 OR COALESCE("shareViewCount",0)<"shareMaxView") FOR UPDATE"#).bind(key).bind(password).fetch_optional(&mut *tx).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        let (id, generation) =
            note.ok_or_else(|| AppError::NotFound("Share unavailable".into()))?;
        sqlx::query(
            r#"UPDATE "notes" SET "shareViewCount"=COALESCE("shareViewCount",0)+1 WHERE "id"=$1"#,
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
        sqlx::query(r#"DELETE FROM "publicShareSession" WHERE "expiresAt"<=now()"#)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
        let ticket = uuid::Uuid::new_v4();
        sqlx::query(r#"INSERT INTO "publicShareSession" ("ticket","noteId","generation","expiresAt") VALUES ($1,$2,$3,now()+interval '30 minutes')"#).bind(ticket).bind(id).bind(generation).execute(&mut *tx).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
        Ok(ticket.to_string())
    }
    async fn public_session_access(
        &self,
        key: &str,
        ticket: &str,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        let ticket = uuid::Uuid::parse_str(ticket)
            .map_err(|_| AppError::NotFound("Share unavailable".into()))?;
        let row:Option<(i32,i32)>=sqlx::query_as(r#"SELECT n."accountId",n."id" FROM "notes" n JOIN "publicShareSession" s ON s."noteId"=n."id" AND s."generation"=n."shareGeneration" WHERE n."shareEncryptedUrl"=$1 AND s."ticket"=$2 AND s."expiresAt">now() AND n."isShare" AND NOT n."isRecycle" AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now()) AND ($3::BIGINT IS NULL OR EXISTS(SELECT 1 FROM "attachments" a WHERE a."id"=$3 AND (a."noteId"=n."id" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND a."accountId"=n."accountId" AND a."storageState"='ready'))"#).bind(key).bind(ticket).bind(resource).fetch_optional(&self.pool).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        row.map(|(a, n)| (i64::from(a), i64::from(n)))
            .ok_or_else(|| AppError::NotFound("Share unavailable".into()))
    }
    async fn public_session_comment(
        &self,
        key: &str,
        ticket: &str,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let ticket = uuid::Uuid::parse_str(ticket)
            .map_err(|_| AppError::NotFound("Share unavailable".into()))?;
        let note:Option<i32>=sqlx::query_scalar(r#"SELECT n."id" FROM "notes" n JOIN "publicShareSession" s ON s."noteId"=n."id" AND s."generation"=n."shareGeneration" WHERE n."shareEncryptedUrl"=$1 AND s."ticket"=$2 AND s."expiresAt">now() AND n."isShare" AND NOT n."isRecycle" AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now()) FOR SHARE OF n"#).bind(key).bind(ticket).fetch_optional(&mut *tx).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        let note = note.ok_or_else(|| AppError::NotFound("Share unavailable".into()))?;
        let parent = parent.map(|x| pg_id(x, "comment")).transpose()?;
        if let Some(parent) = parent {
            let valid: bool = sqlx::query_scalar(
                r#"SELECT EXISTS(SELECT 1 FROM "comments" WHERE "id"=$1 AND "noteId"=$2)"#,
            )
            .bind(parent)
            .bind(note)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
            if !valid {
                return Err(AppError::NotFound("Parent comment not found".into()));
            }
        }
        sqlx::query(r#"INSERT INTO "comments" ("content","noteId","parentId","guestName","accountId","updatedAt") VALUES ($1,$2,$3,$4,NULL,now())"#).bind(content).bind(note).bind(parent).bind(name).execute(&mut *tx).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))
    }
    async fn public_guest_comment(
        &self,
        key: &str,
        password: Option<&str>,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let note:Option<i32>=sqlx::query_scalar(r#"SELECT "id" FROM "notes" WHERE "shareEncryptedUrl"=$1 AND "isShare" AND NOT "isRecycle" AND "sharePassword"=COALESCE($2,'') AND ("shareExpiryDate" IS NULL OR "shareExpiryDate">now()) AND ("shareMaxView" IS NULL OR "shareMaxView" <= 0 OR COALESCE("shareViewCount",0)<"shareMaxView") FOR SHARE"#).bind(key).bind(password).fetch_optional(&mut *tx).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        let note = note.ok_or_else(|| AppError::NotFound("Share unavailable".into()))?;
        let parent = parent.map(|x| pg_id(x, "comment")).transpose()?;
        if let Some(parent) = parent {
            let valid: bool = sqlx::query_scalar(
                r#"SELECT EXISTS(SELECT 1 FROM "comments" WHERE "id"=$1 AND "noteId"=$2)"#,
            )
            .bind(parent)
            .bind(note)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))?;
            if !valid {
                return Err(AppError::NotFound("Parent comment not found".into()));
            }
        }
        sqlx::query(r#"INSERT INTO "comments" ("content","noteId","parentId","guestName","accountId","updatedAt") VALUES ($1,$2,$3,$4,NULL,now())"#).bind(content).bind(note).bind(parent).bind(name).execute(&mut *tx).await.map_err(|e|AppError::unavailable("postgres share",e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| AppError::unavailable("postgres share", e.to_string()))
    }
    async fn share_owned(
        &self,
        account_id: i64,
        note_id: i64,
        request: &ShareNoteRequest,
    ) -> AppResult<Option<Note>> {
        let account_id = pg_id(account_id, "account")?;
        let note_id = pg_id(note_id, "note")?;

        let existing_url: Option<Option<String>> = sqlx::query_scalar(
            r#"SELECT "shareEncryptedUrl" FROM "notes" WHERE "id" = $1 AND "accountId" = $2"#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?;

        let Some(existing_url) = existing_url else {
            return Ok(None);
        };

        let sql = if request.is_cancel {
            format!(
                r#"
                UPDATE "notes"
                SET
                    "isShare" = false,
                    "sharePassword" = '',
                    "shareExpiryDate" = NULL,
                    "shareEncryptedUrl" = NULL,
                    "updatedAt" = now()
                WHERE "id" = $1 AND "accountId" = $2
                RETURNING {NOTE_COLUMNS}
                "#
            )
        } else {
            format!(
                r#"
                UPDATE "notes"
                SET
                    "isShare" = true,
                    "shareEncryptedUrl" = $3,
                    "sharePassword" = CASE
                        WHEN $4::TEXT IS NULL THEN "sharePassword"
                        ELSE $4
                    END,
                    "shareExpiryDate" = CASE
                        WHEN $5::TEXT IS NULL THEN "shareExpiryDate"
                        ELSE $5::TEXT::TIMESTAMPTZ
                    END,
                    "updatedAt" = now()
                WHERE "id" = $1 AND "accountId" = $2
                RETURNING {NOTE_COLUMNS}
                "#
            )
        };

        let mut query = sqlx::query_as::<_, NoteRow>(&sql)
            .bind(note_id)
            .bind(account_id);
        if !request.is_cancel {
            let share_id = existing_url.unwrap_or_else(generate_share_id);
            query = query
                .bind(share_id)
                .bind(request.password.as_deref())
                .bind(request.expire_at.as_deref());
        }

        query
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.map(Into::into))
            .map_err(|error| AppError::unavailable("postgres share", error.to_string()))
    }

    async fn public_list(&self, query: &PublicShareListQuery) -> AppResult<Vec<PublicSharedNote>> {
        let search_text = (!query.search_text.is_empty()).then_some(query.search_text.as_str());
        let sql = format!(
            r#"
            SELECT {NOTE_COLUMNS}
            FROM "notes"
            WHERE "isShare" = true
              AND "sharePassword" = ''
              AND ("shareExpiryDate" > now() OR "shareExpiryDate" IS NULL)
              AND ($1::TEXT IS NULL OR "content" ILIKE '%' || $1 || '%')
            ORDER BY "isTop" DESC, "updatedAt" DESC
            LIMIT $2 OFFSET $3
            "#
        );
        let notes = sqlx::query_as::<_, NoteRow>(&sql)
            .bind(search_text)
            .bind(i64::from(query.normalized_size()))
            .bind(query.offset())
            .fetch_all(&self.pool)
            .await
            .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?;

        let mut result = Vec::with_capacity(notes.len());
        for note in notes {
            result.push(self.hydrate(note.into(), true, false).await?);
        }
        Ok(result)
    }

    async fn public_detail(
        &self,
        share_encrypted_url: &str,
        password: Option<&str>,
    ) -> AppResult<PublicShareDetail> {
        let sql = format!(
            r#"
            SELECT {NOTE_COLUMNS}
            FROM "notes"
            WHERE "shareEncryptedUrl" = $1
              AND "isShare" = true
              AND "isRecycle" = false
            LIMIT 1
            "#
        );
        let note = sqlx::query_as::<_, NoteRow>(&sql)
            .bind(share_encrypted_url)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| AppError::unavailable("postgres share", error.to_string()))?
            .map(Into::<Note>::into);

        let Some(note) = note else {
            return Ok(PublicShareDetail {
                has_password: false,
                data: None,
                error: None,
            });
        };

        if note
            .share_expiry_millis
            .is_some_and(|expiry| now_millis() > expiry)
        {
            return Ok(PublicShareDetail {
                has_password: false,
                data: None,
                error: Some(PublicShareDetailError::Expired),
            });
        }

        let has_password = !note.share_password.is_empty();
        if has_password {
            let Some(password) = password else {
                return Ok(PublicShareDetail {
                    has_password: true,
                    data: None,
                    error: None,
                });
            };
            if password != note.share_password {
                return Err(AppError::Internal("Password error".to_owned()));
            }
        }

        Ok(PublicShareDetail {
            has_password,
            data: Some(self.hydrate(note, false, true).await?),
            error: None,
        })
    }
}

#[derive(Debug, FromRow)]
struct OwnerRow {
    id: i32,
    name: String,
    nickname: String,
    image: String,
}

impl From<OwnerRow> for ShareOwner {
    fn from(row: OwnerRow) -> Self {
        Self {
            id: i64::from(row.id),
            name: row.name,
            nickname: row.nickname,
            image: row.image,
        }
    }
}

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
    alias_paths: Vec<String>,
}

impl From<AttachmentRow> for ShareAttachment {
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
            alias_paths: row.alias_paths,
            metadata: row.metadata,
        }
    }
}

#[derive(Debug, FromRow)]
struct ShareTagRow {
    id: i32,
    note_id: i32,
    tag_id: i32,
    tag_name: String,
    tag_icon: String,
    tag_parent: i32,
    tag_sort_order: i32,
    tag_account_id: Option<i32>,
    tag_created_at_millis: i64,
    tag_updated_at_millis: i64,
}

impl From<ShareTagRow> for ShareTagRelation {
    fn from(row: ShareTagRow) -> Self {
        Self {
            id: i64::from(row.id),
            note_id: i64::from(row.note_id),
            tag_id: i64::from(row.tag_id),
            tag: Tag {
                id: i64::from(row.tag_id),
                name: row.tag_name,
                icon: row.tag_icon,
                parent: i64::from(row.tag_parent),
                sort_order: row.tag_sort_order,
                account_id: row.tag_account_id.map(i64::from),
                created_at_millis: row.tag_created_at_millis,
                updated_at_millis: row.tag_updated_at_millis,
            },
        }
    }
}

#[derive(Debug, FromRow)]
struct ReferenceRow {
    note_id: i32,
    content: String,
    created_at_millis: i64,
    updated_at_millis: i64,
}

impl From<ReferenceRow> for NoteReferenceSummary {
    fn from(row: ReferenceRow) -> Self {
        Self {
            note_id: i64::from(row.note_id),
            content: row.content,
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
        }
    }
}

fn generate_share_id() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| {
            let index = rng.gen_range(0..ALPHABET.len());
            char::from(ALPHABET[index])
        })
        .collect()
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

fn pg_id(id: i64, kind: &str) -> AppResult<i32> {
    i32::try_from(id)
        .map_err(|_| AppError::Internal(format!("{kind} id is outside PostgreSQL INTEGER range")))
}
