use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::reference::{NoteReferenceRelations, NoteReferenceSummary},
    ports::references::ReferenceRepository,
};
use sqlx::{FromRow, SqlitePool};

#[derive(Clone, Debug)]
pub struct SqliteReferenceRepository {
    pool: SqlitePool,
}

impl SqliteReferenceRepository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[derive(Debug, FromRow)]
struct ReferenceRow {
    note_id: i64,
    content: String,
    created_at_millis: i64,
    updated_at_millis: i64,
}

impl From<ReferenceRow> for NoteReferenceSummary {
    fn from(row: ReferenceRow) -> Self {
        Self {
            note_id: row.note_id,
            content: row.content,
            created_at_millis: row.created_at_millis,
            updated_at_millis: row.updated_at_millis,
        }
    }
}

#[async_trait]
impl ReferenceRepository for SqliteReferenceRepository {
    async fn sync_owned(
        &self,
        account_id: i64,
        from_note_id: i64,
        to_note_ids: &[i64],
    ) -> AppResult<()> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| AppError::unavailable("sqlite references", e.to_string()))?;
        super::relations::sync_references(&mut tx, account_id, from_note_id, to_note_ids).await?;
        tx.commit()
            .await
            .map_err(|e| AppError::unavailable("sqlite references", e.to_string()))?;
        Ok(())
    }

    async fn relations_owned(
        &self,
        account_id: i64,
        note_id: i64,
    ) -> AppResult<NoteReferenceRelations> {
        let references = sqlx::query_as::<_, ReferenceRow>(
            r#"
            SELECT
                n."id" AS note_id,
                n."content",
                n."createdAt" AS created_at_millis,
                n."updatedAt" AS updated_at_millis
            FROM "noteReference" r
            JOIN "notes" n ON n."id" = r."toNoteId"
            JOIN "notes" owner ON owner.rowid = r."fromNoteId"
            WHERE r."fromNoteId" = ?1
              AND owner."accountId" = ?2
              AND n."accountId" = ?2
            ORDER BY r.rowid ASC
            "#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("sqlite references", error.to_string()))?
        .into_iter()
        .map(Into::into)
        .collect();

        let referenced_by = sqlx::query_as::<_, ReferenceRow>(
            r#"
            SELECT
                n."id" AS note_id,
                n."content",
                n."createdAt" AS created_at_millis,
                n."updatedAt" AS updated_at_millis
            FROM "noteReference" r
            JOIN "notes" n ON n."id" = r."fromNoteId"
            JOIN "notes" owner ON owner.rowid = r."toNoteId"
            WHERE r."toNoteId" = ?1
              AND owner."accountId" = ?2
              AND n."accountId" = ?2
            ORDER BY r.rowid ASC
            "#,
        )
        .bind(note_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| AppError::unavailable("sqlite references", error.to_string()))?
        .into_iter()
        .map(Into::into)
        .collect();

        Ok(NoteReferenceRelations {
            references,
            referenced_by,
        })
    }
}
