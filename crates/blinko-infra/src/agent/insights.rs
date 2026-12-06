//! Complete owner-scoped range evidence and exact SQL aggregates.
use super::note_tools::PostgresAgentNoteTools;
use crate::conversations::{repository::db, runs::begin_bounded};
use blinko_core::{
    AppError, AppResult,
    domain::{
        agent_execution::{AgentToolOutcome, OutcomeCertainty},
        insights::*,
    },
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

// Local-date membership also covers repeated midnight and skipped civil dates.
const FILTER: &str = r#"WITH filtered AS MATERIALIZED (
 SELECT n.* FROM notes n
 WHERE n."accountId"=$1 AND NOT n."isRecycle" AND ($5 OR NOT n."isArchived")
 AND (n."createdAt" AT TIME ZONE $4)::date >= $2::text::date
 AND (n."createdAt" AT TIME ZONE $4)::date <= $3::text::date
 AND (cardinality($6::int[])=0 OR n.type=ANY($6))
 AND (cardinality($7::int[])=0 OR EXISTS(SELECT 1 FROM "tagsToNote" r WHERE r."noteId"=n.id AND r."tagId"=ANY($7)))
) "#;
fn invalid(message: &str) -> AppError {
    AppError::InvalidInput(message.into())
}
fn ids(filter: &NoteRangeFilter) -> AppResult<Vec<i32>> {
    filter
        .tag_ids
        .iter()
        .map(|n| i32::try_from(*n).map_err(|_| invalid("Invalid range tag")))
        .collect()
}
fn owner_id(owner: i64) -> AppResult<i32> {
    i32::try_from(owner)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("Invalid account"))
}
fn result(value: Value, sources: Vec<i64>, is_error: bool) -> AgentToolOutcome {
    AgentToolOutcome {
        content: value.to_string(),
        source_note_ids: sources,
        is_error,
        certainty: OutcomeCertainty::Known,
    }
}
pub fn range_too_large(
    filter: &NoteRangeFilter,
    count: i64,
    bytes: i64,
    reason: &str,
) -> AgentToolOutcome {
    result(
        json!({"code":"range_too_large","complete":false,"matched_count":count,"included_count":0,"body_bytes":bytes,"filter":filter,"reason":reason,"suggestion":"Choose a shorter date range or a specific tag and send a new message."}),
        vec![],
        true,
    )
}
impl PostgresAgentNoteTools {
    async fn range_transaction(
        &self,
        owner: i64,
        filter: &NoteRangeFilter,
    ) -> AppResult<Transaction<'_, Postgres>> {
        filter.validate()?;
        let mut tx = begin_bounded(&self.pool).await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let zone: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_timezone_names WHERE name=$1)")
                .bind(&filter.timezone)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if !zone {
            return Err(invalid("Unknown IANA timezone"));
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tag WHERE \"accountId\"=$1 AND id=ANY($2)")
                .bind(owner_id(owner)?)
                .bind(ids(filter)?)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if count != filter.tag_ids.len() as i64 {
            return Err(invalid("Unknown or unavailable range tag"));
        }
        Ok(tx)
    }
    pub async fn summarize_range(
        &self,
        owner: i64,
        filter: &NoteRangeFilter,
    ) -> AppResult<AgentToolOutcome> {
        let mut tx = self.range_transaction(owner, filter).await?;
        let query = format!(
            "{FILTER} SELECT count(*)::bigint,coalesce(sum(octet_length(content)),0)::bigint FROM filtered"
        );
        let (count, bytes): (i64, i64) = sqlx::query_as(&query)
            .bind(owner_id(owner)?)
            .bind(&filter.date_from)
            .bind(&filter.date_to)
            .bind(&filter.timezone)
            .bind(filter.include_archived)
            .bind(&filter.types)
            .bind(ids(filter)?)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        if count > SUMMARY_MAX_NOTES as i64 || bytes > SUMMARY_MAX_BODY_BYTES as i64 {
            tx.commit().await.map_err(db)?;
            return Ok(range_too_large(filter, count, bytes, "material_limit"));
        }
        let query = format!(
            r#"{FILTER} SELECT jsonb_build_object('as_of',transaction_timestamp(),'notes',coalesce(jsonb_agg(jsonb_build_object('note_id',id,'revision',revision,'created_at',"createdAt",'type',type,'content',content) ORDER BY "createdAt",id),'[]'::jsonb)) FROM filtered"#
        );
        let mut value: Value = sqlx::query_scalar(&query)
            .bind(owner_id(owner)?)
            .bind(&filter.date_from)
            .bind(&filter.date_to)
            .bind(&filter.timezone)
            .bind(filter.include_archived)
            .bind(&filter.types)
            .bind(ids(filter)?)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        value["kind"] = json!("range_summary_material");
        value["filter"] = json!(filter);
        value["matched_count"] = json!(count);
        value["included_count"] = json!(count);
        value["body_bytes"] = json!(bytes);
        value["complete"] = json!(true);
        let sources = value["notes"]
            .as_array()
            .ok_or_else(|| invalid("Invalid range material"))?
            .iter()
            .map(|n| {
                n["note_id"]
                    .as_i64()
                    .ok_or_else(|| invalid("Invalid range source"))
            })
            .collect::<AppResult<Vec<_>>>()?;
        let outcome = result(value, sources, false);
        if outcome.content.len() > TOOL_MAX_BYTES {
            return Ok(range_too_large(
                filter,
                count,
                bytes,
                "encoded_result_limit",
            ));
        }
        Ok(outcome)
    }
    pub async fn stats(&self, owner: i64, filter: &NoteRangeFilter) -> AppResult<AgentToolOutcome> {
        if filter.month_count()? > STATS_MAX_MONTHS {
            return Err(invalid("Statistics range exceeds 120 calendar months"));
        }
        let mut tx = self.range_transaction(owner, filter).await?;
        let query = format!(
            r#"{FILTER},
 counts AS (SELECT count(*)::bigint AS total,count(DISTINCT ("createdAt" AT TIME ZONE $4)::date)::bigint AS days FROM filtered),
 month_counts AS (SELECT to_char("createdAt" AT TIME ZONE $4,'YYYY-MM') AS month,count(*)::bigint AS count FROM filtered GROUP BY 1),
 months AS (SELECT to_char(m,'YYYY-MM') AS month,coalesce(c.count,0)::bigint AS count FROM generate_series(date_trunc('month',$2::text::date::timestamp),date_trunc('month',$3::text::date::timestamp),interval '1 month') m LEFT JOIN month_counts c ON c.month=to_char(m,'YYYY-MM')),
 type_counts AS (SELECT type,count(*)::bigint AS count FROM filtered GROUP BY type),
 tag_counts AS (SELECT t.id,t.name,count(DISTINCT n.id)::bigint AS count FROM filtered n JOIN "tagsToNote" r ON r."noteId"=n.id JOIN tag t ON t.id=r."tagId" AND t."accountId"=$1 GROUP BY t.id,t.name ORDER BY count DESC,t.id LIMIT 10),
 files AS (SELECT count(*)::bigint AS total,count(*) FILTER (WHERE a.type LIKE 'image/%' OR a.type='image')::bigint AS images FROM filtered n JOIN attachments a ON (a."noteId"=n.id OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND a."accountId"=$1 AND a."storageState"='ready' AND a."deletedAt" IS NULL)
 SELECT jsonb_build_object('kind','range_statistics','as_of',transaction_timestamp(),
 'total_notes',counts.total,'active_days',counts.days,
 'months',coalesce((SELECT jsonb_agg(to_jsonb(months) ORDER BY month) FROM months),'[]'::jsonb),
 'peak_months',coalesce((SELECT jsonb_agg(month ORDER BY month) FROM months WHERE count>0 AND count=(SELECT max(count) FROM months)),'[]'::jsonb),
 'types',coalesce((SELECT jsonb_agg(to_jsonb(type_counts) ORDER BY type) FROM type_counts),'[]'::jsonb),
 'top_tags',coalesce((SELECT jsonb_agg(to_jsonb(tag_counts) ORDER BY count DESC,id) FROM tag_counts),'[]'::jsonb),
 'attachment_references',files.total,'image_references',files.images,'attachment_counting','ready owned note-file references, not unique resource bytes') FROM counts,files"#
        );
        let mut value: Value = sqlx::query_scalar(&query)
            .bind(owner_id(owner)?)
            .bind(&filter.date_from)
            .bind(&filter.date_to)
            .bind(&filter.timezone)
            .bind(filter.include_archived)
            .bind(&filter.types)
            .bind(ids(filter)?)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        value["filter"] = json!(filter);
        let outcome = result(value, vec![], false);
        if outcome.content.len() > TOOL_MAX_BYTES {
            return Err(invalid("Statistics result exceeds limit"));
        }
        Ok(outcome)
    }
}
