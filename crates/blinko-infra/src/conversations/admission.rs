use blinko_core::domain::conversations::ConversationMode;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConversationScope {
    Text,
    Agent,
}
impl ConversationScope {
    pub(crate) fn modes(self) -> Vec<String> {
        match self {
            Self::Text => vec!["chat".into(), "notes".into()],
            Self::Agent => vec!["agent".into()],
        }
    }
    pub(crate) fn matches(self, mode: ConversationMode) -> bool {
        match self {
            Self::Text => mode != ConversationMode::Agent,
            Self::Agent => mode == ConversationMode::Agent,
        }
    }
}

use super::repository::{conflict, db, decode, lock_conversation, lock_owner, missing};
use blinko_core::{
    AppResult,
    application::conversations::{validate_input, validate_parameters},
    domain::conversations::{GenerationParameters, StoredRun},
};
use sqlx::PgConnection;
use uuid::Uuid;
pub(crate) struct RunAdmissionInput {
    pub run_id: Uuid,
    pub text: String,
    pub expected_version: i64,
    pub model_id: Option<Uuid>,
    pub parameters: GenerationParameters,
    pub identity: serde_json::Value,
    pub scope: ConversationScope,
}
pub(crate) struct AdmissionResult {
    pub run: StoredRun,
    pub created: bool,
}
pub(crate) async fn admit_run_on(
    connection: &mut PgConnection,
    owner: i64,
    id: Uuid,
    input: &RunAdmissionInput,
) -> AppResult<AdmissionResult> {
    lock_owner(connection, owner).await?;
    let c = lock_conversation(connection, owner, id).await?;
    if !input.scope.matches(c.mode) {
        return Err(missing());
    }
    validate_input(&input.text, c.mode)?;
    validate_parameters(&input.parameters)?;
    let previous: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT to_jsonb(r) FROM ai_runs r WHERE id=$1")
            .bind(input.run_id)
            .fetch_optional(&mut *connection)
            .await
            .map_err(db)?;
    let value = input.identity.clone();
    if let Some(p) = previous {
        if p["account_id"].as_i64() != Some(owner) {
            return Err(missing());
        }
        if p["conversation_id"].as_str() != Some(&id.to_string()) || p["input"] != value {
            return Err(conflict());
        }
        return Ok(AdmissionResult {
            run: decode(p)?,
            created: false,
        });
    }
    let active: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_runs WHERE account_id=$1 AND status='running'")
            .bind(owner)
            .fetch_one(&mut *connection)
            .await
            .map_err(db)?;
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ai_runs WHERE conversation_id=$1 AND status='running')",
    )
    .bind(id)
    .fetch_one(&mut *connection)
    .await
    .map_err(db)?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ai_messages WHERE conversation_id=$1")
            .bind(id)
            .fetch_one(&mut *connection)
            .await
            .map_err(db)?;
    if c.version != input.expected_version || active >= 4 || same || count >= 500 {
        return Err(conflict());
    }
    let catalog = crate::ai::catalog::load_on(connection).await?;
    let feature = match c.mode {
        ConversationMode::Chat | ConversationMode::Agent => {
            blinko_core::domain::ai_catalog::AiFeature::Chat
        }
        ConversationMode::Notes => blinko_core::domain::ai_catalog::AiFeature::Notes,
    };
    let selection = crate::ai::catalog::resolve(&catalog, feature, input.model_id)?.selection;
    blinko_core::application::ai_budget::effective_output(
        &selection.budget,
        input.parameters.max_output_tokens,
    )?;
    let user = Uuid::new_v4();
    let assistant = Uuid::new_v4();
    let v=sqlx::query_scalar("INSERT INTO ai_runs(id,conversation_id,account_id,input,user_message_id,assistant_message_id,selection,model,protocol) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING to_jsonb(ai_runs)").bind(input.run_id).bind(id).bind(owner).bind(value).bind(user).bind(assistant).bind(serde_json::to_value(&selection).map_err(db)?).bind(&selection.model).bind(&selection.protocol).fetch_one(&mut *connection).await.map_err(db)?;
    sqlx::query("INSERT INTO ai_messages(id,conversation_id,sequence,role,content,run_id,status) VALUES($1,$2,$3,'user',$4,$5,'completed'),($6,$2,$3+1,'assistant','',$5,'running')").bind(user).bind(id).bind(count+1).bind(&input.text).bind(input.run_id).bind(assistant).execute(&mut *connection).await.map_err(db)?;
    let title: String = input
        .text
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    sqlx::query("UPDATE ai_conversations SET title=CASE WHEN title='' THEN $2 ELSE title END,version=version+1,updated_at=clock_timestamp() WHERE id=$1").bind(id).bind(title).execute(&mut *connection).await.map_err(db)?;

    Ok(AdmissionResult {
        run: decode(v)?,
        created: true,
    })
}
