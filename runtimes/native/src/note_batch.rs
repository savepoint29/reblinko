use crate::{ApiError, AppState, authenticated_account_id};
use axum::{Extension, Json, Router, extract::State, routing::post};
use blinko_core::{RequestContext, domain::note::NotePatch};
use serde::{Deserialize, Serialize};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    id: i64,
    content: Option<String>,
    note_type: Option<i32>,
    is_archived: Option<bool>,
    is_recycle: Option<bool>,
    sort_order: Option<i32>,
}
#[derive(Deserialize)]
struct Updates {
    updates: Vec<Patch>,
    append_tag: Option<String>,
}
#[derive(Deserialize)]
struct Ids {
    ids: Vec<i64>,
}
#[derive(Serialize)]
struct Count {
    count: usize,
}
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/notes/batch", post(update))
        .route("/api/v2/notes/batch-delete", post(delete))
        .route("/api/v2/notes/batch-trash", post(trash))
        .route("/api/v2/notes/recycle", axum::routing::delete(clear))
}
async fn update(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<Updates>,
) -> Result<Json<Count>, ApiError> {
    if i.updates
        .iter()
        .any(|p| p.note_type.is_some_and(|t| !(0..=2).contains(&t)))
    {
        return Err(blinko_core::AppError::InvalidInput("note type must be 0..2".into()).into());
    }
    let updates = i
        .updates
        .into_iter()
        .map(|p| {
            (
                p.id,
                NotePatch {
                    content: p.content,
                    note_type: p.note_type,
                    is_archived: p.is_archived,
                    is_recycle: p.is_recycle,
                    sort_order: p.sort_order,
                    ..Default::default()
                },
            )
        })
        .collect::<Vec<_>>();
    Ok(Json(Count {
        count: s
            .notes
            .update_many(
                authenticated_account_id(&c)?,
                &updates,
                i.append_tag.as_deref(),
            )
            .await?,
    }))
}
async fn delete(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<Ids>,
) -> Result<Json<Count>, ApiError> {
    Ok(Json(Count {
        count: s
            .notes
            .delete_many(authenticated_account_id(&c)?, &i.ids)
            .await?,
    }))
}
async fn trash(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<Ids>,
) -> Result<Json<Count>, ApiError> {
    Ok(Json(Count {
        count: s
            .notes
            .trash_many(authenticated_account_id(&c)?, &i.ids)
            .await?,
    }))
}
async fn clear(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Count>, ApiError> {
    Ok(Json(Count {
        count: s
            .notes
            .clear_recycle_bin(authenticated_account_id(&c)?)
            .await?,
    }))
}
