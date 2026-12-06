use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
};
use blinko_infra::{
    attachments::PostgresAttachmentRepository,
    auth::{
        LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier,
        PostgresAccountRepository, load_or_create_jwt_secret,
    },
    comments::PostgresCommentRepository,
    config::AppConfig,
    notes::PostgresNoteRepository,
    postgres::Database,
    references::PostgresReferenceRepository,
    setup::PostgresSetupRepository,
    share::PostgresShareRepository,
    storage::LocalStorage,
    tags::PostgresTagRepository,
};
use blinko_native::{AppServices, AppState, build_router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn app(database: &Database) -> axum::Router {
    let jwt_secret = load_or_create_jwt_secret(database.pool())
        .await
        .expect("load JWT secret");
    let auth = Arc::new(AuthService::new(
        Arc::new(PostgresAccountRepository::new(database.pool().clone())),
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new(jwt_secret)),
    ));
    let storage_root =
        std::env::temp_dir().join(format!("blinko-facade-resources-{}", uuid::Uuid::new_v4()));
    let attachments = Arc::new(AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(database.pool().clone())),
        Arc::new(LocalStorage::new(&storage_root, 8 * 1024 * 1024)),
    ));
    let setup = Arc::new(SetupService::new(
        Arc::new(PostgresSetupRepository::new(database.pool().clone())),
        Arc::new(LegacyPasswordHasher),
    ));

    let comments = Arc::new(CommentService::new(Arc::new(
        PostgresCommentRepository::new(database.pool().clone()),
    )));
    let notes = Arc::new(NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    ))));
    let references = Arc::new(ReferenceService::new(Arc::new(
        PostgresReferenceRepository::new(database.pool().clone()),
    )));
    let shares = Arc::new(ShareService::new(Arc::new(PostgresShareRepository::new(
        database.pool().clone(),
    ))));

    let tags = Arc::new(
        TagService::new(Arc::new(PostgresTagRepository::new(
            database.pool().clone(),
        )))
        .with_notes(notes.clone()),
    );

    build_router(AppState::new(
        blinko_native::RuntimeDatabase::Postgres(database.clone()),
        PlatformCapabilities::native(),
        "blinko-rust-test",
        AppServices::new(auth, attachments, comments, notes, references, shares, tags),
        setup,
    ))
}
async fn req(
    app: &axum::Router,
    method: &str,
    path: &str,
    data: Value,
    token: &str,
    cookie: &str,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .header("cookie", cookie)
                .body(Body::from(data.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let b = r.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&b).unwrap_or(Value::Null),
        headers,
    )
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn a_public_oauth_contract_is_native_and_empty_by_default() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let app = app(&db).await;
    let r = req(&app, "GET", "/api/v2/oauth/providers", Value::Null, "", "").await;
    assert_eq!(
        r.0,
        StatusCode::OK,
        "native OAuth discovery route must exist"
    );
    assert_eq!(r.1, json!([]));
    assert_eq!(
        req(
            &app,
            "GET",
            "/api/v2/oauth/admin/providers",
            Value::Null,
            "",
            ""
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
}

// Test-only real RSA signing key; never loaded by the application.
#[derive(Clone)]
struct MockIdentity {
    issuer: String,
    claims: Arc<std::sync::Mutex<Value>>,
    challenge: Arc<std::sync::Mutex<String>>,
    seen: Arc<std::sync::Mutex<Vec<Value>>>,
}
async fn fixture() -> (MockIdentity, tokio::task::JoinHandle<()>) {
    use axum::{
        Json,
        extract::{Form, State},
        routing::{get, post},
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:41027")
        .await
        .unwrap();
    let state = MockIdentity {
        issuer: "http://127.0.0.1:41027/application/o/notes/".into(),
        claims: Default::default(),
        challenge: Default::default(),
        seen: Default::default(),
    };
    let router=axum::Router::new()
 .route("/.well-known/openid-configuration",get(|State(s):State<MockIdentity>|async move{Json(json!({"issuer":s.issuer,"authorization_endpoint":format!("{}authorize",s.issuer),"token_endpoint":format!("{}token",s.issuer),"jwks_uri":format!("{}jwks",s.issuer),"userinfo_endpoint":format!("{}userinfo",s.issuer),"id_token_signing_alg_values_supported":["RS256"]}))}))
 .route("/jwks",get(||async{Json(serde_json::from_str::<Value>(include_str!("fixtures/oauth/jwks.json")).unwrap())}))
 .route("/userinfo",get(|State(s):State<MockIdentity>|async move {Json(json!({"sub":s.claims.lock().unwrap()["sub"],"email":"same@example.test"}))}))
 .route("/token",post(|State(s):State<MockIdentity>,Form(form):Form<std::collections::HashMap<String,String>>|async move {
 use sha2::{Digest,Sha256};use base64::{Engine,engine::general_purpose::URL_SAFE_NO_PAD};
 assert_eq!(form["grant_type"],"authorization_code"); assert_eq!(form["redirect_uri"],"http://127.0.0.1:3000/api/v2/oauth/oidc/callback");
 assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),*s.challenge.lock().unwrap());
 s.seen.lock().unwrap().push(json!(form));
 let mut h=jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);h.kid=Some("test-key".into());
 let token=jsonwebtoken::encode(&h,&*s.claims.lock().unwrap(),&jsonwebtoken::EncodingKey::from_rsa_der(include_bytes!("fixtures/oauth/rsa-private.der"))).unwrap();
 Json(json!({"access_token":"mock-access-token","token_type":"Bearer","id_token":token}))
 })).with_state(state.clone());
    let router = axum::Router::new().nest("/application/o/notes", router);
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (state, task)
}
async fn start_flow(
    app: &axum::Router,
    m: &MockIdentity,
    token: &str,
    cookie: &str,
    mode: &str,
    proof: &str,
) -> (String, String) {
    let r = req(
        app,
        "POST",
        "/api/v2/oauth/oidc/start",
        json!({"mode":mode,"return_path":"/settings","proof":proof}),
        token,
        cookie,
    )
    .await;
    assert_eq!(r.0, StatusCode::OK, "start: {:?}", r.1);
    let url = url::Url::parse(r.1["authorization_url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = url
        .query_pairs()
        .map(|(a, b)| (a.into_owned(), b.into_owned()))
        .collect();
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["response_type"], "code");
    if mode == "confirm" {
        assert_eq!(q["prompt"], "login");
        assert_eq!(q["max_age"], "0");
    }
    *m.challenge.lock().unwrap() = q["code_challenge"].clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    *m.claims.lock().unwrap() = json!({"iss":m.issuer,"aud":"fixture-client","sub":"subject-1","nonce":q["nonce"],"iat":now,"exp":now+300,"auth_time":now,"email":"same@example.test"});
    let cookie = r.2["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    (
        format!(
            "/api/v2/oauth/oidc/callback?state={}&code=mock-code",
            q["state"]
        ),
        cookie,
    )
}
async fn finish(app: &axum::Router, path: &str, cookie: &str) -> (String, Value) {
    let r = req(app, "GET", path, Value::Null, "", cookie).await;
    assert_eq!(r.0, StatusCode::SEE_OTHER, "callback: {:?}", r.1);
    let loc = r.2["location"].to_str().unwrap();
    assert!(!loc.contains("token"));
    assert!(!loc.contains("mock-access"));
    let url = url::Url::parse(&format!("http://localhost{loc}")).unwrap();
    assert!(!loc.contains("error="), "callback rejected: {loc}");
    let code = url
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    let r = req(
        app,
        "POST",
        "/api/v2/oauth/exchange",
        json!({"code":code}),
        "",
        cookie,
    )
    .await;
    assert_eq!(r.0, StatusCode::OK, "exchange: {:?}", r.1);
    (code, r.1)
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and explicitly allowlisted loopback OIDC fixture"]
async fn oidc_real_signature_browser_binding_replay_account_and_recent_proof_policy() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("blinko_native=debug")
        .with_test_writer()
        .try_init();
    let (m, task) = fixture().await;
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let app = app(&db).await;
    let a = req(
        &app,
        "POST",
        "/api/v2/setup/initialize",
        json!({"name":"oauth-admin","password":"fixture-password"}),
        "",
        "",
    )
    .await;
    assert_eq!(a.0, StatusCode::CREATED);
    let admin = a.1["token"].as_str().unwrap();
    let github = json!({"id":"github","name":"GitHub fixture","kind":"github","client_id":"fixture","client_secret":"fixture-secret","enabled":true});
    assert_eq!(
        req(
            &app,
            "PUT",
            "/api/v2/oauth/admin/providers/github",
            github,
            admin,
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
    sqlx::query("INSERT INTO oauth_identities(provider_id,subject,account_id) VALUES('github','github-admin',$1)")
        .bind(a.1["user"]["id"].as_i64().unwrap() as i32).execute(db.pool()).await.unwrap();
    let identities = req(
        &app,
        "GET",
        "/api/v2/oauth/identities",
        Value::Null,
        admin,
        "",
    )
    .await;
    assert_eq!(identities.1["identities"][0]["can_confirm"], false);
    let unsupported = req(
        &app,
        "POST",
        "/api/v2/oauth/github/start",
        json!({"mode":"confirm"}),
        admin,
        "",
    )
    .await;
    assert_eq!(
        unsupported.0,
        StatusCode::BAD_REQUEST,
        "GitHub cannot provide recent-authentication assurance"
    );
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/github/start",
            json!({"mode":"login"}),
            "",
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
    let password_confirmation = req(
        &app,
        "POST",
        "/api/v2/oauth/confirm",
        json!({"password":"fixture-password"}),
        admin,
        "",
    )
    .await;
    let github_cookie = password_confirmation.2["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    // A proof minted by the old ordinary-exchange behavior has no assurance.
    sqlx::query("UPDATE oauth_tickets SET payload=payload-'assurance' WHERE kind='proof'")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/github/start",
            json!({"mode":"link","proof":password_confirmation.1["proof"]}),
            admin,
            github_cookie
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED,
        "legacy proofs without explicit assurance fail closed"
    );
    let password_confirmation = req(
        &app,
        "POST",
        "/api/v2/oauth/confirm",
        json!({"password":"fixture-password"}),
        admin,
        github_cookie,
    )
    .await;
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/github/start",
            json!({"mode":"link","proof":password_confirmation.1["proof"]}),
            admin,
            github_cookie
        )
        .await
        .0,
        StatusCode::OK,
        "GitHub linking remains available after password confirmation"
    );
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/github/start",
            json!({"mode":"link","proof":password_confirmation.1["proof"]}),
            admin,
            github_cookie
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED,
        "recent proof is one-use"
    );
    let config = json!({"id":"oidc","name":"Fixture OIDC","kind":"oidc","client_id":"fixture-client","client_secret":"fixture-secret","issuer":m.issuer,"enabled":true});
    let saved = req(
        &app,
        "PUT",
        "/api/v2/oauth/admin/providers/oidc",
        config.clone(),
        admin,
        "",
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "save {:?}", saved.1);
    assert!(!saved.1.to_string().contains("fixture-secret"));
    assert_eq!(
        saved.1["issuer"], m.issuer,
        "issuer identifier preserves trailing slash"
    );
    let mut stripped = config.clone();
    stripped["issuer"] = json!(m.issuer.trim_end_matches('/'));
    assert_eq!(
        req(
            &app,
            "PUT",
            "/api/v2/oauth/admin/providers/oidc",
            stripped,
            admin,
            ""
        )
        .await
        .0,
        StatusCode::BAD_REQUEST,
        "trailing slash is part of immutable identity"
    );
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    assert_eq!(
        req(&app, "GET", &path, Value::Null, "", "blinko_oauth=stolen")
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    let denied = req(&app, "GET", &path, Value::Null, "", &cookie).await;
    assert!(
        denied.2["location"].to_str().unwrap().contains("error="),
        "closed registration"
    );
    sqlx::query("INSERT INTO config(key,config) VALUES('isAllowRegister','{\"value\":true}')")
        .execute(db.pool())
        .await
        .unwrap();
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    let (code, login) = finish(&app, &path, &cookie).await;
    assert_eq!(login["user"]["role"], "user");
    assert_ne!(login["user"]["id"], a.1["user"]["id"]);
    let token = login["token"].as_str().unwrap();
    // Ordinary SSO authorization must never authorize credential changes, even
    // with a freshly issued and correctly signed token.
    for missing_auth_time in [false, true] {
        let (path, browser) = start_flow(&app, &m, "", &cookie, "login", "").await;
        if missing_auth_time {
            m.claims
                .lock()
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("auth_time");
        } else {
            m.claims.lock().unwrap()["auth_time"] = json!(1);
        }
        let (_, ordinary) = finish(&app, &path, &browser).await;
        let ordinary_token = ordinary["token"].as_str().unwrap();
        let proof = ordinary["proof"].as_str().unwrap_or_default();
        for (route, body) in [
            (
                "/api/v2/oauth/password",
                json!({"proof":proof,"password":"must-not-bootstrap"}),
            ),
            (
                "/api/v2/oauth/identities/oidc/unlink",
                json!({"proof":proof}),
            ),
            (
                "/api/v2/oauth/oidc/start",
                json!({"mode":"link","proof":proof}),
            ),
        ] {
            assert_eq!(
                req(&app, "POST", route, body, ordinary_token, &browser)
                    .await
                    .0,
                StatusCode::UNAUTHORIZED,
                "ordinary login cannot authorize {route}; missing auth_time={missing_auth_time}"
            );
        }
        assert!(
            ordinary["proof"].is_null(),
            "ordinary login supplies no proof"
        );
    }
    assert!(
        login["proof"].is_null(),
        "fresh ordinary login supplies no proof"
    );
    let (confirm_path, confirm_cookie) = start_flow(&app, &m, token, &cookie, "confirm", "").await;
    let (_, confirmation) = finish(&app, &confirm_path, &confirm_cookie).await;
    let proof = confirmation["proof"].as_str().unwrap();
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/exchange",
            json!({"code":code}),
            "",
            &cookie
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert!(
        req(&app, "GET", &path, Value::Null, "", &cookie).await.2["location"]
            .to_str()
            .unwrap()
            .contains("error=")
    );
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/identities/oidc/unlink",
            json!({"proof":proof}),
            token,
            &cookie
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "final identity cannot unlink"
    );
    // max_age=0 requires the provider's signed auth_time to establish freshness.
    let (stale_path, stale_cookie) = start_flow(&app, &m, token, &cookie, "confirm", "").await;
    m.claims.lock().unwrap()["auth_time"] = json!(1);
    assert!(
        req(&app, "GET", &stale_path, Value::Null, "", &stale_cookie)
            .await
            .2["location"]
            .to_str()
            .unwrap()
            .contains("error="),
        "stale OIDC reauthentication must be rejected"
    );
    // A fresh existing-provider confirmation lets an OAuth-only user add a local password.
    let (missing_path, missing_cookie) = start_flow(&app, &m, token, &cookie, "confirm", "").await;
    m.claims
        .lock()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("auth_time");
    assert!(
        req(&app, "GET", &missing_path, Value::Null, "", &missing_cookie)
            .await
            .2["location"]
            .to_str()
            .unwrap()
            .contains("error="),
        "confirmation requires signed authentication time"
    );
    for assurance in [
        json!({}),
        json!({"confirmation":true}),
        json!({"confirmation":"login"}),
    ] {
        let (path, browser) = start_flow(&app, &m, token, &cookie, "confirm", "").await;
        let callback = req(&app, "GET", &path, Value::Null, "", &browser).await;
        let location = callback.2["location"].to_str().unwrap();
        let code = location.split("?code=").nth(1).unwrap();
        sqlx::query(
            "UPDATE oauth_tickets SET payload=(payload-'confirmation') || $1 WHERE kind='exchange'",
        )
        .bind(assurance)
        .execute(db.pool())
        .await
        .unwrap();
        let exchanged = req(
            &app,
            "POST",
            "/api/v2/oauth/exchange",
            json!({"code":code}),
            "",
            &browser,
        )
        .await;
        assert_eq!(exchanged.0, StatusCode::OK);
        assert!(
            exchanged.1["proof"].is_null(),
            "old/malformed assurance fails closed"
        );
    }
    let (path, cookie) = start_flow(&app, &m, token, &cookie, "confirm", "").await;
    let (_, confirmed) = finish(&app, &path, &cookie).await;
    let boot = req(
        &app,
        "POST",
        "/api/v2/oauth/password",
        json!({"proof":confirmed["proof"],"password":"new-local-password"}),
        token,
        &cookie,
    )
    .await;
    assert_eq!(boot.0, StatusCode::OK, "bootstrap {:?}", boot.1);
    assert_eq!(
        req(&app, "GET", "/api/v2/auth/profile", Value::Null, token, "")
            .await
            .0,
        StatusCode::UNAUTHORIZED,
        "bootstrap revokes prior sessions"
    );
    let name = login["user"]["name"].as_str().unwrap();
    let local = req(
        &app,
        "POST",
        "/api/v2/auth/login",
        json!({"name":name,"password":"new-local-password"}),
        "",
        "",
    )
    .await;
    assert_eq!(local.0, StatusCode::OK);
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    m.claims.lock().unwrap()["nonce"] = json!("wrong");
    assert!(
        req(&app, "GET", &path, Value::Null, "", &cookie).await.2["location"]
            .to_str()
            .unwrap()
            .contains("error=")
    );
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    m.claims.lock().unwrap()["aud"] = json!(["fixture-client", "other"]);
    m.claims.lock().unwrap()["azp"] = json!("other");
    assert!(
        req(&app, "GET", &path, Value::Null, "", &cookie).await.2["location"]
            .to_str()
            .unwrap()
            .contains("error=")
    );
    let mut changed = config.clone();
    changed["client_id"] = json!("reassigned-client");
    assert_eq!(
        req(
            &app,
            "PUT",
            "/api/v2/oauth/admin/providers/oidc",
            changed,
            admin,
            ""
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    // Changing a mutable secret does not change an in-progress flow snapshot.
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    let mut rotated = config.clone();
    rotated["client_secret"] = json!("rotated-secret");
    assert_eq!(
        req(
            &app,
            "PUT",
            "/api/v2/oauth/admin/providers/oidc",
            rotated.clone(),
            admin,
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, rotated_login) = finish(&app, &path, &cookie).await;
    assert_eq!(
        m.seen.lock().unwrap().last().unwrap()["client_secret"],
        "fixture-secret"
    );
    // The same claimed email and a distinct subject create a distinct ordinary account.
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    m.claims.lock().unwrap()["sub"] = json!("subject-2");
    let (_, second) = finish(&app, &path, &cookie).await;
    assert_ne!(second["user"]["id"], login["user"]["id"]);
    assert_eq!(second["user"]["role"], "user");
    // Explicit bind still cannot steal an existing identity, even after password proof.
    let confirmation = req(
        &app,
        "POST",
        "/api/v2/oauth/confirm",
        json!({"password":"fixture-password"}),
        admin,
        "",
    )
    .await;
    assert_eq!(confirmation.0, StatusCode::OK);
    let admin_cookie = confirmation.2["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let (path, cookie) = start_flow(
        &app,
        &m,
        admin,
        admin_cookie,
        "link",
        confirmation.1["proof"].as_str().unwrap(),
    )
    .await;
    assert!(
        req(&app, "GET", &path, Value::Null, "", &cookie).await.2["location"]
            .to_str()
            .unwrap()
            .contains("error=")
    );
    // A genuinely new link consumes the existing proof and cannot replace it.
    let confirmation = req(
        &app,
        "POST",
        "/api/v2/oauth/confirm",
        json!({"password":"fixture-password"}),
        admin,
        admin_cookie,
    )
    .await;
    let (path, cookie) = start_flow(
        &app,
        &m,
        admin,
        admin_cookie,
        "link",
        confirmation.1["proof"].as_str().unwrap(),
    )
    .await;
    m.claims.lock().unwrap()["sub"] = json!("admin-new-link");
    let (_, linked) = finish(&app, &path, &cookie).await;
    assert!(
        linked["proof"].is_null(),
        "link exchanges must not replenish recent proof"
    );
    // Concurrent redemption: exactly one callback creates an exchange; cross-browser theft fails.
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    let (one, two) = tokio::join!(
        req(&app, "GET", &path, Value::Null, "", &cookie),
        req(&app, "GET", &path, Value::Null, "", &cookie)
    );
    let locations = [
        one.2["location"].to_str().unwrap(),
        two.2["location"].to_str().unwrap(),
    ];
    assert_eq!(locations.iter().filter(|s| s.contains("?code=")).count(), 1);
    let location = locations.iter().find(|s| s.contains("?code=")).unwrap();
    let exchange_code = location.split("?code=").nth(1).unwrap();
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/exchange",
            json!({"code":exchange_code}),
            "",
            "blinko_oauth=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    // A credential revocation between callback and exchange cannot mint a fresh session.
    sqlx::query("UPDATE accounts SET \"authVersion\"=\"authVersion\"+1 WHERE id=$1")
        .bind(login["user"]["id"].as_i64().unwrap() as i32)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/exchange",
            json!({"code":exchange_code}),
            "",
            &cookie
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    // Expiration and provider disablement reject before redeeming an authorization code.
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    sqlx::query("UPDATE oauth_tickets SET expires_at=now()-interval '1 second' WHERE kind='flow'")
        .execute(db.pool())
        .await
        .unwrap();
    assert!(
        req(&app, "GET", &path, Value::Null, "", &cookie).await.2["location"]
            .to_str()
            .unwrap()
            .contains("error=")
    );
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    rotated["enabled"] = json!(false);
    assert_eq!(
        req(
            &app,
            "PUT",
            "/api/v2/oauth/admin/providers/oidc",
            rotated.clone(),
            admin,
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
    let before = m.seen.lock().unwrap().len();
    assert!(
        req(&app, "GET", &path, Value::Null, "", &cookie).await.2["location"]
            .to_str()
            .unwrap()
            .contains("error=")
    );
    assert_eq!(m.seen.lock().unwrap().len(), before);
    rotated["enabled"] = json!(true);
    assert_eq!(
        req(
            &app,
            "PUT",
            "/api/v2/oauth/admin/providers/oidc",
            rotated,
            admin,
            ""
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        req(
            &app,
            "POST",
            "/api/v2/oauth/oidc/start",
            json!({"return_path":"//evil.example"}),
            "",
            ""
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        req(
            &app,
            "GET",
            "/api/v2/oauth/admin/providers",
            Value::Null,
            rotated_login["token"].as_str().unwrap(),
            ""
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    sqlx::query("INSERT INTO config(key,config,\"userId\") VALUES('twoFactorEnabled','{\"value\":true}',$1)").bind(login["user"]["id"].as_i64().unwrap() as i32).execute(db.pool()).await.unwrap();
    let (path, cookie) = start_flow(&app, &m, "", "", "login", "").await;
    let r = req(&app, "GET", &path, Value::Null, "", &cookie).await;
    assert!(r.2["location"].to_str().unwrap().contains("error="));
    task.abort();
}
