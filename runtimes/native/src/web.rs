use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use axum::{
    body::Body,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

#[cfg(feature = "embedded-web")]
use rust_embed::RustEmbed;

#[cfg(feature = "embedded-web")]
#[derive(RustEmbed)]
#[folder = "../../web/dist/"]
struct EmbeddedWeb;

#[derive(Clone, Debug)]
pub enum WebAssets {
    Disabled,
    Directory(Arc<PathBuf>),
    #[cfg(feature = "embedded-web")]
    Embedded,
}

impl WebAssets {
    #[must_use]
    pub fn from_env() -> Self {
        if let Some(path) = std::env::var_os("BLINKO_WEB_DIR").filter(|value| !value.is_empty()) {
            return Self::Directory(Arc::new(PathBuf::from(path)));
        }

        #[cfg(feature = "embedded-web")]
        {
            Self::Embedded
        }

        #[cfg(not(feature = "embedded-web"))]
        {
            Self::Disabled
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::Disabled => "disabled".to_owned(),
            Self::Directory(path) => format!("directory:{}", path.display()),
            #[cfg(feature = "embedded-web")]
            Self::Embedded => "embedded".to_owned(),
        }
    }

    pub async fn serve(&self, uri: Uri) -> Response {
        self.serve_path(uri.path()).await
    }

    async fn serve_path(&self, path: &str) -> Response {
        if is_reserved_backend_path(path) {
            return StatusCode::NOT_FOUND.into_response();
        }

        match self {
            Self::Disabled => StatusCode::NOT_FOUND.into_response(),
            Self::Directory(root) => serve_directory(root, path).await,
            #[cfg(feature = "embedded-web")]
            Self::Embedded => serve_embedded(path),
        }
    }
}

fn is_reserved_backend_path(path: &str) -> bool {
    matches!(path, "/healthz" | "/readyz" | "/api" | "/v1")
        || path.starts_with("/api/")
        || path.starts_with("/v1/")
}

fn safe_relative_path(path: &str) -> Option<&Path> {
    let relative = path.trim_start_matches('/');
    let candidate = Path::new(relative);

    if candidate.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) || relative.contains('\\')
        || relative.contains('\0')
    {
        return None;
    }

    Some(candidate)
}

async fn serve_directory(root: &Path, request_path: &str) -> Response {
    let Some(relative) = safe_relative_path(request_path) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    if !relative.as_os_str().is_empty() {
        let requested = root.join(relative);
        if requested.is_file()
            && let Ok(bytes) = tokio::fs::read(&requested).await
        {
            return asset_response(relative, bytes, false);
        }
    }

    match tokio::fs::read(root.join("index.html")).await {
        Ok(bytes) => asset_response(Path::new("index.html"), bytes, true),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(feature = "embedded-web")]
fn serve_embedded(request_path: &str) -> Response {
    let Some(relative) = safe_relative_path(request_path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let relative_string = relative.to_string_lossy();

    if !relative_string.is_empty()
        && let Some(file) = EmbeddedWeb::get(relative_string.as_ref())
    {
        return asset_response(relative, file.data.into_owned(), false);
    }

    match EmbeddedWeb::get("index.html") {
        Some(file) => asset_response(Path::new("index.html"), file.data.into_owned(), true),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn asset_response(path: &Path, bytes: Vec<u8>, spa_fallback: bool) -> Response {
    let content_type = mime_guess::from_path(path)
        .first_or_octet_stream()
        .essence_str()
        .to_owned();
    let cache_control = if spa_fallback || path == Path::new("index.html") {
        "no-cache"
    } else if path.starts_with("assets") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .body(Body::from(bytes))
        .expect("static web response headers are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn directory_mode_serves_assets_and_spa_fallback_without_hijacking_api() {
        let root = std::env::temp_dir().join(format!("blinko-web-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(root.join("assets"))
            .await
            .expect("create web test directory");
        tokio::fs::write(root.join("index.html"), b"<html>Blinko</html>")
            .await
            .expect("write index");
        tokio::fs::write(root.join("assets/app.js"), b"console.log('blinko')")
            .await
            .expect("write asset");

        let assets = WebAssets::Directory(Arc::new(root.clone()));

        let root_response = assets.serve("/".parse::<Uri>().expect("root uri")).await;
        assert_eq!(root_response.status(), StatusCode::OK);
        assert_eq!(root_response.headers()[header::CACHE_CONTROL], "no-cache");

        let asset_response = assets
            .serve("/assets/app.js".parse::<Uri>().expect("asset uri"))
            .await;
        assert_eq!(asset_response.status(), StatusCode::OK);
        assert_eq!(
            asset_response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );

        let spa_response = assets
            .serve("/share/example".parse::<Uri>().expect("spa uri"))
            .await;
        assert_eq!(spa_response.status(), StatusCode::OK);
        assert_eq!(spa_response.headers()[header::CACHE_CONTROL], "no-cache");

        let api_response = assets
            .serve("/api/does-not-exist".parse::<Uri>().expect("api uri"))
            .await;
        assert_eq!(api_response.status(), StatusCode::NOT_FOUND);

        tokio::fs::remove_dir_all(root)
            .await
            .expect("remove web test directory");
    }
}
