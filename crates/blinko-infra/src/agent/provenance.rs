//! Complete bounded dependencies survive deleted sources and copied history.
use super::PostgresAgentRepository;
use crate::conversations::{
    repository::{db, missing},
    runs::begin_bounded,
};
use blinko_core::{
    AppResult, domain::conversations::MessagePage, ports::conversations::ConversationRepository,
};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;
pub(crate) async fn source_status_on(
    tx: &mut Transaction<'_, Postgres>,
    owner: i64,
    run: Uuid,
) -> AppResult<&'static str> {
    let (unavailable,changed):(bool,bool)=sqlx::query_as("SELECT coalesce(bool_or(n.id IS NULL),false),coalesce(bool_or(n.revision<>s.revision),false) FROM ai_agent_insight_sources s LEFT JOIN notes n ON n.id=s.note_id AND n.\"accountId\"=$2 AND NOT n.\"isRecycle\" WHERE s.run_id=$1").bind(run).bind(owner).fetch_one(&mut **tx).await.map_err(db)?;
    Ok(if unavailable {
        "unavailable"
    } else if changed {
        "changed"
    } else {
        "valid"
    })
}
impl PostgresAgentRepository {
    pub async fn insight_status(&self, owner: i64, run: Uuid) -> AppResult<String> {
        let mut tx = begin_bounded(&self.pool).await?;
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ai_runs WHERE id=$1 AND account_id=$2)",
        )
        .bind(run)
        .bind(owner)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !owned {
            return Err(missing());
        }
        let result = source_status_on(&mut tx, owner, run).await?.to_string();
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
    pub async fn inherit_insight_sources(
        &self,
        owner: i64,
        run: Uuid,
        previous: Uuid,
    ) -> AppResult<bool> {
        let mut tx = begin_bounded(&self.pool).await?;
        let owned:Option<Uuid>=sqlx::query_scalar("SELECT r.id FROM ai_runs r JOIN ai_runs p ON p.id=$2 AND p.account_id=r.account_id AND p.conversation_id=r.conversation_id WHERE r.id=$1 AND r.account_id=$3 AND r.status='running' FOR UPDATE OF r").bind(run).bind(previous).bind(owner).fetch_optional(&mut *tx).await.map_err(db)?;
        owned.ok_or_else(missing)?;
        sqlx::query("INSERT INTO ai_agent_insight_sources(run_id,note_id,revision) SELECT $1,note_id,revision FROM ai_agent_insight_sources WHERE run_id=$2 ON CONFLICT DO NOTHING").bind(run).bind(previous).execute(&mut *tx).await.map_err(db)?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM ai_agent_insight_sources WHERE run_id=$1")
                .bind(run)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if count > 8000 {
            tx.rollback().await.map_err(db)?;
            return Ok(false);
        }
        tx.commit().await.map_err(db)?;
        Ok(true)
    }
    pub async fn messages(
        &self,
        owner: i64,
        conversation: Uuid,
        cursor: Option<String>,
        limit: usize,
    ) -> AppResult<MessagePage> {
        let mut page = self
            .conversations
            .messages(owner, conversation, cursor, limit)
            .await?;
        for message in &mut page.items {
            if message.role == "assistant" {
                let status = self.insight_status(owner, message.run_id).await?;
                if status == "unavailable" {
                    message.content = "Summary source unavailable".into();
                    message.reasoning.clear();
                    message.sources.clear();
                } else if status == "changed" {
                    message
                        .content
                        .push_str("\n\n[Historical snapshot: source notes have since changed.]");
                }
            }
        }
        Ok(page)
    }
}
