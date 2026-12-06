use async_trait::async_trait;
use blinko_core::{AppError, AppResult, application::product_reports::*};
use sqlx::{PgPool, Row};
#[derive(Clone)]
pub struct PostgresProductReports {
    pool: PgPool,
}
impl PostgresProductReports {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}
fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("product reports", e.to_string())
}
#[async_trait]
impl ProductReportsRepository for PostgresProductReports {
    async fn daily(&self, owner: i64) -> AppResult<Vec<DailyCount>> {
        let rows=sqlx::query(r#"SELECT to_char(("createdAt" AT TIME ZONE 'UTC')::date,'YYYY-MM-DD') AS date,count(*) AS count FROM notes WHERE "accountId"::bigint=$1 AND "createdAt">=now()-interval '1 year' GROUP BY ("createdAt" AT TIME ZONE 'UTC')::date ORDER BY ("createdAt" AT TIME ZONE 'UTC')::date"#).bind(owner).fetch_all(&self.pool).await.map_err(db)?;
        Ok(rows
            .iter()
            .map(|r| DailyCount {
                date: r.get("date"),
                count: r.get("count"),
            })
            .collect())
    }
    async fn monthly(&self, owner: i64, month: &str) -> AppResult<MonthlyStats> {
        // Half-open UTC boundaries include every submillisecond instant of the month.
        let r=sqlx::query(r#"WITH daily AS (SELECT ("createdAt" AT TIME ZONE 'UTC')::date AS day,count(*) AS notes,sum(length(content))::bigint AS words FROM notes WHERE "accountId"::bigint=$1 AND "createdAt">=(($2||'-01')::timestamp AT TIME ZONE 'UTC') AND "createdAt"<((($2||'-01')::timestamp+interval '1 month') AT TIME ZONE 'UTC') GROUP BY ("createdAt" AT TIME ZONE 'UTC')::date) SELECT coalesce(sum(notes),0)::bigint AS notes,coalesce(sum(words),0)::bigint AS words,coalesce(max(words),0)::bigint AS max_words,count(*) AS days FROM daily"#).bind(owner).bind(month).fetch_one(&self.pool).await.map_err(db)?;
        // Frozen tag chart is all-time, not month filtered. Restrict both sides to owner.
        let tags=sqlx::query(r#"SELECT t.name,count(*) AS count FROM tag t JOIN "tagsToNote" r ON r."tagId"=t.id JOIN notes n ON n.id=r."noteId" WHERE t."accountId"::bigint=$1 AND n."accountId"::bigint=$1 GROUP BY t.id,t.name ORDER BY count(*) DESC,t.id ASC"#).bind(owner).fetch_all(&self.pool).await.map_err(db)?;
        let mut tag_stats: Vec<TagCount> = tags
            .iter()
            .take(10)
            .map(|r| TagCount {
                tag_name: r.get("name"),
                count: r.get("count"),
            })
            .collect();
        let others: i64 = tags.iter().skip(10).map(|r| r.get::<i64, _>("count")).sum();
        if others > 0 {
            tag_stats.push(TagCount {
                tag_name: "Others".into(),
                count: others,
            });
        }
        Ok(MonthlyStats {
            note_count: r.get("notes"),
            total_words: r.get("words"),
            max_daily_words: r.get("max_words"),
            active_days: r.get("days"),
            tag_stats,
        })
    }
    async fn fonts(&self, category: Option<&str>) -> AppResult<Vec<FontMetadata>> {
        let rows=sqlx::query(r#"SELECT id,name,"displayName",url,"isLocal","isSystem",weights,category,"sortOrder",(extract(epoch FROM "createdAt")*1000)::bigint AS created_ms,(extract(epoch FROM "updatedAt")*1000)::bigint AS updated_ms FROM fonts WHERE ($1::text IS NULL OR category=$1) ORDER BY "sortOrder",name"#).bind(category).fetch_all(&self.pool).await.map_err(db)?;
        rows.iter()
            .map(|r| {
                let weights: serde_json::Value = r.get("weights");
                let weights = serde_json::from_value(weights).map_err(|_| {
                    AppError::InvalidInput("stored font weights are invalid".into())
                })?;
                Ok(FontMetadata {
                    id: i64::from(r.get::<i32, _>("id")),
                    name: r.get("name"),
                    display_name: r.get("displayName"),
                    url: r.get("url"),
                    is_local: r.get("isLocal"),
                    is_system: r.get("isSystem"),
                    weights,
                    category: r.get("category"),
                    sort_order: r.get("sortOrder"),
                    created_at_millis: r.get("created_ms"),
                    updated_at_millis: r.get("updated_ms"),
                })
            })
            .collect()
    }
    async fn font_data(&self, name: &str) -> AppResult<Option<Vec<u8>>> {
        let row=sqlx::query(r#"SELECT octet_length("fileData") AS size,CASE WHEN octet_length("fileData")<=10485760 THEN "fileData" ELSE NULL END AS data FROM fonts WHERE name=$1"#).bind(name).fetch_optional(&self.pool).await.map_err(db)?;
        match row {
            None => Ok(None),
            Some(r) => {
                let size: Option<i32> = r.get("size");
                if size.is_some_and(|s| s > 10485760) {
                    return Err(AppError::InvalidInput("font exceeds 10 MiB".into()));
                }
                Ok(r.get("data"))
            }
        }
    }
}
