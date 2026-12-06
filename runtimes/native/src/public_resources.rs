use crate::{ApiError, AppState, authenticated_account_id};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::get,
};
use blinko_core::RequestContext;
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    enabled: bool,
}
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v2/resources/{id}/public-delivery",
            get(status).put(set),
        )
        .route("/api/v2/public-resources/{id}/content", get(read))
        .layer(axum::middleware::map_response(
            |mut r: Response| async move {
                r.headers_mut()
                    .entry(header::CACHE_CONTROL)
                    .or_insert(HeaderValue::from_static("no-store"));
                r.headers_mut().insert(
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                );
                r.headers_mut().insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("sandbox"),
                );
                r
            },
        ))
}
async fn status(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<blinko_infra::public_delivery::Delivery>, ApiError> {
    Ok(Json(
        blinko_infra::public_delivery::status(s.postgres()?, authenticated_account_id(&c)?, id)
            .await?,
    ))
}
async fn set(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(p): Json<Publication>,
) -> Result<Json<blinko_infra::public_delivery::Delivery>, ApiError> {
    Ok(Json(
        blinko_infra::public_delivery::set(
            s.postgres()?,
            authenticated_account_id(&c)?,
            id,
            p.enabled,
        )
        .await?,
    ))
}
async fn read(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let owner = blinko_infra::public_delivery::public_owner(s.postgres()?, id).await?;
    let a = s.attachments.readable_metadata(owner, id).await?;
    let total = a
        .size
        .parse::<u64>()
        .map_err(|_| ApiError::BadRequest("invalid resource size".into()))?;
    let range = match crate::media_resources::parse_media_range(headers.get(header::RANGE), total) {
        Ok(r) => r,
        Err(()) => {
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            r.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total}")).unwrap(),
            );
            return Ok(r);
        }
    };
    let (a, o) = s.attachments.content_range(owner, id, range).await?;
    let mut r = Response::new(Body::from_stream(o.body));
    if let Some(range) = range {
        *r.status_mut() = StatusCode::PARTIAL_CONTENT;
        r.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!(
                "bytes {}-{}/{total}",
                range.start, range.end_inclusive
            ))
            .unwrap(),
        );
    }
    let size = range.map_or(o.metadata.size, |r| r.end_inclusive - r.start + 1);
    r.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&size.to_string()).unwrap(),
    );
    r.headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(mime) = HeaderValue::from_str(&a.attachment_type) {
        r.headers_mut().insert(header::CONTENT_TYPE, mime);
    }
    r.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        crate::resources::safe_content_disposition(&a.name, &a.attachment_type, false),
    );
    // Revalidation is mandatory on each request, including CDN hits. No stale-if-error.
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=0, no-cache, must-revalidate"),
    );
    Ok(r)
}
