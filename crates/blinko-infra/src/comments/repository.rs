use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::comment::{Comment, CommentAccount, CommentList, NewComment},
    ports::comments::CommentRepository,
};
use sqlx::{FromRow, PgPool};

#[derive(Clone, Debug)]
pub struct PostgresCommentRepository {
    pool: PgPool,
}

impl PostgresCommentRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn can_access_note(
        &self,
        viewer_account_id: Option<i32>,
        note_id: i32,
    ) -> AppResult<bool> {
        let accessible:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "notes" n WHERE n."id"=$1 AND (n."accountId"=$2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"=n."id" AND s."accountId"=$2) OR (n."isShare" AND NOT n."isRecycle" AND n."sharePassword"='' AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now()))))"#).bind(note_id).bind(viewer_account_id).fetch_one(&self.pool).await.map_err(|e|AppError::unavailable("postgres comments",e.to_string()))?;
        Ok(accessible)
    }

    async fn load_replies(&self, parent_id: i32) -> AppResult<Vec<Comment>> {
        let rows = self.load_children(parent_id).await?;
        let mut comments = Vec::with_capacity(rows.len());
        for row in rows {
            let mut comment: Comment = row.into();
            comment.replies =
                Box::pin(self.load_replies(i32::try_from(comment.id).map_err(|_| {
                    AppError::Internal("comment id outside PostgreSQL INTEGER range".to_owned())
                })?))
                .await?;
            comments.push(comment);
        }
        Ok(comments)
    }

    async fn load_children(&self, parent_id: i32) -> AppResult<Vec<CommentRow>> {
        sqlx::query_as::<_, CommentRow>(&comment_select(
            r#"WHERE c."parentId" = $1 ORDER BY c."createdAt" ASC"#,
        ))
        .bind(parent_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))
    }
}

#[derive(Debug, FromRow)]
struct CommentRow {
    id: i32,
    content: String,
    account_id: Option<i32>,
    guest_name: Option<String>,
    guest_ip: Option<String>,
    guest_ua: Option<String>,
    note_id: i32,
    parent_id: Option<i32>,
    created_at_millis: i64,
    updated_at_millis: i64,
    account_name: Option<String>,
    account_nickname: Option<String>,
    account_image: Option<String>,
}

impl From<CommentRow> for Comment {
    fn from(row: CommentRow) -> Self {
        let account = row.account_id.map(|id| CommentAccount {
            id: i64::from(id),
            name: row.account_name.unwrap_or_default(),
            nickname: row.account_nickname.unwrap_or_default(),
            image: row.account_image.unwrap_or_default(),
        });
        Self {
            id: i64::from(row.id),
            content: row.content,
            account_id: row.account_id.map(i64::from),
            guest_name: row.guest_name,
            guest_ip: row.guest_ip,
            guest_ua: row.guest_ua,
            note_id: i64::from(row.note_id),
            parent_id: row.parent_id.map(i64::from),
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
            account,
            replies: Vec::new(),
        }
    }
}

#[async_trait]
impl CommentRepository for PostgresCommentRepository {
    async fn create(&self, viewer_account_id: Option<i64>, comment: &NewComment) -> AppResult<()> {
        let viewer = viewer_account_id
            .map(|id| pg_id(id, "account"))
            .transpose()?;
        let note_id = pg_id(comment.note_id, "note")?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| AppError::unavailable("postgres comments", e.to_string()))?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let locked: Option<i32> =
            sqlx::query_scalar(r#"SELECT "id" FROM "notes" WHERE "id"=$1 FOR SHARE"#)
                .bind(note_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| AppError::unavailable("postgres comments", e.to_string()))?;
        let allowed:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "notes" n WHERE n."id"=$1 AND (n."accountId"=$2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"=n."id" AND s."accountId"=$2) OR (n."isShare" AND NOT n."isRecycle" AND n."sharePassword"='' AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now()))))"#).bind(note_id).bind(viewer).fetch_one(&mut *tx).await.map_err(|e|AppError::unavailable("postgres comments",e.to_string()))?;
        if locked.is_none() || !allowed {
            return Err(AppError::Forbidden(
                "You do not have permission to comment on this note".into(),
            ));
        }

        if let Some(parent_id) = comment.parent_id {
            let parent_id = pg_id(parent_id, "comment")?;
            let exists: Option<i32> = sqlx::query_scalar(
                r#"SELECT "id" FROM "comments" WHERE "id" = $1 AND "noteId" = $2"#,
            )
            .bind(parent_id)
            .bind(note_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))?;
            if exists.is_none() {
                return Err(AppError::NotFound("Parent comment not found".to_owned()));
            }
        }

        let guest_name = if viewer.is_none() {
            Some(
                comment
                    .guest_name
                    .clone()
                    .unwrap_or_else(|| "void-anon".to_owned()),
            )
        } else {
            None
        };

        sqlx::query(
            r#"
            INSERT INTO "comments" (
                "content", "accountId", "guestName", "guestIP", "guestUA",
                "noteId", "parentId", "updatedAt"
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, now())
            "#,
        )
        .bind(&comment.content)
        .bind(viewer)
        .bind(guest_name)
        .bind(&comment.guest_ip)
        .bind(&comment.guest_ua)
        .bind(note_id)
        .bind(
            comment
                .parent_id
                .map(|id| pg_id(id, "comment"))
                .transpose()?,
        )
        .execute(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))?;

        tx.commit()
            .await
            .map_err(|e| AppError::unavailable("postgres comments", e.to_string()))?;
        Ok(())
    }

    async fn count(&self, account_id: i64, note_id: i64) -> AppResult<i64> {
        let account_id = pg_id(account_id, "account")?;
        let note_id = pg_id(note_id, "note")?;
        if !self.can_access_note(Some(account_id), note_id).await? {
            return Err(AppError::Forbidden(
                "You do not have permission to view comments for this note".to_owned(),
            ));
        }
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "comments" WHERE "noteId" = $1"#)
            .bind(note_id)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))
    }

    async fn list(
        &self,
        viewer_account_id: Option<i64>,
        note_id: i64,
        page: u32,
        size: u32,
        ascending: bool,
    ) -> AppResult<CommentList> {
        let viewer = viewer_account_id
            .map(|id| pg_id(id, "account"))
            .transpose()?;
        let note_id = pg_id(note_id, "note")?;
        if !self.can_access_note(viewer, note_id).await? {
            return Err(AppError::Forbidden(
                "You do not have permission to view comments for this note".to_owned(),
            ));
        }

        let total: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM "comments" WHERE "noteId" = $1 AND "parentId" IS NULL"#,
        )
        .bind(note_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))?;

        let direction = if ascending { "ASC" } else { "DESC" };
        let sql = comment_select(&format!(
            r#"WHERE c."noteId" = $1 AND c."parentId" IS NULL ORDER BY c."createdAt" {direction} LIMIT $2 OFFSET $3"#
        ));
        let rows = sqlx::query_as::<_, CommentRow>(&sql)
            .bind(note_id)
            .bind(i64::from(size.clamp(1, 200)))
            .bind(i64::from(page.max(1).saturating_sub(1)) * i64::from(size.clamp(1, 200)))
            .fetch_all(&self.pool)
            .await
            .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))?;

        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let mut comment: Comment = row.into();
            comment.replies = Box::pin(self.load_replies(pg_id(comment.id, "comment")?)).await?;
            items.push(comment);
        }

        Ok(CommentList { total, items })
    }

    async fn update(&self, account_id: i64, comment_id: i64, content: &str) -> AppResult<Comment> {
        let account_id = pg_id(account_id, "account")?;
        let comment_id = pg_id(comment_id, "comment")?;
        let updated_id: Option<i32> = sqlx::query_scalar(
            r#"
            UPDATE "comments"
            SET "content" = $3, "updatedAt" = now()
            WHERE "id" = $1 AND "accountId" = $2
            RETURNING "id"
            "#,
        )
        .bind(comment_id)
        .bind(account_id)
        .bind(content)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))?;

        let Some(updated_id) = updated_id else {
            return Err(AppError::NotFound(
                "Comment not found or no permission".to_owned(),
            ));
        };

        sqlx::query_as::<_, CommentRow>(&comment_select(r#"WHERE c."id" = $1"#))
            .bind(updated_id)
            .fetch_one(&self.pool)
            .await
            .map(Into::into)
            .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))
    }

    async fn delete(&self, account_id: i64, comment_id: i64) -> AppResult<bool> {
        let account_id = pg_id(account_id, "account")?;
        let comment_id = pg_id(comment_id, "comment")?;
        let guard = crate::maintenance::Maintenance::new(&self.pool)
            .shared()
            .await?;
        let changed = sqlx::query(
            r#"WITH RECURSIVE subtree AS (
          SELECT c."id" FROM "comments" c JOIN "notes" n ON n."id"=c."noteId"
          WHERE c."id"=$1 AND (c."accountId"=$2 OR n."accountId"=$2)
          UNION ALL SELECT c."id" FROM "comments" c JOIN subtree t ON c."parentId"=t."id"
        ) DELETE FROM "comments" WHERE "id" IN(SELECT "id" FROM subtree)"#,
        )
        .bind(comment_id)
        .bind(account_id)
        .execute(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres comments", error.to_string()))?
        .rows_affected();
        drop(guard);
        if changed == 0 {
            return Err(AppError::NotFound(
                "Comment not found or no permission".into(),
            ));
        }
        Ok(true)
    }
}

fn comment_select(suffix: &str) -> String {
    format!(
        r#"
        SELECT
            c."id",
            c."content",
            c."accountId" AS account_id,
            c."guestName" AS guest_name,
            c."guestIP" AS guest_ip,
            c."guestUA" AS guest_ua,
            c."noteId" AS note_id,
            c."parentId" AS parent_id,
            (EXTRACT(EPOCH FROM c."createdAt") * 1000)::bigint AS created_at_millis,
            (EXTRACT(EPOCH FROM c."updatedAt") * 1000)::bigint AS updated_at_millis,
            a."name" AS account_name,
            a."nickname" AS account_nickname,
            a."image" AS account_image
        FROM "comments" c
        LEFT JOIN "accounts" a ON a."id" = c."accountId"
        {suffix}
        "#
    )
}

fn pg_id(id: i64, kind: &str) -> AppResult<i32> {
    i32::try_from(id)
        .map_err(|_| AppError::Internal(format!("{kind} id is outside PostgreSQL INTEGER range")))
}
