use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::reference::{NoteReferenceRelations, NoteReferenceSummary},
    ports::references::ReferenceRepository,
};
use sqlx::{FromRow, PgPool};

#[derive(Clone, Debug)]
pub struct PostgresReferenceRepository {
    pool: PgPool,
}

impl PostgresReferenceRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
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

#[async_trait]
impl ReferenceRepository for PostgresReferenceRepository {
    async fn sync_owned(
        &self,
        account_id: i64,
        from_note_id: i64,
        to_note_ids: &[i64],
    ) -> AppResult<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| AppError::unavailable("postgres references", e.to_string()))?;
        crate::tags::serialize_save(&mut tx, pg_id(account_id, "account")?).await?;
        sync_in_transaction(&mut tx, account_id, from_note_id, to_note_ids).await?;
        tx.commit()
            .await
            .map_err(|e| AppError::unavailable("postgres references", e.to_string()))?;
        Ok(())
    }

    async fn relations_owned(
        &self,
        account_id: i64,
        note_id: i64,
    ) -> AppResult<NoteReferenceRelations> {
        let account_id = pg_id(account_id, "account")?;
        let note_id = pg_id(note_id, "note")?;

        let references = sqlx::query_as::<_, ReferenceRow>(
            r#"
            SELECT
                n."id" AS note_id,
                n."content",
                (EXTRACT(EPOCH FROM n."createdAt") * 1000)::bigint AS created_at_millis,
                (EXTRACT(EPOCH FROM n."updatedAt") * 1000)::bigint AS updated_at_millis
            FROM "noteReference" r
            JOIN "notes" n ON n."id" = r."toNoteId"
            JOIN "notes" owner ON owner."id" = r."fromNoteId"
            WHERE r."fromNoteId" = $1
              AND owner."accountId" = $2
              AND n."accountId" = $2
            ORDER BY r."id" ASC
            "#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres references", error.to_string()))?
        .into_iter()
        .map(Into::into)
        .collect();

        let referenced_by = sqlx::query_as::<_, ReferenceRow>(
            r#"
            SELECT
                n."id" AS note_id,
                n."content",
                (EXTRACT(EPOCH FROM n."createdAt") * 1000)::bigint AS created_at_millis,
                (EXTRACT(EPOCH FROM n."updatedAt") * 1000)::bigint AS updated_at_millis
            FROM "noteReference" r
            JOIN "notes" n ON n."id" = r."fromNoteId"
            JOIN "notes" owner ON owner."id" = r."toNoteId"
            WHERE r."toNoteId" = $1
              AND owner."accountId" = $2
              AND n."accountId" = $2
            ORDER BY r."id" ASC
            "#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("postgres references", error.to_string()))?
        .into_iter()
        .map(Into::into)
        .collect();

        Ok(NoteReferenceRelations {
            references,
            referenced_by,
        })
    }
}

fn pg_id(id: i64, kind: &str) -> AppResult<i32> {
    i32::try_from(id)
        .map_err(|_| AppError::Internal(format!("{kind} id is outside PostgreSQL INTEGER range")))
}

pub(crate) async fn sync_in_transaction(
    connection: &mut sqlx::PgConnection,
    account_id: i64,
    from_note_id: i64,
    to_note_ids: &[i64],
) -> AppResult<()> {
    let account = pg_id(account_id, "account")?;
    let from = pg_id(from_note_id, "note")?;
    let mut ids = to_note_ids
        .iter()
        .map(|id| pg_id(*id, "note"))
        .collect::<AppResult<Vec<_>>>()?;
    ids.sort_unstable();
    ids.dedup();
    ids.retain(|id| *id != from);
    let owns: Option<i32> =
        sqlx::query_scalar(r#"SELECT id FROM notes WHERE id=$1 AND "accountId"=$2 FOR UPDATE"#)
            .bind(from)
            .bind(account)
            .fetch_optional(&mut *connection)
            .await
            .map_err(reference_error)?;
    if owns.is_none() {
        return Err(AppError::NotFound("note not found".into()));
    }
    let targets: Vec<i32> = sqlx::query_scalar(
        r#"SELECT id FROM notes WHERE id=ANY($1) AND "accountId"=$2 ORDER BY id FOR KEY SHARE"#,
    )
    .bind(&ids)
    .bind(account)
    .fetch_all(&mut *connection)
    .await
    .map_err(reference_error)?;
    if targets.len() != ids.len() {
        return Err(AppError::NotFound("referenced note not found".into()));
    }
    sqlx::query(r#"DELETE FROM "noteReference" WHERE "fromNoteId"=$1"#)
        .bind(from)
        .execute(&mut *connection)
        .await
        .map_err(reference_error)?;
    for id in ids {
        sqlx::query(r#"INSERT INTO "noteReference"("fromNoteId","toNoteId") VALUES($1,$2) ON CONFLICT("fromNoteId","toNoteId") DO NOTHING"#).bind(from).bind(id).execute(&mut *connection).await.map_err(reference_error)?;
    }
    Ok(())
}
fn reference_error(error: sqlx::Error) -> AppError {
    AppError::unavailable("postgres references", error.to_string())
}
