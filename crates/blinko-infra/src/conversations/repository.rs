use super::admission::ConversationScope;
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult, application::conversations::validate_title, domain::conversations::*,
    ports::conversations::ConversationRepository,
};
use serde::de::DeserializeOwned;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
#[derive(Clone)]
pub struct PostgresConversationRepository {
    pub pool: PgPool,
    pub(crate) scope: ConversationScope,
}
impl PostgresConversationRepository {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            scope: ConversationScope::Text,
        }
    }
    pub(crate) fn with_scope(pool: PgPool, scope: ConversationScope) -> Self {
        Self { pool, scope }
    }
    pub(super) async fn reap(&self, owner: i64) -> AppResult<()> {
        let mut tx = super::runs::begin_bounded(&self.pool).await?;
        let ids:Vec<Uuid>=sqlx::query_scalar("UPDATE ai_runs SET status='interrupted',error='Generation interrupted; start a new request.' WHERE account_id=$1 AND status='running' AND expires_at<=clock_timestamp() RETURNING assistant_message_id").bind(owner).fetch_all(&mut *tx).await.map_err(db)?;
        sqlx::query("UPDATE ai_messages SET status='interrupted' WHERE id=ANY($1)")
            .bind(ids)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        super::runs::reconcile_agent_on(&mut tx, owner).await?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub async fn input(&self, owner: i64, id: Uuid) -> AppResult<CreateRunInput> {
        let v: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT input FROM ai_runs WHERE id=$1 AND account_id=$2 AND conversation_id IN (SELECT id FROM ai_conversations WHERE mode=ANY($3::text[]))")
                .bind(id)
                .bind(owner)
                .bind(self.scope.modes())
                .fetch_optional(&self.pool)
                .await
                .map_err(db)?;
        decode(v.ok_or_else(missing)?)
    }
}
pub(crate) fn db(_: impl std::fmt::Display) -> AppError {
    AppError::unavailable("AI history", "storage operation failed")
}
pub(crate) fn missing() -> AppError {
    AppError::NotFound("AI conversation or run not found".into())
}
pub(crate) fn conflict() -> AppError {
    AppError::Conflict("AI conversation changed or run is unavailable".into())
}
pub(crate) fn decode<T: DeserializeOwned>(v: serde_json::Value) -> AppResult<T> {
    serde_json::from_value(v).map_err(db)
}
pub(crate) async fn lock_owner(tx: &mut PgConnection, owner: i64) -> AppResult<()> {
    let id: Option<i32> = sqlx::query_scalar("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
        .bind(i32::try_from(owner).map_err(|_| missing())?)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
    id.ok_or_else(missing)?;
    Ok(())
}
pub(crate) async fn lock_conversation(
    tx: &mut PgConnection,
    owner: i64,
    id: Uuid,
) -> AppResult<Conversation> {
    let v: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT to_jsonb(c) FROM ai_conversations c WHERE id=$1 AND account_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    decode(v.ok_or_else(missing)?)
}
#[async_trait]
impl ConversationRepository for PostgresConversationRepository {
    async fn list(
        &self,
        owner: i64,
        cursor: Option<String>,
        limit: usize,
    ) -> AppResult<ConversationPage> {
        if !(1..=50).contains(&limit) {
            return Err(AppError::InvalidInput("invalid page size".into()));
        }
        let c = cursor
            .map(|s| {
                serde_json::from_str::<(i64, Uuid)>(&s)
                    .map_err(|_| AppError::InvalidInput("invalid cursor".into()))
            })
            .transpose()?;
        let rows:Vec<serde_json::Value>=sqlx::query_scalar("SELECT to_jsonb(c)||jsonb_build_object('page_us',(extract(epoch from updated_at)*1000000)::bigint) FROM ai_conversations c WHERE account_id=$1 AND mode=ANY($5::text[]) AND ($2::bigint IS NULL OR ((extract(epoch from updated_at)*1000000)::bigint,id)<($2::bigint,$3::uuid)) ORDER BY updated_at DESC,id DESC LIMIT $4").bind(owner).bind(c.as_ref().map(|c|c.0)).bind(c.as_ref().map(|c|c.1)).bind(limit as i64+1).bind(self.scope.modes()).fetch_all(&self.pool).await.map_err(db)?;
        let more = rows.len() > limit;
        let page_us = rows
            .get(limit.saturating_sub(1))
            .and_then(|v| v["page_us"].as_i64());
        let items: Vec<Conversation> = rows
            .into_iter()
            .take(limit)
            .map(decode)
            .collect::<AppResult<_>>()?;
        let next_cursor = if more {
            items
                .last()
                .map(|c| serde_json::to_string(&(page_us.unwrap_or(0), c.id)).expect("cursor"))
        } else {
            None
        };
        Ok(ConversationPage { items, next_cursor })
    }
    async fn create(
        &self,
        owner: i64,
        mode: ConversationMode,
        title: String,
    ) -> AppResult<Conversation> {
        validate_title(&title)?;
        if !self.scope.matches(mode) {
            return Err(missing());
        }
        let v=sqlx::query_scalar("INSERT INTO ai_conversations(id,account_id,mode,title) VALUES($1,$2,$3,$4) RETURNING to_jsonb(ai_conversations)").bind(Uuid::new_v4()).bind(owner).bind(match mode { ConversationMode::Chat=>"chat",ConversationMode::Notes=>"notes",ConversationMode::Agent=>"agent" }).bind(title).fetch_one(&self.pool).await.map_err(db)?;
        decode(v)
    }
    async fn get(&self, owner: i64, id: Uuid) -> AppResult<Conversation> {
        self.reap(owner).await?;
        let v: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT to_jsonb(c) FROM ai_conversations c WHERE id=$1 AND account_id=$2 AND mode=ANY($3::text[])",
        )
        .bind(id)
        .bind(owner)
        .bind(self.scope.modes())
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        decode(v.ok_or_else(missing)?)
    }
    async fn rename(
        &self,
        owner: i64,
        id: Uuid,
        version: i64,
        title: String,
    ) -> AppResult<Conversation> {
        validate_title(&title)?;
        let mut tx = super::runs::begin_bounded(&self.pool).await?;
        lock_owner(&mut tx, owner).await?;
        let c = lock_conversation(&mut tx, owner, id).await?;
        if !self.scope.matches(c.mode) {
            return Err(missing());
        }
        if c.version != version {
            return Err(conflict());
        }
        let v=sqlx::query_scalar("UPDATE ai_conversations SET title=$2,version=version+1,updated_at=clock_timestamp() WHERE id=$1 RETURNING to_jsonb(ai_conversations)").bind(id).bind(title).fetch_one(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        decode(v)
    }
    async fn delete(&self, owner: i64, id: Uuid, version: i64) -> AppResult<()> {
        self.reap(owner).await?;
        let mut tx = super::runs::begin_bounded(&self.pool).await?;
        lock_owner(&mut tx, owner).await?;
        let c = lock_conversation(&mut tx, owner, id).await?;
        if !self.scope.matches(c.mode) {
            return Err(missing());
        }
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ai_runs WHERE conversation_id=$1 AND status='running')",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if active || c.version != version {
            return Err(conflict());
        }
        sqlx::query("DELETE FROM ai_conversations WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    async fn messages(
        &self,
        owner: i64,
        id: Uuid,
        cursor: Option<String>,
        limit: usize,
    ) -> AppResult<MessagePage> {
        self.get(owner, id).await?;
        if !(1..=100).contains(&limit) {
            return Err(AppError::InvalidInput("invalid page size".into()));
        }
        let after = cursor
            .map(|s| {
                s.parse::<i64>()
                    .map_err(|_| AppError::InvalidInput("invalid cursor".into()))
            })
            .transpose()?
            .unwrap_or(0);
        let rows:Vec<serde_json::Value>=sqlx::query_scalar("SELECT to_jsonb(m)||jsonb_build_object('selection',r.selection,'model',r.model,'protocol',r.protocol) FROM ai_messages m JOIN ai_runs r ON r.id=m.run_id WHERE m.conversation_id=$1 AND m.sequence>$2 ORDER BY m.sequence LIMIT $3").bind(id).bind(after).bind(limit as i64+1).fetch_all(&self.pool).await.map_err(db)?;
        let more = rows.len() > limit;
        let mut items: Vec<StoredMessage> = rows
            .into_iter()
            .take(limit)
            .map(decode)
            .collect::<AppResult<_>>()?;
        // Sources are historical evidence, not a permission grant. Resolve against live notes.
        for m in &mut items {
            let ids: Vec<i64> = m.sources.iter().map(|s| s.note_id).collect();
            let live:Vec<i32>=sqlx::query_scalar("SELECT id FROM notes WHERE id::bigint=ANY($1) AND \"accountId\"=$2 AND NOT \"isRecycle\"").bind(ids).bind(owner).fetch_all(&self.pool).await.map_err(db)?;
            m.sources
                .retain(|s| live.iter().any(|id| i64::from(*id) == s.note_id));
        }
        let next_cursor = if more {
            items.last().map(|m| m.sequence.to_string())
        } else {
            None
        };
        Ok(MessagePage { items, next_cursor })
    }
    async fn create_run(
        &self,
        owner: i64,
        id: Uuid,
        input: CreateRunInput,
    ) -> AppResult<StoredRun> {
        self.reap(owner).await?;
        let identity = serde_json::to_value(&input).map_err(db)?;
        let admission = super::admission::RunAdmissionInput {
            run_id: input.run_id,
            text: input.text,
            expected_version: input.expected_version,
            model_id: input.model_id,
            parameters: input.parameters,
            identity,
            scope: ConversationScope::Text,
        };
        let mut tx = super::runs::begin_bounded(&self.pool).await?;
        let result = super::admission::admit_run_on(&mut tx, owner, id, &admission).await?;
        tx.commit().await.map_err(db)?;
        Ok(result.run)
    }
    async fn input(&self, owner: i64, id: Uuid) -> AppResult<CreateRunInput> {
        PostgresConversationRepository::input(self, owner, id).await
    }
    async fn get_run(&self, owner: i64, id: Uuid) -> AppResult<StoredRun> {
        self.reap(owner).await?;
        let v: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT to_jsonb(r) FROM ai_runs r WHERE id=$1 AND account_id=$2 AND conversation_id IN (SELECT id FROM ai_conversations WHERE mode=ANY($3::text[]))")
                .bind(id)
                .bind(owner)
                .bind(self.scope.modes())
                .fetch_optional(&self.pool)
                .await
                .map_err(db)?;
        decode(v.ok_or_else(missing)?)
    }
    async fn claim(&self, owner: i64, id: Uuid) -> AppResult<RunLease> {
        self.claim_run(owner, id).await
    }
    async fn heartbeat(&self, lease: &RunLease) -> AppResult<bool> {
        self.heartbeat_run(lease).await
    }
    async fn checkpoint(&self, lease: &RunLease, text: &str, reasoning: &str) -> AppResult<()> {
        self.checkpoint_run(lease, text, reasoning).await
    }
    async fn set_sources(
        &self,
        lease: &RunLease,
        sources: Vec<ConversationSource>,
    ) -> AppResult<()> {
        self.sources_run(lease, sources).await
    }
    async fn finish(&self, lease: &RunLease, outcome: RunOutcome) -> AppResult<()> {
        self.finish_run(lease, outcome).await
    }
    async fn cancel(&self, owner: i64, id: Uuid) -> AppResult<StoredRun> {
        self.cancel_run(owner, id).await
    }
}
