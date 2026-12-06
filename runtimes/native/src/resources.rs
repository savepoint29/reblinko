use crate::{ApiError, AppState, attachment_response, authenticated_account_id};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    routing::post,
};
use blinko_core::RequestContext;
use serde::{Deserialize, Serialize};
#[derive(Deserialize)]
struct FolderRequest {
    name: String,
    parent: Option<String>,
}
#[derive(Serialize)]
struct FolderResponse {
    path: String,
    name: String,
}
#[derive(Deserialize)]
struct RenameRequest {
    name: String,
}
#[derive(Deserialize)]
struct RenameFolderRequest {
    old_prefix: String,
    new_prefix: String,
}
#[derive(Deserialize)]
struct MoveRequest {
    ids: Vec<i64>,
    target_folder: String,
}
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v2/resources/resolve",
            axum::routing::get(resolve_metadata),
        )
        .route("/api/v2/resources/content", axum::routing::get(content))
        .route("/api/v2/resources/batch-delete", post(delete_many))
        .route("/api/v2/resources/folders/delete", post(delete_folder))
        .route("/api/v2/resources/folders", post(folder))
        .route("/api/v2/resources/{id}/name", axum::routing::put(rename))
        .route(
            "/api/v2/resources/folders/name",
            axum::routing::put(rename_folder),
        )
        .route("/api/v2/resources/move", post(move_files))
}
async fn folder(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<FolderRequest>,
) -> Result<Json<FolderResponse>, ApiError> {
    let (name, path) = s
        .attachments
        .create_folder(authenticated_account_id(&c)?, &i.name, i.parent.as_deref())
        .await?;
    Ok(Json(FolderResponse { path, name }))
}
async fn rename(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(i): Json<RenameRequest>,
) -> Result<Json<blinko_contract::api::AttachmentResponse>, ApiError> {
    Ok(Json(attachment_response(
        s.attachments
            .rename_file(authenticated_account_id(&c)?, id, &i.name)
            .await?,
    )))
}
async fn rename_folder(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<RenameFolderRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.attachments
        .rename_folder(authenticated_account_id(&c)?, &i.old_prefix, &i.new_prefix)
        .await?;
    Ok(Json(serde_json::json!({"ok":true})))
}
async fn move_files(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<MoveRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if i.ids.is_empty() || i.ids.len() > 100 {
        return Err(blinko_core::AppError::InvalidInput("select 1–100 resources".into()).into());
    }
    s.attachments
        .move_files(authenticated_account_id(&c)?, &i.ids, &i.target_folder)
        .await?;
    Ok(Json(serde_json::json!({"ok":true})))
}

#[derive(Deserialize)]
struct ResourcePath {
    path: String,
}
#[derive(Deserialize)]
struct ResourceIds {
    ids: Vec<i64>,
}
#[derive(Deserialize)]
struct FolderPrefix {
    prefix: String,
}
async fn content(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Query(i): Query<ResourcePath>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let (a, object) = s
        .attachments
        .content_by_path(authenticated_account_id(&c)?, &i.path)
        .await?;
    let size = object.metadata.size;
    // Stable per (path, mtime, size). Without it every attachment is re-fetched
    // from remote storage on each page load, because API responses default to
    // `no-store`.
    let etag = format!(
        "\"{:x}-{:x}\"",
        object.metadata.modified_at_millis.unwrap_or_default(),
        size
    );
    let revalidated = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        == Some(etag.as_str());

    let mut res = if revalidated {
        let mut res = axum::response::Response::new(axum::body::Body::empty());
        *res.status_mut() = axum::http::StatusCode::NOT_MODIFIED;
        res
    } else {
        let mut res = axum::response::Response::new(axum::body::Body::from_stream(object.body));
        res.headers_mut().insert(
            axum::http::header::CONTENT_LENGTH,
            axum::http::HeaderValue::from_str(&size.to_string())
                .map_err(|e| ApiError::BadRequest(e.to_string()))?,
        );
        if let Ok(v) = axum::http::HeaderValue::from_str(&a.attachment_type) {
            res.headers_mut()
                .insert(axum::http::header::CONTENT_TYPE, v);
        }
        res
    };
    apply_attachment_security_headers(res.headers_mut(), &a.name, &a.attachment_type, false);
    if let Ok(value) = axum::http::HeaderValue::from_str(&etag) {
        res.headers_mut().insert(axum::http::header::ETAG, value);
    }
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    // A private browser cache is shared across accounts in the same profile.
    // Revalidate permissions on every use and separate Bearer identities.
    res.headers_mut().insert(
        axum::http::header::VARY,
        axum::http::HeaderValue::from_static("Authorization"),
    );
    Ok(res)
}
async fn delete_many(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<ResourceIds>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if i.ids.is_empty() || i.ids.len() > 100 || i.ids.iter().any(|i| *i <= 0) {
        return Err(blinko_core::AppError::InvalidInput("select 1–100 resources".into()).into());
    }
    let count = s
        .attachments
        .delete_many_metadata(authenticated_account_id(&c)?, &i.ids)
        .await?;
    Ok(Json(serde_json::json!({"count":count})))
}
async fn delete_folder(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<FolderPrefix>,
) -> Result<Json<serde_json::Value>, ApiError> {
    s.attachments
        .delete_folder(authenticated_account_id(&c)?, &i.prefix)
        .await?;
    Ok(Json(serde_json::json!({"ok":true})))
}

/// Returns true for MIME types or extensions that browsers can execute as active
/// documents/scripts under the application origin (aligned with Blinko 1.8.9).
pub(crate) fn is_active_content(name: &str, content_type: &str) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(
        mime.as_str(),
        "text/html"
            | "application/xhtml+xml"
            | "image/svg+xml"
            | "application/xml"
            | "text/xml"
            | "application/javascript"
            | "text/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "application/x-javascript"
            | "message/rfc822"
            | "multipart/related"
            | "application/x-shockwave-flash"
    ) || mime.ends_with("+xml")
    {
        return true;
    }

    let basename = name.rsplit(['/', '\\']).next().unwrap_or(name);
    if let Some((_, ext)) = basename.rsplit_once('.') {
        let ext = ext.trim().to_ascii_lowercase();
        if matches!(
            ext.as_str(),
            "html"
                | "htm"
                | "xhtml"
                | "xht"
                | "shtml"
                | "svg"
                | "svgz"
                | "xml"
                | "xsl"
                | "xslt"
                | "js"
                | "mjs"
                | "cjs"
                | "swf"
                | "mht"
                | "mhtml"
        ) {
            return true;
        }
    }
    false
}

/// RFC5987 permits exact Unicode names without header injection or lossy ASCII.
/// Active content types are always forced to `attachment` so they never execute inline.
pub(crate) fn safe_content_disposition(
    name: &str,
    content_type: &str,
    force_attachment: bool,
) -> axum::http::HeaderValue {
    let encoded = name
        .bytes()
        .map(|b| format!("%{b:02X}"))
        .collect::<String>();
    let disposition = if force_attachment || is_active_content(name, content_type) {
        "attachment"
    } else {
        "inline"
    };
    axum::http::HeaderValue::from_str(&format!("{disposition}; filename*=UTF-8''{encoded}"))
        .expect("percent-encoded filename is an ASCII header")
}

pub(crate) fn apply_attachment_security_headers(
    headers: &mut axum::http::HeaderMap,
    name: &str,
    content_type: &str,
    force_attachment: bool,
) {
    headers.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        axum::http::HeaderValue::from_static("sandbox"),
    );
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        safe_content_disposition(name, content_type, force_attachment),
    );
}

async fn resolve_metadata(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Query(i): Query<ResourcePath>,
) -> Result<Json<blinko_contract::api::AttachmentResponse>, ApiError> {
    Ok(Json(attachment_response(
        s.attachments
            .readable_metadata_by_path(authenticated_account_id(&c)?, &i.path)
            .await?,
    )))
}

#[cfg(test)]
mod security_header_tests {
    use super::*;

    #[test]
    fn active_content_forces_attachment_and_sandbox_headers() {
        for (name, mime) in [
            ("poc.html", "text/html; charset=utf-8"),
            ("vector.svg", "image/svg+xml"),
            ("doc.xhtml", "application/xhtml+xml"),
            ("feed.xml", "application/xml"),
            ("script.js", "text/javascript"),
            ("disguised.svg", "application/octet-stream"),
            ("disguised.HTM", "text/plain"),
            ("custom.atom", "application/atom+xml"),
        ] {
            assert!(
                is_active_content(name, mime),
                "{name} ({mime}) must be active"
            );
            let mut headers = axum::http::HeaderMap::new();
            apply_attachment_security_headers(&mut headers, name, mime, false);
            assert_eq!(
                headers[axum::http::header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(
                headers[axum::http::header::CONTENT_SECURITY_POLICY],
                "sandbox"
            );
            assert!(
                headers[axum::http::header::CONTENT_DISPOSITION]
                    .to_str()
                    .unwrap()
                    .starts_with("attachment; filename*=UTF-8''"),
                "{name} ({mime}) must force attachment disposition"
            );
        }
    }

    #[test]
    fn safe_content_stays_inline_with_nosniff_and_sandbox() {
        for (name, mime) in [
            ("photo.png", "image/png"),
            ("notes.txt", "text/plain; charset=utf-8"),
            ("report.pdf", "application/pdf"),
        ] {
            assert!(
                !is_active_content(name, mime),
                "{name} ({mime}) must be safe"
            );
            let mut headers = axum::http::HeaderMap::new();
            apply_attachment_security_headers(&mut headers, name, mime, false);
            assert_eq!(
                headers[axum::http::header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(
                headers[axum::http::header::CONTENT_SECURITY_POLICY],
                "sandbox"
            );
            assert!(
                headers[axum::http::header::CONTENT_DISPOSITION]
                    .to_str()
                    .unwrap()
                    .starts_with("inline; filename*=UTF-8''")
            );
        }
    }
}
