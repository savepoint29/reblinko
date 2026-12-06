use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct JobSpec {
    pub kind: String,
    pub payload: Value,
}

impl JobSpec {
    #[must_use]
    pub fn new(kind: impl Into<String>, payload: Value) -> Self {
        Self {
            kind: kind.into(),
            payload,
        }
    }
}

pub const ATTACHMENT_OBJECT_DELETE_JOB: &str = "attachment.object_delete";
pub const ATTACHMENT_OBJECT_CLEANUP_JOB: &str = "attachment.object_cleanup";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AttachmentObjectJobPayload {
    pub attachment_id: i64,
    pub account_id: Option<i64>,
    pub path: String,
    pub reason: String,
}

#[must_use]
pub fn attachment_object_delete_job(
    attachment_id: i64,
    account_id: Option<i64>,
    path: impl Into<String>,
    reason: impl Into<String>,
) -> JobSpec {
    JobSpec::new(
        ATTACHMENT_OBJECT_DELETE_JOB,
        serde_json::to_value(AttachmentObjectJobPayload {
            attachment_id,
            account_id,
            path: path.into(),
            reason: reason.into(),
        })
        .expect("attachment delete job payload is serializable"),
    )
}

#[must_use]
pub fn attachment_object_cleanup_job(
    attachment_id: i64,
    account_id: Option<i64>,
    path: impl Into<String>,
    reason: impl Into<String>,
) -> JobSpec {
    JobSpec::new(
        ATTACHMENT_OBJECT_CLEANUP_JOB,
        serde_json::to_value(AttachmentObjectJobPayload {
            attachment_id,
            account_id,
            path: path.into(),
            reason: reason.into(),
        })
        .expect("attachment cleanup job payload is serializable"),
    )
}

pub const WEBHOOK_DELIVERY_JOB: &str = "webhook.delivery";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WebhookDeliveryJobPayload {
    pub event_id: String,
    pub webhook_type: String,
    pub activity_type: String,
    pub data: Value,
}

#[must_use]
pub fn webhook_delivery_job(payload: WebhookDeliveryJobPayload) -> JobSpec {
    JobSpec::new(
        WEBHOOK_DELIVERY_JOB,
        serde_json::to_value(payload).expect("webhook delivery job payload is serializable"),
    )
}

pub const EMBEDDING_UPSERT_JOB: &str = "embedding.upsert";
pub const EMBEDDING_REBUILD_JOB: &str = "embedding.rebuild";
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingJobPayload {
    pub generation_id: i64,
    pub note_id: i32,
    pub revision: i64,
    pub content_hash: String,
    pub model: String,
    pub dimensions: i32,
    pub chunk_version: i32,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingRebuildPayload {
    pub generation_id: i64,
    pub cursor: i32,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct JobSummaryResponse {
    pub id: i64,
    pub kind: String,
    pub state: String,
    pub attempts: i32,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct JobStatusResponse {
    pub counts: std::collections::BTreeMap<String, i64>,
    pub recent: Vec<JobSummaryResponse>,
}
