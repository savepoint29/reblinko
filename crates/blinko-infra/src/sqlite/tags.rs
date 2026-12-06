use async_trait::async_trait;
use blinko_core::{AppError, AppResult, domain::tag::Tag, ports::tags::TagRepository};
use regex::Regex;
use sqlx::{FromRow, SqlitePool};

#[derive(Clone, Debug)]
pub struct SqliteTagRepository {
    pool: SqlitePool,
}

impl SqliteTagRepository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, FromRow)]
struct TagRow {
    id: i64,
    name: String,
    icon: String,
    parent: i64,
    sort_order: i32,
    account_id: Option<i64>,
    created_at_millis: i64,
    updated_at_millis: i64,
}

impl From<TagRow> for Tag {
    fn from(row: TagRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            icon: row.icon,
            parent: row.parent,
            sort_order: row.sort_order,
            account_id: row.account_id,
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
        }
    }
}

#[async_trait]
impl TagRepository for SqliteTagRepository {
    async fn list(&self, account_id: i64) -> AppResult<Vec<Tag>> {
        sqlx::query_as::<_, TagRow>(
            r#"
            SELECT
                "id",
                "name",
                "icon",
                "parent",
                "sortOrder" AS sort_order,
                "accountId" AS account_id,
                "createdAt" AS created_at_millis,
                "updatedAt" AS updated_at_millis
            FROM "tag"
            WHERE "accountId" = ?1
            ORDER BY "sortOrder" ASC
            "#,
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map(|rows| rows.into_iter().map(Into::into).collect())
        .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))
    }

    async fn find_by_id(&self, id: i64) -> AppResult<Option<Tag>> {
        sqlx::query_as::<_, TagRow>(
            r#"
            SELECT
                "id",
                "name",
                "icon",
                "parent",
                "sortOrder" AS sort_order,
                "accountId" AS account_id,
                "createdAt" AS created_at_millis,
                "updatedAt" AS updated_at_millis
            FROM "tag"
            WHERE "id" = ?1
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map(|row| row.map(Into::into))
        .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))
    }

    async fn note_ids_for_tag(&self, account_id: i64, tag_id: i64) -> AppResult<Vec<i64>> {
        sqlx::query_scalar::<_, i64>(
            r#"
            SELECT rtn."noteId"
            FROM "tagsToNote" rtn
            JOIN "tag" t ON t."id" = rtn."tagId"
            JOIN "notes" n ON n."id" = rtn."noteId"
            WHERE rtn."tagId" = ?1
              AND t."accountId" = ?2
              AND n."accountId" = ?2
            ORDER BY rtn."noteId"
            "#,
        )
        .bind(tag_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map(|ids| ids.into_iter().collect())
        .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))
    }

    async fn delete_only_tag(&self, account_id: i64, tag_id: i64) -> AppResult<()> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;
        let tag_name: Option<String> = sqlx::query_scalar(
            r#"
            SELECT "name"
            FROM "tag"
            WHERE "id" = ?1 AND "accountId" = ?2
            "#,
        )
        .bind(tag_id)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;

        let Some(tag_name) = tag_name else {
            tx.commit()
                .await
                .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;
            return Ok(());
        };

        let note_ids: Vec<i64> = sqlx::query_scalar(
            r#"
            SELECT rtn."noteId"
            FROM "tagsToNote" rtn
            JOIN "notes" n ON n."id" = rtn."noteId"
            WHERE rtn."tagId" = ?1
              AND n."accountId" = ?2
            ORDER BY rtn."noteId"
            "#,
        )
        .bind(tag_id)
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;

        let chain_ids: Vec<i64> = sqlx::query_scalar(
            r#"
            WITH RECURSIVE
            ancestors AS (
                SELECT "id", "parent"
                FROM "tag"
                WHERE "id" = ?1 AND "accountId" = ?2
                UNION
                SELECT t."id", t."parent"
                FROM "tag" t
                JOIN ancestors a ON t."id" = a."parent"
                WHERE t."accountId" = ?2
            ),
            descendants AS (
                SELECT "id", "parent"
                FROM "tag"
                WHERE "id" = ?1 AND "accountId" = ?2
                UNION
                SELECT t."id", t."parent"
                FROM "tag" t
                JOIN descendants d ON t."parent" = d."id"
                WHERE t."accountId" = ?2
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
        .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;

        let marker = Regex::new(&format!(r"#\S*{}\S*", regex::escape(&tag_name)))
            .map_err(|error| AppError::Internal(format!("invalid tag removal regex: {error}")))?;

        for note_id in note_ids {
            let content: Option<String> = sqlx::query_scalar(
                r#"
                SELECT "content"
                FROM "notes"
                WHERE "id" = ?1 AND "accountId" = ?2

                "#,
            )
            .bind(note_id)
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;

            let Some(content) = content else {
                continue;
            };
            let updated = marker.replace_all(&content, "").trim().to_owned();

            super::notes::update_in_transaction(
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

            for chain_id in &chain_ids {
                sqlx::query(
                    r#"
                    DELETE FROM "tagsToNote"
                    WHERE "noteId" = ?1 AND "tagId" = ?2
                    "#,
                )
                .bind(note_id)
                .bind(chain_id)
                .execute(&mut *tx)
                .await
                .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;
            }
        }

        for chain_id in &chain_ids {
            sqlx::query(
                r#"
                DELETE FROM "tag" AS t
                WHERE t."id" = ?1
                  AND t."accountId" = ?2
                  AND NOT EXISTS (
                      SELECT 1
                      FROM "tagsToNote" rtn
                      WHERE rtn."tagId" = t."id"
                  )
                "#,
            )
            .bind(chain_id)
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;
        }

        sqlx::query("UPDATE ai_organization SET state='stale',version=version+1,error='Tag vocabulary changed.' WHERE owner_id=? AND state IN ('queued','generating','ready')").bind(account_id).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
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
    pool: &SqlitePool,
    account_id: i64,
    id: i64,
    icon: Option<&str>,
    sort_order: Option<i32>,
) -> AppResult<Tag> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
    let row = sqlx::query_as::<_, TagRow>(
        r#"
        UPDATE "tag"
        SET
            "icon" = COALESCE(?3, "icon"),
            "sortOrder" = COALESCE(?4, "sortOrder"),
            "updatedAt" = ?5
        WHERE "id" = ?1 AND "accountId" = ?2
        RETURNING
            "id",
            "name",
            "icon",
            "parent",
            "sortOrder" AS sort_order,
            "accountId" AS account_id,
            "createdAt" AS created_at_millis,
            "updatedAt" AS updated_at_millis
        "#,
    )
    .bind(id)
    .bind(account_id)
    .bind(icon)
    .bind(sort_order)
    .bind(chrono::Utc::now().timestamp_millis())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| AppError::unavailable("sqlite tags", error.to_string()))?;

    tx.commit().await.map_err(db)?;
    row.map(Into::into)
        .ok_or_else(|| AppError::NotFound("tag not found".to_owned()))
}

fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite tags", e.to_string())
}
