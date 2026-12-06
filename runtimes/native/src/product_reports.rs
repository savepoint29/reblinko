use crate::{ApiError, AppState, authenticated_account_id};
use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, Query, State},
    http::{Response, header},
    routing::get,
};
use blinko_core::{AppError, RequestContext, application::product_reports::*};
use blinko_infra::product_reports::PostgresProductReports;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
fn service(s: &AppState) -> blinko_core::AppResult<ProductReportsService> {
    Ok(ProductReportsService::new(Arc::new(
        PostgresProductReports::new(s.postgres()?.clone()),
    )))
}
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/analytics/daily", get(daily))
        .route("/api/v2/analytics/monthly", get(monthly))
        .route("/api/v2/fonts", get(fonts))
        .route("/api/v2/fonts/data", get(font_data))
}
#[derive(Serialize)]
struct DailyDto {
    date: String,
    count: i64,
}
#[derive(Serialize)]
struct TagDto {
    tag_name: String,
    count: i64,
}
#[derive(Serialize)]
struct MonthlyDto {
    note_count: i64,
    total_words: i64,
    max_daily_words: i64,
    active_days: i64,
    tag_stats: Vec<TagDto>,
}
#[derive(Deserialize)]
struct MonthQuery {
    month: String,
}
#[derive(Deserialize)]
struct FontQuery {
    category: Option<String>,
}
#[derive(Deserialize)]
struct DataQuery {
    name: String,
}
#[derive(Serialize)]
struct FontDto {
    id: i64,
    name: String,
    display_name: String,
    url: Option<String>,
    is_local: bool,
    is_system: bool,
    weights: Vec<i32>,
    category: String,
    sort_order: i32,
    created_at_millis: i64,
    updated_at_millis: i64,
}
async fn daily(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Vec<DailyDto>>, ApiError> {
    Ok(Json(
        service(&s)?
            .daily(authenticated_account_id(&c)?)
            .await?
            .into_iter()
            .map(|d| DailyDto {
                date: d.date,
                count: d.count,
            })
            .collect(),
    ))
}
async fn monthly(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Query(q): Query<MonthQuery>,
) -> Result<Json<MonthlyDto>, ApiError> {
    let d = service(&s)?
        .monthly(authenticated_account_id(&c)?, &q.month)
        .await?;
    Ok(Json(MonthlyDto {
        note_count: d.note_count,
        total_words: d.total_words,
        max_daily_words: d.max_daily_words,
        active_days: d.active_days,
        tag_stats: d
            .tag_stats
            .into_iter()
            .map(|t| TagDto {
                tag_name: t.tag_name,
                count: t.count,
            })
            .collect(),
    }))
}
async fn fonts(
    State(s): State<AppState>,
    Query(q): Query<FontQuery>,
) -> Result<Json<Vec<FontDto>>, ApiError> {
    Ok(Json(
        service(&s)?
            .fonts(q.category.as_deref())
            .await?
            .into_iter()
            .map(|f| FontDto {
                id: f.id,
                name: f.name,
                display_name: f.display_name,
                url: f.url,
                is_local: f.is_local,
                is_system: f.is_system,
                weights: f.weights,
                category: f.category,
                sort_order: f.sort_order,
                created_at_millis: f.created_at_millis,
                updated_at_millis: f.updated_at_millis,
            })
            .collect(),
    ))
}
async fn font_data(
    State(s): State<AppState>,
    Query(q): Query<DataQuery>,
) -> Result<Response<Body>, ApiError> {
    let bytes = service(&s)?
        .font_data(&q.name)
        .await?
        .ok_or_else(|| AppError::NotFound("font data not found".into()))?;
    let mime = match bytes.get(..4) {
        Some(b"wOF2") => "font/woff2",
        Some(b"wOFF") => "font/woff",
        Some(b"OTTO") => "font/otf",
        Some(b"\0\x01\0\0" | b"true") => "font/ttf",
        _ => return Err(AppError::InvalidInput("unsupported font signature".into()).into()),
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "public, max-age=300")
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from(bytes))
        .map_err(|e| AppError::Internal(e.to_string()).into())
}
