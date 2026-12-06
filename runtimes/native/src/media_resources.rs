use crate::{ApiError, AppState, authenticated_account_id};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use blinko_contract::public_shares::PublicShareAccessRequest;
use blinko_core::RequestContext;
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy)]
pub struct AuthenticatedVersion(pub i64);
#[derive(Deserialize)]
pub struct MediaGrantRequest {
    pub public_share_access: Option<PublicShareAccessRequest>,
}
#[derive(Serialize)]
pub struct MediaGrantResponse {
    pub url: String,
    pub expires_at_millis: u64,
}
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/resources/{id}/media-grants", post(issue))
        .route("/api/v2/resources/media-grants", post(issue_by_path))
        .route("/api/v2/media/{grant}", get(read))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                response.headers_mut().insert(
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                );
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                response
            },
        ))
}
#[derive(Deserialize)]
pub struct PathMediaGrantRequest {
    pub path: String,
    pub public_share_access: Option<PublicShareAccessRequest>,
}
async fn issue_by_path(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    version: Option<Extension<AuthenticatedVersion>>,
    Json(r): Json<PathMediaGrantRequest>,
) -> Result<Json<MediaGrantResponse>, ApiError> {
    let account = if let Some(a) = &r.public_share_access {
        s.shares
            .public_session_access(&a.share_key, a.ticket.as_deref().unwrap_or_default(), None)
            .await?
            .0
    } else {
        authenticated_account_id(&c)?
    };
    let metadata = s
        .attachments
        .readable_metadata_by_path(account, &r.path)
        .await?;
    issue(
        State(s),
        Extension(c),
        Path(metadata.id),
        version,
        Json(MediaGrantRequest {
            public_share_access: r.public_share_access,
        }),
    )
    .await
}
async fn issue(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    version: Option<Extension<AuthenticatedVersion>>,
    Json(r): Json<MediaGrantRequest>,
) -> Result<Json<MediaGrantResponse>, ApiError> {
    let owner = if let Some(access) = &r.public_share_access {
        s.shares
            .public_session_access(
                &access.share_key,
                access.ticket.as_deref().unwrap_or_default(),
                Some(id),
            )
            .await?
            .0
    } else {
        authenticated_account_id(&c)?
    };
    let attachment = s.attachments.readable_metadata(owner, id).await?;
    if !(attachment.attachment_type.starts_with("audio/")
        || attachment.attachment_type.starts_with("video/"))
    {
        return Err(blinko_core::AppError::InvalidInput(
            "Playback grants require audio or video attachments".into(),
        )
        .into());
    }
    let token = if let Some(access) = r.public_share_access.as_ref() {
        blinko_infra::media::issue(
            s.postgres()?,
            id,
            owner,
            Some((
                access.share_key.as_str(),
                access.ticket.as_deref().unwrap_or_default(),
            )),
        )
        .await?
    } else {
        let version = version.ok_or_else(|| {
            blinko_core::AppError::Forbidden("Authenticated version required".into())
        })?;
        blinko_infra::media::issue_authenticated(s.postgres()?, id, owner, version.0.0).await?
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    Ok(Json(MediaGrantResponse {
        url: format!("/api/v2/media/{token}"),
        expires_at_millis: now + 300_000,
    }))
}
async fn read(
    State(s): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let grant = blinko_infra::media::lookup(s.postgres()?, &token).await?;
    if let (Some(key), Some(ticket)) = (&grant.share_key, &grant.share_ticket) {
        s.shares
            .public_session_access(key, ticket, Some(grant.attachment_id))
            .await?;
    }
    let a = s
        .attachments
        .readable_metadata(grant.account_id, grant.attachment_id)
        .await?;
    if !(a.attachment_type.starts_with("audio/") || a.attachment_type.starts_with("video/")) {
        return Err(blinko_core::AppError::Forbidden(
            "Attachment is no longer playable media".into(),
        )
        .into());
    }
    let total: u64 = a
        .size
        .parse()
        .map_err(|_| ApiError::BadRequest("invalid resource size".into()))?;
    let range = match parse_media_range(headers.get(header::RANGE), total) {
        Ok(r) => r,
        Err(()) => {
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            r.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total}")).unwrap(),
            );
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            return Ok(r);
        }
    };
    let (a, o) = s
        .attachments
        .content_range(grant.account_id, grant.attachment_id, range)
        .await?;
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
    if let Ok(mime) = HeaderValue::from_str(&a.attachment_type) {
        r.headers_mut().insert(header::CONTENT_TYPE, mime);
    }
    r.headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(r)
}

pub(crate) fn parse_media_range(
    value: Option<&HeaderValue>,
    total: u64,
) -> Result<Option<blinko_core::ports::storage::StorageRange>, ()> {
    if let Some(suffix) = value
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes=-"))
    {
        let size = suffix.parse::<u64>().map_err(|_| ())?;
        if size == 0 || total == 0 {
            return Err(());
        }
        return Ok(Some(blinko_core::ports::storage::StorageRange {
            start: total.saturating_sub(size),
            end_inclusive: total - 1,
        }));
    }
    crate::legacy_facade::parse_range_header(value, total)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn media_ranges() {
        assert_eq!(
            parse_media_range(Some(&HeaderValue::from_static("bytes=-3")), 10)
                .unwrap()
                .unwrap()
                .start,
            7
        );
        assert!(parse_media_range(Some(&HeaderValue::from_static("bytes=0-1,4-5")), 10).is_err());
        assert!(parse_media_range(Some(&HeaderValue::from_static("bytes=-0")), 10).is_err());
    }
}
