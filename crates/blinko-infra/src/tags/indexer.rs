use async_trait::async_trait;
use blinko_core::{AppError, AppResult, ports::notes::NoteTagIndexer};
use regex::Regex;
use sqlx::PgPool;

#[derive(Clone, Debug)]
pub struct PostgresNoteTagIndexer {
    pool: PgPool,
}

impl PostgresNoteTagIndexer {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl NoteTagIndexer for PostgresNoteTagIndexer {
    async fn sync_note_tags(&self, account_id: i64, note_id: i64, content: &str) -> AppResult<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;

        sync_note_tags_in_transaction(&mut tx, account_id, note_id, content).await?;

        tx.commit()
            .await
            .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;

        Ok(())
    }
}

pub(crate) async fn sync_note_tags_in_transaction(
    connection: &mut sqlx::PgConnection,
    account_id: i64,
    note_id: i64,
    content: &str,
) -> AppResult<()> {
    let account_id = pg_id(account_id, "account")?;
    let note_id = pg_id(note_id, "note")?;
    serialize_save(connection, account_id).await?;
    let paths = extract_tag_paths(content);
    let mut desired_ids = Vec::<i32>::new();
    for path in paths {
        let mut parent = 0_i32;
        for name in path {
            let id:i32=sqlx::query_scalar(r#"INSERT INTO tag(name,parent,"accountId","updatedAt") VALUES($1,$2,$3,now()) ON CONFLICT ((COALESCE("accountId",0)),parent,name) DO UPDATE SET name=EXCLUDED.name RETURNING id"#)
                .bind(&name).bind(parent).bind(account_id).fetch_one(&mut *connection).await.map_err(|e|AppError::unavailable("postgres tag sync",e.to_string()))?;

            if !desired_ids.contains(&id) {
                desired_ids.push(id);
            }
            parent = id;
        }
    }

    let old_ids: Vec<i32> = sqlx::query_scalar(
        r#"
            SELECT "tagId"
            FROM "tagsToNote"
            WHERE "noteId" = $1
            "#,
    )
    .bind(note_id)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;

    for tag_id in &desired_ids {
        sqlx::query(
            r#"
                INSERT INTO "tagsToNote" ("noteId", "tagId")
                VALUES ($1, $2)
                ON CONFLICT ("noteId", "tagId") DO NOTHING
                "#,
        )
        .bind(note_id)
        .bind(tag_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;
    }

    let stale_ids: Vec<i32> = old_ids
        .iter()
        .copied()
        .filter(|id| !desired_ids.contains(id))
        .collect();

    if !stale_ids.is_empty() {
        sqlx::query(
            r#"
                DELETE FROM "tagsToNote"
                WHERE "noteId" = $1 AND "tagId" = ANY($2)
                "#,
        )
        .bind(note_id)
        .bind(&stale_ids)
        .execute(&mut *connection)
        .await
        .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;

        // GC is part of an ordinary content save, not an explicit vocabulary edit.
        let previous: Option<String> =
            sqlx::query_scalar("SELECT current_setting('blinko.organization_tag_gc',true)")
                .fetch_one(&mut *connection)
                .await
                .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;
        sqlx::query("SELECT set_config('blinko.organization_tag_gc','on',true)")
            .execute(&mut *connection)
            .await
            .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;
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
        .bind(&stale_ids)
        .bind(account_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;
        sqlx::query("SELECT set_config('blinko.organization_tag_gc',$1,true)")
            .bind(previous.unwrap_or_default())
            .execute(&mut *connection)
            .await
            .map_err(|error| AppError::unavailable("postgres tag sync", error.to_string()))?;
    }

    Ok(())
}

pub(crate) fn extract_tag_paths(content: &str) -> Vec<Vec<String>> {
    let code_blocks =
        Regex::new(r"(?s)\x60\x60\x60.*?\x60\x60\x60").expect("valid code-block regex");
    let hashtag = Regex::new(r"(?:^|\s)(#[^\s#]+)").expect("valid hashtag regex");
    let cleaned = code_blocks.replace_all(content, "");

    let mut paths = Vec::new();
    for captures in hashtag.captures_iter(&cleaned) {
        let Some(value) = captures.get(1) else {
            continue;
        };
        let parts: Vec<String> = value
            .as_str()
            .trim_start_matches('#')
            .split('/')
            .filter(|part| !part.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !parts.is_empty() && !paths.contains(&parts) {
            paths.push(parts);
        }
    }
    paths
}

fn pg_id(id: i64, kind: &str) -> AppResult<i32> {
    i32::try_from(id)
        .map_err(|_| AppError::Internal(format!("{kind} id is outside PostgreSQL INTEGER range")))
}

pub(crate) async fn serialize_save(
    connection: &mut sqlx::PgConnection,
    account: i32,
) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(1413564243,$1)")
        .bind(account)
        .execute(connection)
        .await
        .map_err(|e| AppError::unavailable("postgres save barrier", e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_nested_tags_and_ignores_code_blocks() {
        let fences = char::from(96).to_string().repeat(3);
        let input = format!("hello #rust/web\n{fences}md\n#ignored\n{fences}\n#notes");
        assert_eq!(
            extract_tag_paths(&input),
            vec![
                vec!["rust".to_owned(), "web".to_owned()],
                vec!["notes".to_owned()],
            ]
        );
    }

    #[test]
    fn does_not_treat_url_fragments_as_tags() {
        assert_eq!(
            extract_tag_paths("https://example.com/#section #real"),
            vec![vec!["real".to_owned()]]
        );
    }
}
