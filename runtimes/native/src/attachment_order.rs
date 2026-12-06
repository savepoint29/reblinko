use crate::{ApiError, AppState, authenticated_account_id};
use axum::{
    Json, Router,
    extract::{Extension, State},
    routing::put,
};
use blinko_core::{
    RequestContext,
    application::attachment_order::{AttachmentOrder, AttachmentOrderService},
};
use blinko_infra::attachment_order::PostgresAttachmentOrder;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
#[derive(Deserialize)]
struct Update {
    path: String,
    sort_order: i32,
}
#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    note_id: Option<i64>,
    updates: Vec<Update>,
}
#[derive(Serialize)]
struct Output {
    updated: usize,
}
pub fn router() -> Router<AppState> {
    Router::new().route("/api/v2/attachments/order", put(reorder))
}
async fn reorder(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(input): Json<Input>,
) -> Result<Json<Output>, ApiError> {
    let updates: Vec<_> = input
        .updates
        .into_iter()
        .map(|u| AttachmentOrder {
            path: u.path,
            sort_order: u.sort_order,
        })
        .collect();
    let repository = Arc::new(PostgresAttachmentOrder::new(s.postgres()?.clone()));
    let actor = authenticated_account_id(&c)?;
    if let Some(note_id) = input.note_id {
        repository
            .reorder_for_note(actor, note_id, &updates)
            .await?;
    } else {
        AttachmentOrderService::new(repository)
            .reorder(actor, &updates)
            .await?;
    }
    Ok(Json(Output {
        updated: updates.len(),
    }))
}
