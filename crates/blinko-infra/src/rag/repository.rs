use super::config::db;
use async_trait::async_trait;
use blinko_core::{AppResult, domain::rag::RagSource, ports::rag::RagRepository};
use sqlx::{FromRow, PgPool};
pub struct PostgresRagRepository {
    pub pool: PgPool,
}
#[derive(FromRow)]
struct Source {
    note_id: i32,
    chunk_index: i32,
    content: String,
    distance: f64,
}
#[async_trait]
impl RagRepository for PostgresRagRepository {
    async fn search_owned(
        &self,
        account_id: i64,
        generation_id: i64,
        vector: &[f32],
        limit: usize,
    ) -> AppResult<Vec<RagSource>> {
        let vector = serde_json::to_string(vector).map_err(db)?;
        let rows:Vec<Source>=sqlx::query_as("SELECT e.note_id,e.chunk_index,e.content,(e.embedding <=> $1::text::vector) AS distance FROM note_embeddings e JOIN notes n ON n.id=e.note_id JOIN rag_settings s ON s.id=1 AND s.enabled AND s.active_generation=e.generation_id WHERE e.generation_id=$2 AND n.\"accountId\"=$3 AND NOT n.\"isRecycle\" AND e.revision=n.revision AND e.content_hash=md5(n.content) ORDER BY distance,e.note_id,e.chunk_index LIMIT $4").bind(vector).bind(generation_id).bind(account_id).bind(limit as i64).fetch_all(&self.pool).await.map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|s| RagSource {
                note_id: i64::from(s.note_id),
                chunk_index: s.chunk_index,
                content: s.content,
                distance: s.distance,
            })
            .collect())
    }
}
