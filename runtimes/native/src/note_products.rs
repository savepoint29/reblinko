use crate::{ApiError, AppState, authenticated_account_id};
use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    routing::get,
};
use blinko_core::{
    RequestContext,
    application::note_products::{HistoryItem, NoteProductService},
};
use blinko_infra::note_products::PostgresNoteProducts;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
pub(crate) fn service(s: &AppState) -> blinko_core::AppResult<NoteProductService> {
    Ok(NoteProductService::new(Arc::new(
        PostgresNoteProducts::new(s.postgres()?.clone()),
    )))
}
#[derive(Serialize)]
struct HistoryResponse {
    items: Vec<VersionResponse>,
    total: i64,
}
#[derive(Serialize)]
struct VersionResponse {
    id: i64,
    version: i32,
    content: String,
    metadata: Option<serde_json::Value>,
    created_at_millis: i64,
}
fn version_dto(h: HistoryItem) -> VersionResponse {
    VersionResponse {
        id: h.id,
        version: h.version,
        content: h.content,
        metadata: h.metadata,
        created_at_millis: h.created_at_millis,
    }
}
#[derive(Deserialize)]
struct Pagination {
    page: Option<u32>,
    size: Option<u32>,
}
#[derive(Deserialize)]
struct ReviewQuery {
    random: Option<bool>,
    limit: Option<u32>,
}
#[derive(Deserialize, Serialize)]
struct Target {
    account_id: i64,
    can_edit: bool,
}
#[derive(Deserialize, Serialize)]
struct Shares {
    targets: Vec<Target>,
}
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/notes/{id}/history", get(history))
        .route("/api/v2/notes/{id}/versions/{version}", get(version))
        .route("/api/v2/notes/{id}/internal-shares", get(shares).put(share))
        .route("/api/v2/notes/review", get(review))
}
async fn history(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Query(p): Query<Pagination>,
) -> Result<Json<HistoryResponse>, ApiError> {
    let h = service(&s)?
        .history(
            authenticated_account_id(&c)?,
            id,
            p.page.unwrap_or(1),
            p.size.unwrap_or(100),
        )
        .await?;
    Ok(Json(HistoryResponse {
        items: h.items.into_iter().map(version_dto).collect(),
        total: h.total,
    }))
}
async fn version(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path((id, version)): Path<(i64, i32)>,
) -> Result<Json<VersionResponse>, ApiError> {
    Ok(Json(version_dto(
        service(&s)?
            .version(authenticated_account_id(&c)?, id, version)
            .await?,
    )))
}
async fn shares(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<Shares>, ApiError> {
    Ok(Json(Shares {
        targets: service(&s)?
            .shares(authenticated_account_id(&c)?, id)
            .await?
            .into_iter()
            .map(|(account_id, can_edit)| Target {
                account_id,
                can_edit,
            })
            .collect(),
    }))
}
async fn share(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(input): Json<Shares>,
) -> Result<Json<Shares>, ApiError> {
    let owner = authenticated_account_id(&c)?;
    service(&s)?
        .share(
            owner,
            id,
            &input
                .targets
                .iter()
                .map(|t| (t.account_id, t.can_edit))
                .collect::<Vec<_>>(),
        )
        .await?;
    Ok(Json(input))
}
async fn review(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Query(p): Query<ReviewQuery>,
) -> Result<Json<blinko_contract::knowledge::NoteCardsResponse>, ApiError> {
    let actor = authenticated_account_id(&c)?;
    let ids = service(&s)?
        .review_ids(actor, p.random.unwrap_or(false), p.limit.unwrap_or(30))
        .await?;
    let mut items = vec![];
    for id in ids {
        items.push(crate::knowledge::project(&s, actor, s.notes.detail(actor, id).await?).await?);
    }
    Ok(Json(blinko_contract::knowledge::NoteCardsResponse {
        items,
        page: 1,
        size: p.limit.unwrap_or(30),
    }))
}
