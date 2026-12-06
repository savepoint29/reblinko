use async_trait::async_trait;
use blinko_core::{AppError, AppResult, domain::tag::Tag, ports::tags::TagRepository};
use regex::Regex;
use sqlx::{FromRow, PgPool};

#[derive(Clone, Debug)]
pub struct PostgresTagRepository {
    pool: PgPool,
}

impl PostgresTagRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, FromRow)]
struct TagRow {
    id: i32,
    name: String,
    icon: String,
    parent: i32,
    sort_order: i32,
    account_id: Option<i32>,
    created_at_millis: i64,
    updated_at_millis: i64,
}

impl From<TagRow> for Tag {
    fn from(row: TagRow) -> Self {
        Self {
            id: i64::from(row.id),
            name: row.name,
            icon: row.icon,
            parent: i64::from(row.parent),
            sort_order: row.sort_order,
            account_id: row.account_id.map(i64::from),
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
        }
    }
}

#[async_trait]
impl TagRepository for PostgresTagRepository {
    async fn list(&self, account_id: i64) -> AppResult<Vec<Tag>> {
        let account_id = to_pg_id(account_id)?;
        sqlx::query_as::<_, TagRow>(
            r#"
            SELECT
                "id",
                "name",
                "icon",
                "parent",
                "sortOrder" AS sort_order,
                "accountId" AS account_id,
                (EXTRACT(EPOCH FROM "createdAt") * 1000)::bigint AS created_at_millis,
                (EXTRACT(EPOCH FROM "updatedAt") * 1000)::bigint AS updated_at_millis
            FROM "tag"
            WHERE "accountId" = $1
            ORDER BY "sortOrder" ASC
            "#,
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map(|rows| rows.into_iter().map(Into::into).collect())
        .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))
    }

    async fn find_by_id(&self, id: i64) -> AppResult<Option<Tag>> {
        let id = to_pg_id(id)?;
        sqlx::query_as::<_, TagRow>(
            r#"
            SELECT
                "id",
                "name",
                "icon",
                "parent",
                "sortOrder" AS sort_order,
                "accountId" AS account_id,
                (EXTRACT(EPOCH FROM "createdAt") * 1000)::bigint AS created_at_millis,
                (EXTRACT(EPOCH FROM "updatedAt") * 1000)::bigint AS updated_at_millis
            FROM "tag"
            WHERE "id" = $1
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map(|row| row.map(Into::into))
        .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))
    }

    async fn note_ids_for_tag(&self, account_id: i64, tag_id: i64) -> AppResult<Vec<i64>> {
        let account_id = to_pg_id(account_id)?;
        let tag_id = to_pg_id(tag_id)?;

        sqlx::query_scalar::<_, i32>(
            r#"
            SELECT rtn."noteId"
            FROM "tagsToNote" rtn
            JOIN "tag" t ON t."id" = rtn."tagId"
            JOIN "notes" n ON n."id" = rtn."noteId"
            WHERE rtn."tagId" = $1
              AND t."accountId" = $2
              AND n."accountId" = $2
            ORDER BY rtn."noteId"
            "#,
        )
        .bind(tag_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map(|ids| ids.into_iter().map(i64::from).collect())
        .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))
    }

    async fn delete_only_tag(&self, account_id: i64, tag_id: i64) -> AppResult<()> {
        let account_id = to_pg_id(account_id)?;
        let tag_id = to_pg_id(tag_id)?;

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;
        sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::unavailable("postgres tags", e.to_string()))?;
        super::serialize_save(&mut tx, account_id).await?;

        let tag_name: Option<String> = sqlx::query_scalar(
            r#"
            SELECT "name"
            FROM "tag"
            WHERE "id" = $1 AND "accountId" = $2
            "#,
        )
        .bind(tag_id)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;

        let Some(tag_name) = tag_name else {
            tx.commit()
                .await
                .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;
            return Ok(());
        };

        let note_ids: Vec<i32> = sqlx::query_scalar(
            r#"
            SELECT rtn."noteId"
            FROM "tagsToNote" rtn
            JOIN "notes" n ON n."id" = rtn."noteId"
            WHERE rtn."tagId" = $1
              AND n."accountId" = $2
            ORDER BY rtn."noteId"
            "#,
        )
        .bind(tag_id)
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;

        let chain_ids: Vec<i32> = sqlx::query_scalar(
            r#"
            WITH RECURSIVE
            ancestors AS (
                SELECT "id", "parent"
                FROM "tag"
                WHERE "id" = $1 AND "accountId" = $2
                UNION
                SELECT t."id", t."parent"
                FROM "tag" t
                JOIN ancestors a ON t."id" = a."parent"
                WHERE t."accountId" = $2
            ),
            descendants AS (
                SELECT "id", "parent"
                FROM "tag"
                WHERE "id" = $1 AND "accountId" = $2
                UNION
                SELECT t."id", t."parent"
                FROM "tag" t
                JOIN descendants d ON t."parent" = d."id"
                WHERE t."accountId" = $2
            )
            SELECT DISTINCT "id"
            FROM (
                SELECT "id" FROM ancestors
                UNION
                SELECT "id" FROM descendants
            ) chain
            ORDER BY "id"
            "#,
        )
        .bind(tag_id)
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;

        let marker = Regex::new(&format!(r"#\S*{}\S*", regex::escape(&tag_name)))
            .map_err(|error| AppError::Internal(format!("invalid tag removal regex: {error}")))?;

        for note_id in note_ids {
            let content: Option<String> = sqlx::query_scalar(
                r#"
                SELECT "content"
                FROM "notes"
                WHERE "id" = $1 AND "accountId" = $2
                FOR UPDATE
                "#,
            )
            .bind(note_id)
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;

            let Some(content) = content else {
                continue;
            };
            let updated = marker.replace_all(&content, "").trim().to_owned();

            crate::notes::update_in_transaction(
                &mut tx,
                account_id,
                note_id,
                &blinko_core::domain::note::NotePatch {
                    content: Some(updated),
                    ..Default::default()
                },
                &blinko_core::domain::note::NoteRelations::default(),
            )
            .await?;

            if !chain_ids.is_empty() {
                sqlx::query(
                    r#"
                    DELETE FROM "tagsToNote"
                    WHERE "noteId" = $1 AND "tagId" = ANY($2)
                    "#,
                )
                .bind(note_id)
                .bind(&chain_ids)
                .execute(&mut *tx)
                .await
                .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;
            }
        }

        if !chain_ids.is_empty() {
            sqlx::query(
                r#"
                DELETE FROM "tag" t
                WHERE t."id" = ANY($1)
                  AND t."accountId" = $2
                  AND NOT EXISTS (
                      SELECT 1
                      FROM "tagsToNote" rtn
                      WHERE rtn."tagId" = t."id"
                  )
                "#,
            )
            .bind(&chain_ids)
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;
        }

        tx.commit()
            .await
            .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;

        Ok(())
    }

    async fn update_icon(&self, account_id: i64, id: i64, icon: &str) -> AppResult<Tag> {
        update_owned_tag(&self.pool, account_id, id, Some(icon), None).await
    }

    async fn update_order(&self, account_id: i64, id: i64, sort_order: i32) -> AppResult<Tag> {
        update_owned_tag(&self.pool, account_id, id, None, Some(sort_order)).await
    }
}

async fn update_owned_tag(
    pool: &PgPool,
    account_id: i64,
    id: i64,
    icon: Option<&str>,
    sort_order: Option<i32>,
) -> AppResult<Tag> {
    let account_id = to_pg_id(account_id)?;
    let id = to_pg_id(id)?;

    let row = sqlx::query_as::<_, TagRow>(
        r#"
        UPDATE "tag"
        SET
            "icon" = COALESCE($3, "icon"),
            "sortOrder" = COALESCE($4, "sortOrder"),
            "updatedAt" = now()
        WHERE "id" = $1 AND "accountId" = $2
        RETURNING
            "id",
            "name",
            "icon",
            "parent",
            "sortOrder" AS sort_order,
            "accountId" AS account_id,
            (EXTRACT(EPOCH FROM "createdAt") * 1000)::bigint AS created_at_millis,
            (EXTRACT(EPOCH FROM "updatedAt") * 1000)::bigint AS updated_at_millis
        "#,
    )
    .bind(id)
    .bind(account_id)
    .bind(icon)
    .bind(sort_order)
    .fetch_optional(pool)
    .await
    .map_err(|error| AppError::unavailable("postgres tags", error.to_string()))?;

    row.map(Into::into)
        .ok_or_else(|| AppError::NotFound("tag not found".to_owned()))
}

fn to_pg_id(id: i64) -> AppResult<i32> {
    i32::try_from(id)
        .map_err(|_| AppError::Internal("tag id is outside PostgreSQL INTEGER range".to_owned()))
}
