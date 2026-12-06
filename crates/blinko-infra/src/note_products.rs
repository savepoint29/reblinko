use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::note_products::{HistoryItem, HistoryPage, NoteProductRepository},
};
use sqlx::{PgPool, Row};
#[derive(Clone)]
pub struct PostgresNoteProducts {
    pool: PgPool,
}
impl PostgresNoteProducts {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("note products", e.to_string())
}
fn item(r: &sqlx::postgres::PgRow) -> HistoryItem {
    HistoryItem {
        id: i64::from(r.get::<i32, _>("id")),
        version: r.get("version"),
        content: r.get("content"),
        metadata: r.get("metadata"),
        created_at_millis: r.get("created_at_millis"),
    }
}
#[async_trait]
impl NoteProductRepository for PostgresNoteProducts {
    async fn tag_ids(&self, owner: i64, note: i64) -> AppResult<Vec<i64>> {
        sqlx::query_scalar(r#"SELECT t."id"::bigint FROM "tagsToNote" r JOIN "tag" t ON t."id"=r."tagId" JOIN "notes" n ON n."id"=r."noteId" WHERE n."id"::bigint=$1 AND n."accountId"::bigint=$2 AND t."accountId"=n."accountId" ORDER BY t."sortOrder",t."id""#).bind(note).bind(owner).fetch_all(&self.pool).await.map_err(db)
    }
    async fn history(&self, owner: i64, note: i64, page: u32, size: u32) -> AppResult<HistoryPage> {
        let total:i64=sqlx::query_scalar(r#"SELECT COUNT(*) FROM "noteHistory" h JOIN "notes" n ON n."id"=h."noteId" WHERE n."id"::bigint=$1 AND n."accountId"::bigint=$2"#).bind(note).bind(owner).fetch_one(&self.pool).await.map_err(db)?;
        let rows=sqlx::query(r#"SELECT h."id",h."version",h."content",h."metadata",(EXTRACT(EPOCH FROM h."createdAt")*1000)::bigint AS created_at_millis FROM "noteHistory" h JOIN "notes" n ON n."id"=h."noteId" WHERE n."id"::bigint=$1 AND n."accountId"::bigint=$2 ORDER BY h."version" DESC,h."id" DESC LIMIT $3 OFFSET $4"#).bind(note).bind(owner).bind(i64::from(size)).bind(i64::from(page-1)*i64::from(size)).fetch_all(&self.pool).await.map_err(db)?;
        Ok(HistoryPage {
            items: rows.iter().map(item).collect(),
            total,
        })
    }
    async fn version(&self, owner: i64, note: i64, version: i32) -> AppResult<Option<HistoryItem>> {
        let r=sqlx::query(r#"SELECT h."id",h."version",h."content",h."metadata",(EXTRACT(EPOCH FROM h."createdAt")*1000)::bigint AS created_at_millis FROM "noteHistory" h JOIN "notes" n ON n."id"=h."noteId" WHERE n."id"::bigint=$1 AND n."accountId"::bigint=$2 AND h."version"=$3 ORDER BY h."id" DESC LIMIT 1"#).bind(note).bind(owner).bind(version).fetch_optional(&self.pool).await.map_err(db)?;
        Ok(r.as_ref().map(item))
    }
    async fn review_ids(&self, owner: i64, random: bool, limit: u32) -> AppResult<Vec<i64>> {
        let query = if random {
            r#"SELECT "id"::bigint FROM "notes" WHERE "accountId"::bigint=$1 AND NOT "isArchived" AND NOT "isRecycle" ORDER BY random() LIMIT $2"#
        } else {
            r#"SELECT "id"::bigint FROM "notes" WHERE "accountId"::bigint=$1 AND NOT "isArchived" AND NOT "isRecycle" AND NOT "isReviewed" AND "createdAt">now()-interval '24 hours' ORDER BY "id" DESC LIMIT $2"#
        };
        sqlx::query_scalar(query)
            .bind(owner)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)
    }
    async fn access(&self, actor: i64, note: i64, write: bool) -> AppResult<i64> {
        sqlx::query_scalar(r#"SELECT n."accountId"::bigint FROM "notes" n WHERE n."id"::bigint=$1 AND (n."accountId"::bigint=$2 OR EXISTS(SELECT 1 FROM "noteInternalShare" s WHERE s."noteId"=n."id" AND s."accountId"::bigint=$2 AND (NOT $3 OR s."canEdit")))"#).bind(note).bind(actor).bind(write).fetch_optional(&self.pool).await.map_err(db)?.ok_or_else(||AppError::NotFound("note not found".into()))
    }
    async fn shares(&self, owner: i64, note: i64) -> AppResult<Vec<(i64, bool)>> {
        let owned:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "notes" WHERE "id"::bigint=$1 AND "accountId"::bigint=$2)"#).bind(note).bind(owner).fetch_one(&self.pool).await.map_err(db)?;
        if !owned {
            return Err(AppError::NotFound("note not found".into()));
        }
        sqlx::query_as(r#"SELECT "accountId"::bigint,"canEdit" FROM "noteInternalShare" WHERE "noteId"::bigint=$1 ORDER BY "accountId""#).bind(note).fetch_all(&self.pool).await.map_err(db)
    }
    async fn share(&self, owner: i64, note: i64, targets: &[(i64, bool)]) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        let found:Option<i32>=sqlx::query_scalar(r#"SELECT "id" FROM "notes" WHERE "id"::bigint=$1 AND "accountId"::bigint=$2 FOR UPDATE"#).bind(note).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        if found.is_none() {
            return Err(AppError::NotFound("note not found".into()));
        }
        let ids: Vec<i32> = targets
            .iter()
            .map(|(i, _)| {
                i32::try_from(*i).map_err(|_| AppError::InvalidInput("invalid account id".into()))
            })
            .collect::<Result<_, _>>()?;
        let existing: i64 =
            sqlx::query_scalar(r#"SELECT count(*) FROM "accounts" WHERE "id"=ANY($1)"#)
                .bind(&ids)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if usize::try_from(existing).ok() != Some(ids.len()) {
            return Err(AppError::InvalidInput(
                "sharing target account does not exist".into(),
            ));
        }
        sqlx::query(r#"DELETE FROM "noteInternalShare" WHERE "noteId"::bigint=$1"#)
            .bind(note)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        for (id, can_edit) in targets {
            sqlx::query(r#"INSERT INTO "noteInternalShare"("noteId","accountId","canEdit") VALUES($1::bigint::integer,$2::bigint::integer,$3)"#).bind(note).bind(id).bind(can_edit).execute(&mut *tx).await.map_err(db)?;
        }
        tx.commit().await.map_err(db)
    }
}
