//! End-to-end HTTP integration tests for Blinko 1.8.9-aligned 2FA (TOTP)
//! across both SQLite (always executed) and PostgreSQL (`#[ignore]`, isolated DB).
//!
//! Covers: setup -> enable (requires local password + valid TOTP, bumps authVersion,
//! invalidates old session, rejects duplicate enable with 409 Conflict) -> OAuth-only
//! accounts rejected with 403 Forbidden -> login issues 5-min/5-attempt challenge ->
//! wrong codes exhaust challenge -> fresh challenge verifies once -> consumed challenge
//! AND cross-challenge TOTP step replay rejected -> verified session accesses protected
//! endpoints -> legacy /api/auth/login + /api/auth/verify-2fa -> peer-IP rate limit
//! ignores spoofed X-Forwarded-For and isolates distinct peers -> disable clears 2FA.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
    domain::{
        account::Account,
        totp::{decode_base32_secret, totp_at},
    },
};
use blinko_infra::{
    auth::{LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier},
    config::AppConfig,
    storage::LocalStorage,
    two_factor::begin_setup,
};
use blinko_native::{
    AppServices, AppState, build_router, database_handle::DatabaseHandle,
    runtime_database::RuntimeDatabase,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PASS: &str = "strong-2fa-pass-123";

async fn build_app(
    database_url: String,
    storage_root: std::path::PathBuf,
) -> (Router, RuntimeDatabase, Arc<AuthService>) {
    let mut config = AppConfig::for_test(database_url);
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

    let state = AppState::new(
        database.clone(),
        PlatformCapabilities::native(),
        "blinko-2fa-test",
        AppServices::new(
            auth.clone(),
            attachments,
            comments,
            notes,
            references,
            shares,
            tags,
        ),
        setup_service,
    );
    (build_router(state), database, auth)
}

async fn json_req(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    peer_ip: Option<IpAddr>,
    forwarded_for: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(xff) = forwarded_for {
        builder = builder.header("x-forwarded-for", xff);
    }
    if let Some(ip) = peer_ip {
        builder = builder.extension(ConnectInfo(SocketAddr::new(ip, 40000)));
    }
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

async fn stable_window_now() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let rem = now % 30;
    if rem >= 27 {
        tokio::time::sleep(Duration::from_secs(30 - rem + 1)).await;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn code_at(secret_b32: &str, unix_seconds: u64) -> String {
    let secret = decode_base32_secret(secret_b32).unwrap();
    totp_at(&secret, unix_seconds)
}

async fn insert_oauth_only_account(database: &RuntimeDatabase) -> Account {
    match database.handle() {
        DatabaseHandle::Postgres(pool) => {
            let id: i32 = sqlx::query_scalar(
                r#"INSERT INTO "accounts"("name", "nickname", "password", "role", "loginType") VALUES('oauth-bob', 'Bob', '!oauth-only', 'user', 'oauth') RETURNING "id""#,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            Account {
                id: i64::from(id),
                auth_version: 0,
                name: "oauth-bob".into(),
                nickname: "Bob".into(),
                password_hash: "!oauth-only".into(),
                image: String::new(),
                api_token: String::new(),
                role: "user".into(),
                login_type: "oauth".into(),
            }
        }
        DatabaseHandle::Sqlite(pool) => {
            let id: i64 = sqlx::query_scalar(
                r#"INSERT INTO accounts(name, nickname, password, role, "loginType") VALUES('oauth-bob', 'Bob', '!oauth-only', 'user', 'oauth') RETURNING id"#,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            Account {
                id,
                auth_version: 0,
                name: "oauth-bob".into(),
                nickname: "Bob".into(),
                password_hash: "!oauth-only".into(),
                image: String::new(),
                api_token: String::new(),
                role: "user".into(),
                login_type: "oauth".into(),
            }
        }
    }
}

async fn exercise_full_2fa_flow(app: &Router, database: &RuntimeDatabase, auth: &Arc<AuthService>) {
    // 1. Setup first admin and get initial pre-2FA session token
    let (st, init) = json_req(
        app,
        Method::POST,
        "/api/v2/setup/initialize",
        None,
        None,
        None,
        Some(json!({ "name": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pre_2fa_token = init["token"].as_str().unwrap().to_owned();

    // 1b. OAuth-only account without a local password is blocked from 2FA setup and enable
    let oauth_account = insert_oauth_only_account(database).await;
    let oauth_token = auth
        .issue_session_for_account(&oauth_account)
        .unwrap()
        .token;
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/setup",
        Some(&oauth_token),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let oauth_setup = begin_setup("oauth-bob");
    let oauth_code = code_at(
        &oauth_setup.secret,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    );
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/enable",
        Some(&oauth_token),
        None,
        None,
        Some(json!({ "secret": oauth_setup.secret, "code": oauth_code })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, oauth_status) = json_req(
        app,
        Method::GET,
        "/api/v2/auth/2fa/status",
        Some(&oauth_token),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(oauth_status["enabled"], false);

    // 2. Status starts disabled; setup generates secret + otpauth URL
    let (st, status) = json_req(
        app,
        Method::GET,
        "/api/v2/auth/2fa/status",
        Some(&pre_2fa_token),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status["enabled"], false);

    let (st, setup) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/setup",
        Some(&pre_2fa_token),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let secret = setup["secret"].as_str().unwrap().to_owned();
    assert!(
        setup["otpauth_url"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/Blinko:alice?")
    );

    // Anchor inside a fresh 30-second window so [-1, 0, +1] gives 3 strictly-increasing
    // valid steps (enable -> native verify -> legacy verify) with zero sleeps.
    let now = stable_window_now().await;
    let code_prev = code_at(&secret, now - 30);
    let code_curr = code_at(&secret, now);
    let code_next = code_at(&secret, now + 30);
    let wrong = ["111111", "222222", "333333", "444444"]
        .into_iter()
        .find(|c| *c != code_prev && *c != code_curr && *c != code_next)
        .unwrap();

    // 3. Enable rejects missing/wrong password or wrong TOTP code
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/enable",
        Some(&pre_2fa_token),
        None,
        None,
        Some(json!({ "secret": secret, "code": code_prev, "current_password": "wrong" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/enable",
        Some(&pre_2fa_token),
        None,
        None,
        Some(json!({ "secret": secret, "code": wrong, "current_password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 4. Valid enable succeeds, returns verified token, and invalidates pre-2FA token
    let (st, enabled) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/enable",
        Some(&pre_2fa_token),
        None,
        None,
        Some(json!({ "secret": secret, "code": code_prev, "current_password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(enabled["enabled"], true);
    let verified_after_enable = enabled["token"].as_str().unwrap().to_owned();

    // 4b. Re-submitting enable with a different secret returns 409 Conflict and preserves original secret
    let stale_setup = begin_setup("alice");
    let stale_code = code_at(&stale_setup.secret, now);
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/enable",
        Some(&verified_after_enable),
        None,
        None,
        Some(json!({ "secret": stale_setup.secret, "code": stale_code, "current_password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/setup",
        Some(&verified_after_enable),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _) = json_req(
        app,
        Method::GET,
        "/api/v2/auth/profile",
        Some(&pre_2fa_token),
        None,
        None,
        None,
    )
    .await;
    assert!(
        matches!(st, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "pre-2FA token must be rejected after enabling 2FA, got {st}"
    );

    let (st, prof) = json_req(
        app,
        Method::GET,
        "/api/v2/auth/profile",
        Some(&verified_after_enable),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prof["user"]["name"], "alice");

    // 5. Password-only API-token login cannot bypass 2FA
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/api-token",
        None,
        None,
        None,
        Some(json!({ "name": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let peer_a = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let peer_b = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
    let peer_c = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3));

    // 6. Native login returns challenge (no session token); 5 wrong attempts exhaust it
    let (st, login_1) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/login",
        None,
        None,
        None,
        Some(json!({ "name": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(login_1["requires_two_factor"], true);
    assert_eq!(login_1["token"], "");
    let ch1 = login_1["challenge"].as_str().unwrap().to_owned();

    for _ in 0..5 {
        let (st, _) = json_req(
            app,
            Method::POST,
            "/api/v2/auth/verify-2fa",
            None,
            Some(peer_a),
            None,
            Some(json!({ "challenge": ch1, "code": wrong })),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    // 6th attempt even with valid code must fail because challenge is exhausted
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/verify-2fa",
        None,
        Some(peer_a),
        None,
        Some(json!({ "challenge": ch1, "code": code_curr })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 7. Two concurrent login challenges: code_curr verifies ch2 once, then cannot be replayed
    //    on ch2 OR on separate challenge ch2_sibling!
    let (st, login_2) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/login",
        None,
        None,
        None,
        Some(json!({ "name": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ch2 = login_2["challenge"].as_str().unwrap().to_owned();

    let (st, login_2_sibling) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/login",
        None,
        None,
        None,
        Some(json!({ "name": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ch2_sibling = login_2_sibling["challenge"].as_str().unwrap().to_owned();

    // Enrollment step (code_prev) must not be reusable for login
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/verify-2fa",
        None,
        Some(peer_b),
        None,
        Some(json!({ "challenge": ch2, "code": code_prev })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, verified) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/verify-2fa",
        None,
        Some(peer_b),
        None,
        Some(json!({ "challenge": ch2, "code": code_curr })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let session_token = verified["token"].as_str().unwrap().to_owned();
    assert!(!session_token.is_empty());

    // Replay of consumed challenge must fail
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/verify-2fa",
        None,
        Some(peer_b),
        None,
        Some(json!({ "challenge": ch2, "code": code_curr })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Reusing the exact same TOTP code on a DIFFERENT pending challenge must ALSO fail
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/verify-2fa",
        None,
        Some(peer_b),
        None,
        Some(json!({ "challenge": ch2_sibling, "code": code_curr })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Authenticated request with verified session succeeds
    let (st, prof) = json_req(
        app,
        Method::GET,
        "/api/v2/auth/profile",
        Some(&session_token),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prof["user"]["name"], "alice");

    // 8. Disable 2FA rejects replaying the login TOTP step (code_curr) and stale authVersion,
    //    then succeeds with the next strictly-greater step (code_next).
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/disable",
        Some(&session_token),
        None,
        None,
        Some(json!({ "code": code_curr, "current_password": PASS })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNAUTHORIZED,
        "TOTP code already used for login must not disable 2FA"
    );

    let alice_id = prof["user"]["id"].as_i64().unwrap();
    let stale_disable_err = match database.handle() {
        DatabaseHandle::Postgres(pool) => {
            blinko_infra::two_factor::postgres::disable(&pool, alice_id, 0, &code_next)
                .await
                .unwrap_err()
        }
        DatabaseHandle::Sqlite(pool) => {
            blinko_infra::two_factor::sqlite::disable(&pool, alice_id, 0, &code_next)
                .await
                .unwrap_err()
        }
    };
    assert!(matches!(
        stale_disable_err,
        blinko_core::AppError::Unauthorized(_)
    ));

    let (st, disabled) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/disable",
        Some(&session_token),
        None,
        None,
        Some(json!({ "code": code_next, "current_password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(disabled["enabled"], false);
    let fresh_token = disabled["token"].as_str().unwrap().to_owned();

    // Old token invalidated by authVersion bump
    let (st, _) = json_req(
        app,
        Method::GET,
        "/api/v2/auth/profile",
        Some(&session_token),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Fresh token works and subsequent login succeeds directly without challenge
    let (st, _) = json_req(
        app,
        Method::GET,
        "/api/v2/auth/profile",
        Some(&fresh_token),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, normal_login) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/login",
        None,
        None,
        None,
        Some(json!({ "name": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(normal_login.get("requires_two_factor").is_none());
    assert!(!normal_login["token"].as_str().unwrap().is_empty());

    // 9. Stale expected_auth_version is also rejected on enable (e.g. concurrent password reset)
    let setup_2 = begin_setup("alice");
    let now_2 = stable_window_now().await;
    let code2_prev = code_at(&setup_2.secret, now_2 - 30);
    let code2_curr = code_at(&setup_2.secret, now_2);
    let stale_enable_err = match database.handle() {
        DatabaseHandle::Postgres(pool) => blinko_infra::two_factor::postgres::enable(
            &pool,
            alice_id,
            1,
            &setup_2.secret,
            &code2_prev,
        )
        .await
        .unwrap_err(),
        DatabaseHandle::Sqlite(pool) => blinko_infra::two_factor::sqlite::enable(
            &pool,
            alice_id,
            1,
            &setup_2.secret,
            &code2_prev,
        )
        .await
        .unwrap_err(),
    };
    assert!(matches!(
        stale_enable_err,
        blinko_core::AppError::Unauthorized(_)
    ));

    // Re-enable 2FA and verify legacy /api/auth/login + /api/auth/verify-2fa end-to-end
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/2fa/enable",
        Some(&fresh_token),
        None,
        None,
        Some(json!({ "secret": setup_2.secret, "code": code2_prev, "current_password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, leg_login) = json_req(
        app,
        Method::POST,
        "/api/auth/login",
        None,
        None,
        None,
        Some(json!({ "username": "alice", "password": PASS })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(leg_login["requiresTwoFactor"], true);
    let leg_ch = leg_login["challenge"].as_str().unwrap().to_owned();

    let (st, leg_verified) = json_req(
        app,
        Method::POST,
        "/api/auth/verify-2fa",
        None,
        Some(peer_c),
        None,
        Some(json!({ "challenge": leg_ch, "token": code2_curr })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!leg_verified["token"].as_str().unwrap().is_empty());

    // 10. Peer-IP rate limit blocks request #61 even when spoofing X-Forwarded-For,
    //     while a distinct peer IP is completely unaffected.
    let flooded_peer = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 99));
    let unaffected_peer = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 100));
    for i in 0..60_u8 {
        let spoofed = format!("203.0.113.{}", i + 1);
        let (st, _) = json_req(
            app,
            Method::POST,
            "/api/v2/auth/verify-2fa",
            None,
            Some(flooded_peer),
            Some(&spoofed),
            Some(json!({ "challenge": "missing", "code": "000000" })),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/verify-2fa",
        None,
        Some(flooded_peer),
        Some("198.51.100.1"),
        Some(json!({ "challenge": "missing", "code": "000000" })),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    let (st, _) = json_req(
        app,
        Method::POST,
        "/api/v2/auth/verify-2fa",
        None,
        Some(unaffected_peer),
        None,
        Some(json!({ "challenge": "missing", "code": "000000" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNAUTHORIZED,
        "distinct peer IP must not share the rate-limit bucket"
    );
}

#[tokio::test]
async fn sqlite_end_to_end_two_factor_challenge_rate_limit_and_lifecycle() {
    let dir = std::env::temp_dir().join(format!("blinko-2fa-sqlite-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (app, database, auth) = build_app(
        format!("sqlite:{}", dir.join("test.db").display()),
        dir.join("files"),
    )
    .await;
    exercise_full_2fa_flow(&app, &database, &auth).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL database"]
async fn postgres_end_to_end_two_factor_challenge_rate_limit_and_lifecycle() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be set");
    let dir = std::env::temp_dir().join(format!("blinko-2fa-pg-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let (app, database, auth) = build_app(url, dir.join("files")).await;
    exercise_full_2fa_flow(&app, &database, &auth).await;
    let _ = std::fs::remove_dir_all(&dir);
}
