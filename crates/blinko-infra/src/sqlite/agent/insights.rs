//! Owner scoped calendar evidence, using the IANA database for civil date membership.
use super::note_tools::SqliteAgentNoteTools;
use crate::sqlite::conversations::{repository::db, runs::begin_bounded};
use blinko_core::{
    AppError, AppResult,
    domain::{
        agent_execution::{AgentToolOutcome, OutcomeCertainty},
        insights::*,
    },
};
use chrono::{DateTime, Datelike, Utc};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet};
fn invalid(s: &str) -> AppError {
    AppError::InvalidInput(s.into())
}
fn result(value: Value, sources: Vec<i64>, is_error: bool) -> AgentToolOutcome {
    AgentToolOutcome {
        content: value.to_string(),
        source_note_ids: sources,
        is_error,
        certainty: OutcomeCertainty::Known,
    }
}
fn too_large(f: &NoteRangeFilter, count: i64, bytes: i64, reason: &str) -> AgentToolOutcome {
    result(
        json!({"code":"range_too_large","complete":false,"matched_count":count,"included_count":0,"body_bytes":bytes,"filter":f,"reason":reason,"suggestion":"Choose a shorter date range or a specific tag and send a new message."}),
        vec![],
        true,
    )
}
impl SqliteAgentNoteTools {
    pub async fn summarize_range(
        &self,
        owner: i64,
        filter: &NoteRangeFilter,
    ) -> AppResult<AgentToolOutcome> {
        self.range(owner, filter, false).await
    }
    pub async fn stats(&self, owner: i64, filter: &NoteRangeFilter) -> AppResult<AgentToolOutcome> {
        self.range(owner, filter, true).await
    }
    async fn range(
        &self,
        owner: i64,
        f: &NoteRangeFilter,
        stats: bool,
    ) -> AppResult<AgentToolOutcome> {
        f.validate()?;
        if owner <= 0 {
            return Err(invalid("Invalid account"));
        }
        let zone = f
            .timezone
            .parse::<chrono_tz::Tz>()
            .map_err(|_| invalid("Unknown IANA timezone"))?;
        if stats && f.month_count()? > STATS_MAX_MONTHS {
            return Err(invalid("Statistics range exceeds 120 calendar months"));
        }
        let mut tx = begin_bounded(&self.pool).await?;
        let owned:i64=sqlx::query_scalar("SELECT count(*) FROM tag WHERE \"accountId\"=?1 AND id IN (SELECT value FROM json_each(?2))").bind(owner).bind(json!(f.tag_ids).to_string()).fetch_one(&mut *tx).await.map_err(db)?;
        if owned != f.tag_ids.len() as i64 {
            return Err(invalid("Unknown or unavailable range tag"));
        }
        let mut count = 0i64;
        let mut bytes = 0i64;
        let mut notes = Vec::new();
        let mut sources = Vec::new();
        let mut days = BTreeSet::new();
        let mut months: BTreeMap<String, i64> = BTreeMap::new();
        let mut types: BTreeMap<i64, i64> = BTreeMap::new();
        let mut tags: BTreeMap<i64, (String, i64)> = BTreeMap::new();
        let mut files = 0i64;
        let mut images = 0i64;
        let (sy, sm, _) = calendar_date(&f.date_from)?;
        let (ey, em, _) = calendar_date(&f.date_to)?;
        if stats {
            for m in (sy * 12 + sm - 1)..=(ey * 12 + em - 1) {
                months.insert(format!("{:04}-{:02}", m / 12, m % 12 + 1), 0);
            }
        }
        // Coarse UTC bounds avoid scanning unrelated history; exact membership is resolved below.
        let lower = chrono::NaiveDate::parse_from_str(&f.date_from, "%Y-%m-%d")
            .map_err(|_| invalid("Invalid date"))?
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis()
            - 172800000;
        let upper = chrono::NaiveDate::parse_from_str(&f.date_to, "%Y-%m-%d")
            .map_err(|_| invalid("Invalid date"))?
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis()
            + 259200000;
        {
            let mut rows=sqlx::query(r#"SELECT n.id,n.revision,n."createdAt",n.type,CASE WHEN ?7 OR length(CAST(n.content AS BLOB))>49152 THEN '' ELSE n.content END AS content,length(CAST(n.content AS BLOB)) AS bytes,
    (SELECT coalesce(json_group_array(json_object('id',t.id,'name',t.name)),'[]') FROM "tagsToNote" r JOIN tag t ON t.id=r."tagId" AND t."accountId"=?1 WHERE r."noteId"=n.id) AS tags,
    (SELECT count(*) FROM attachments a WHERE a."accountId"=?1 AND a."storageState"='ready' AND a."deletedAt" IS NULL AND (a."noteId"=n.id OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id))) AS files,
    (SELECT count(*) FROM attachments a WHERE a."accountId"=?1 AND a."storageState"='ready' AND a."deletedAt" IS NULL AND (a.type LIKE 'image/%' OR a.type='image') AND (a."noteId"=n.id OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id))) AS images
    FROM notes n WHERE n."accountId"=?1 AND NOT n."isRecycle" AND (?2 OR NOT n."isArchived") AND (json_array_length(?3)=0 OR n.type IN (SELECT value FROM json_each(?3))) AND (json_array_length(?4)=0 OR EXISTS(SELECT 1 FROM "tagsToNote" r WHERE r."noteId"=n.id AND r."tagId" IN (SELECT value FROM json_each(?4)))) AND n."createdAt">=?5 AND n."createdAt"<=?6 ORDER BY n."createdAt",n.id"#)
    .bind(owner).bind(f.include_archived).bind(json!(f.types).to_string()).bind(json!(f.tag_ids).to_string()).bind(lower).bind(upper).bind(stats).fetch(&mut *tx);
            while let Some(r) = rows.try_next().await.map_err(db)? {
                let created: i64 = r.try_get("createdAt").map_err(db)?;
                let utc = DateTime::<Utc>::from_timestamp_millis(created)
                    .ok_or_else(|| invalid("Invalid note timestamp"))?;
                let local = utc.with_timezone(&zone);
                let date = local.format("%Y-%m-%d").to_string();
                if date < f.date_from || date > f.date_to {
                    continue;
                }
                count += 1;
                bytes += r.try_get::<i64, _>("bytes").map_err(db)?;
                let kind: i64 = r.try_get("type").map_err(db)?;
                if stats {
                    days.insert(date);
                    *months
                        .entry(format!("{:04}-{:02}", local.year(), local.month()))
                        .or_default() += 1;
                    *types.entry(kind).or_default() += 1;
                    files += r.try_get::<i64, _>("files").map_err(db)?;
                    images += r.try_get::<i64, _>("images").map_err(db)?;
                    let value: Value =
                        serde_json::from_str(&r.try_get::<String, _>("tags").map_err(db)?)
                            .map_err(db)?;
                    for t in value.as_array().ok_or_else(|| invalid("Invalid tags"))? {
                        let id = t["id"].as_i64().ok_or_else(|| invalid("Invalid tag"))?;
                        let entry = tags
                            .entry(id)
                            .or_insert((t["name"].as_str().unwrap_or_default().into(), 0));
                        entry.1 += 1;
                    }
                } else if count <= SUMMARY_MAX_NOTES as i64
                    && bytes <= SUMMARY_MAX_BODY_BYTES as i64
                {
                    let id: i64 = r.try_get("id").map_err(db)?;
                    sources.push(id);
                    notes.push(json!({"note_id":id,"revision":r.try_get::<i64,_>("revision").map_err(db)?,"created_at":utc.to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"type":kind,"content":r.try_get::<String,_>("content").map_err(db)?}));
                }
            }
        }
        tx.commit().await.map_err(db)?;
        let as_of = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if !stats {
            if count > SUMMARY_MAX_NOTES as i64 || bytes > SUMMARY_MAX_BODY_BYTES as i64 {
                return Ok(too_large(f, count, bytes, "material_limit"));
            }
            let o = result(
                json!({"kind":"range_summary_material","as_of":as_of,"notes":notes,"filter":f,"matched_count":count,"included_count":count,"body_bytes":bytes,"complete":true}),
                sources,
                false,
            );
            return Ok(if o.content.len() > TOOL_MAX_BYTES {
                too_large(f, count, bytes, "encoded_result_limit")
            } else {
                o
            });
        }
        let peak = months.values().copied().max().unwrap_or(0);
        let peaks: Vec<_> = months
            .iter()
            .filter(|(_, n)| **n == peak && peak > 0)
            .map(|(m, _)| m.clone())
            .collect();
        let months: Vec<_> = months
            .into_iter()
            .map(|(month, count)| json!({"month":month,"count":count}))
            .collect();
        let types: Vec<_> = types
            .into_iter()
            .map(|(t, count)| json!({"type":t,"count":count}))
            .collect();
        let mut tags: Vec<_> = tags.into_iter().collect();
        tags.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(a.0.cmp(&b.0)));
        let tags: Vec<_> = tags
            .into_iter()
            .take(10)
            .map(|(id, (name, count))| json!({"id":id,"name":name,"count":count}))
            .collect();
        let o = result(
            json!({"kind":"range_statistics","as_of":as_of,"filter":f,"total_notes":count,"active_days":days.len(),"months":months,"peak_months":peaks,"types":types,"top_tags":tags,"attachment_references":files,"image_references":images,"attachment_counting":"ready owned note-file references, not unique resource bytes"}),
            vec![],
            false,
        );
        if o.content.len() > TOOL_MAX_BYTES {
            return Err(invalid("Statistics result exceeds limit"));
        }
        Ok(o)
    }
}
