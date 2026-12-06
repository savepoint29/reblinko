//! End-to-end HTTP regression for Blinko 1.8.9 active-content response headers
//! and private cache isolation across native, legacy, and public-share file endpoints.
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, Bytes},
    http::{Method, Request, StatusCode, header},
};
use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
    domain::attachment::AttachmentUpload,
    ports::storage::StorageStream,
};
use blinko_infra::{
    auth::{LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier},
    config::AppConfig,
    storage::LocalStorage,
};
use blinko_native::{AppServices, AppState, build_router, runtime_database::RuntimeDatabase};
use futures_util::stream;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Fixture {
    app: Router,
    token: String,
    dir: std::path::PathBuf,
    attachments: Arc<AttachmentService>,
    notes: Arc<NoteService>,
    shares: Arc<ShareService>,
    account_id: i64,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn setup() -> Fixture {
    let dir = std::env::temp_dir().join(format!("blinko-sec-headers-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let storage_root = dir.join("files");

    let mut config = AppConfig::for_test(format!("sqlite:{}", db_path.display()));
    config.storage_root = storage_root.to_string_lossy().into_owned();

    let database = RuntimeDatabase::connect(&config).await.unwrap();
    database.prepare_schema(true).await.unwrap();
    let repos = database.repositories().await.unwrap();
    let jwt_secret = database.jwt_secret().await.unwrap();

    let storage = Arc::new(LocalStorage::new(&storage_root, 10 * 1024 * 1024));
    let auth = Arc::new(AuthService::new(
        repos.accounts,
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new(jwt_secret)),
    ));
    let attachments = Arc::new(AttachmentService::new(repos.attachments, storage));
    let setup_service = Arc::new(SetupService::new(
        repos.setup,
        Arc::new(LegacyPasswordHasher),
    ));
    let comments = Arc::new(CommentService::new(repos.comments));
    let notes = Arc::new(NoteService::new(repos.notes));
    let references = Arc::new(ReferenceService::new(repos.references));
    let shares = Arc::new(ShareService::new(repos.shares));
    let tags = Arc::new(TagService::new(repos.tags).with_notes(notes.clone()));

    setup_service
        .initialize_first_admin("owner", "strong-pass-123")
        .await
        .unwrap();
    let login = auth
        .login_session("owner", "strong-pass-123")
        .await
        .unwrap();

    let state = AppState::new(
        database,
        PlatformCapabilities::native(),
        "blinko-test",
        AppServices::new(
            auth,
            attachments.clone(),
            comments,
            notes.clone(),
            references,
            shares.clone(),
            tags,
        ),
        setup_service,
    );
    Fixture {
        app: build_router(state),
        token: login.token,
        dir,
        attachments,
        notes,
        shares,
        account_id: login.account.id,
    }
}

async fn upload_bytes(
    fx: &Fixture,
    name: &str,
    mime: &str,
    body: &'static [u8],
    note_id: Option<i64>,
) -> blinko_core::domain::attachment::Attachment {
    let stream: StorageStream = Box::pin(stream::once(async move { Ok(Bytes::from_static(body)) }));
    fx.attachments
        .upload(
            fx.account_id,
            &AttachmentUpload {
                name: name.into(),
                attachment_type: mime.into(),
                note_id,
                expected_size: Some(body.len() as u64),
                metadata: None,
            },
            stream,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn active_and_safe_attachments_enforce_security_and_private_cache_headers() {
    let fx = setup().await;
    let note = fx
        .notes
        .create(
            fx.account_id,
            &blinko_core::domain::note::NewNote {
                content: "shared note".into(),
                note_type: 0,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let html = upload_bytes(
        &fx,
        "xss.html",
        "text/html; charset=utf-8",
        b"<script>alert(1)</script>",
        Some(note.id),
    )
    .await;
    let svg = upload_bytes(
        &fx,
        "icon.svg",
        "application/octet-stream",
        b"<svg onload=alert(1)></svg>",
        Some(note.id),
    )
    .await;
    let png = upload_bytes(&fx, "photo.png", "image/png", b"\x89PNG\r\n\x1a\n", None).await;

    // 1. Native GET /api/v2/resources/{id}/content
    for (att, expect_disposition) in [
        (&html, "attachment;"),
        (&svg, "attachment;"),
        (&png, "inline;"),
    ] {
        let resp = fx
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v2/resources/{}/content", att.id))
                    .header(header::AUTHORIZATION, format!("Bearer {}", fx.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(resp.headers()[header::CONTENT_SECURITY_POLICY], "sandbox");
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(resp.headers()[header::VARY], "Authorization");
        assert!(
            resp.headers()[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with(expect_disposition),
            "unexpected disposition for {} on /api/v2/resources/{{id}}/content",
            att.name
        );
    }

    // 2. Native GET /api/v2/resources/content?path=...
    for (att, expect_disposition) in [(&html, "attachment;"), (&png, "inline;")] {
        let encoded_path: String = att.path.bytes().map(|b| format!("%{b:02X}")).collect();
        let resp = fx
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v2/resources/content?path={encoded_path}"))
                    .header(header::AUTHORIZATION, format!("Bearer {}", fx.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(resp.headers()[header::CONTENT_SECURITY_POLICY], "sandbox");
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(resp.headers()[header::VARY], "Authorization");
        assert!(
            resp.headers()[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with(expect_disposition)
        );
    }

    // 3. Legacy GET /api/file/{*path} must NOT emit public cache headers and must isolate active files
    for (att, expect_attachment) in [(&html, true), (&svg, true), (&png, false)] {
        let resp = fx
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&att.path)
                    .header(header::AUTHORIZATION, format!("Bearer {}", fx.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(resp.headers()[header::VARY], "Authorization");
        assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(resp.headers()[header::CONTENT_SECURITY_POLICY], "sandbox");
        let etag = resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if expect_attachment {
            assert!(
                resp.headers()
                    .get(header::CONTENT_DISPOSITION)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("attachment;")),
                "legacy /api/file must force attachment for {}",
                att.name
            );
            if let Some(etag) = etag {
                let revalidated = fx
                    .app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .uri(&att.path)
                            .header(header::AUTHORIZATION, format!("Bearer {}", fx.token))
                            .header(header::IF_NONE_MATCH, etag)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
                assert_eq!(
                    revalidated.headers()[header::X_CONTENT_TYPE_OPTIONS],
                    "nosniff"
                );
                assert_eq!(
                    revalidated.headers()[header::CONTENT_SECURITY_POLICY],
                    "sandbox"
                );
                assert_eq!(
                    revalidated.headers()[header::CACHE_CONTROL],
                    "private, no-cache"
                );
                assert!(
                    revalidated
                        .headers()
                        .get(header::CONTENT_DISPOSITION)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.starts_with("attachment;")),
                    "304 Not Modified on legacy /api/file must retain Content-Disposition: attachment for {}",
                    att.name
                );
            }
        } else {
            assert!(resp.headers().get(header::CONTENT_DISPOSITION).is_none());
        }
    }

    // 4. Public share POST /api/v2/public-shares/resources/{id}/content
    let shared = fx
        .shares
        .share_note(
            fx.account_id,
            note.id,
            &blinko_core::domain::share::ShareNoteRequest {
                is_cancel: false,
                password: None,
                expire_at: None,
            },
        )
        .await
        .unwrap();
    let share_key = shared.share_encrypted_url.unwrap();
    let ticket = fx
        .shares
        .public_admit(&share_key, None, None)
        .await
        .unwrap();
    let resp = fx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!(
                    "/api/v2/public-shares/resources/{}/content",
                    html.id
                ))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({ "share_key": share_key, "ticket": ticket }))
                        .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(resp.headers()[header::CONTENT_SECURITY_POLICY], "sandbox");
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "private, no-store");
    assert!(
        resp.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
    let _ = Value::Null;
}
