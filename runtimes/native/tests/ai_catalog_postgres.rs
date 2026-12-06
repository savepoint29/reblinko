#[path = "../../../tests/support/ai_routing_mock.rs"]
mod fixture;
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::{
    RequestContext,
    domain::{ai_catalog::*, conversations::*},
    ports::conversations::ConversationRepository,
};
use blinko_infra::{
    ai::{catalog, config::ProviderConfig},
    config::AppConfig,
    conversations::PostgresConversationRepository,
    postgres::Database,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
fn request(method: &str, path: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}
fn routes(db: &Database, ctx: RequestContext) -> Router {
    blinko_native::ai_catalog::router(blinko_native::DatabaseHandle::Postgres(db.pool().clone()))
        .merge(blinko_native::ai::saved_router(
            blinko_native::DatabaseHandle::Postgres(db.pool().clone()),
        ))
        .merge(blinko_native::rag::router(
            blinko_native::database_handle::DatabaseHandle::Postgres(db.pool().clone()),
        ))
        .merge(blinko_native::conversations::router(
            blinko_native::DatabaseHandle::Postgres(db.pool().clone()).conversation_repository(),
            blinko_native::DatabaseHandle::Postgres(db.pool().clone()),
        ))
        .layer(Extension(ctx))
}
async fn call(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(request(method, path, body))
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"stream":String::from_utf8_lossy(&bytes)})),
    )
}
async fn setup(roots: [&str; 3]) -> (Database, i64, AiCatalog) {
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    sqlx::query("DELETE FROM config WHERE key IN ('p_ai.catalog.v1','p6.ai.provider.v1') AND \"userId\" IS NULL").execute(db.pool()).await.unwrap();
    let old = ProviderConfig {
        enabled: true,
        protocol: "openai-compatible".into(),
        base_url: roots[0].into(),
        model: "chat-model".into(),
        api_key: "chat-secret-fixture".into(),
        timeout_ms: 5000,
    };
    sqlx::query("INSERT INTO config(key,config) VALUES('p6.ai.provider.v1',$1)")
        .bind(serde_json::to_value(old).unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    catalog::initialize(db.pool()).await.unwrap();
    let mut c = catalog::load(db.pool()).await.unwrap().definition;
    let mut keys = std::collections::HashMap::new();
    for (i, name) in [(1, "writer"), (2, "notes")] {
        let p = Uuid::new_v4();
        let m = Uuid::new_v4();
        let mut provider = c.providers[0].clone();
        provider.id = p;
        provider.name = format!("{name} provider");
        provider.base_url = roots[i].into();
        c.providers.push(provider);
        let mut model = c.models[0].clone();
        model.id = m;
        model.provider_id = p;
        model.label = format!("{name} label");
        model.model = format!("{name}-model");
        c.models.push(model);
        if i == 1 {
            c.defaults.writing = Some(m);
        } else {
            c.defaults.notes = Some(m);
        }
        keys.insert(p, Some(format!("{name}-secret-fixture")));
    }
    let c = catalog::save(db.pool(), 1, c, keys).await.unwrap();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'superadmin') RETURNING id")
            .bind(Uuid::new_v4().to_string())
            .fetch_one(db.pool())
            .await
            .unwrap();
    (db, i64::from(owner), c)
}
fn admin(id: i64) -> RequestContext {
    RequestContext::authenticated(Uuid::new_v4(), id, "superadmin")
}
async fn notes(db: &Database, owner: i64, embedding: &fixture::Mock, text: &str) {
    let generation:i64=sqlx::query_scalar("INSERT INTO rag_generations(state,base_url,model,dimensions,timeout_ms) VALUES('active',$1,'embedding-model',2,5000) RETURNING id").bind(&embedding.base_url).fetch_one(db.pool()).await.unwrap();
    sqlx::query("UPDATE rag_settings SET enabled=true,active_generation=$1,desired_generation=$1")
        .bind(generation)
        .execute(db.pool())
        .await
        .unwrap();
    let note: i32 =
        sqlx::query_scalar("INSERT INTO notes(content,\"accountId\") VALUES($1,$2) RETURNING id")
            .bind(text)
            .bind(owner)
            .fetch_one(db.pool())
            .await
            .unwrap();
    sqlx::query("INSERT INTO note_embeddings(generation_id,note_id,chunk_index,revision,content_hash,content,dimensions,embedding) SELECT $1,id,0,revision,md5(content),content,2,'[1,0]'::vector FROM notes WHERE id=$2").bind(generation).bind(note).execute(db.pool()).await.unwrap();
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn admin_catalog_and_safe_model_list() {
    let (db, owner, c) = setup([
        "http://127.0.0.1:9/v1",
        "http://127.0.0.1:19/v1",
        "http://127.0.0.1:29/v1",
    ])
    .await;
    for ctx in [
        RequestContext::anonymous(Uuid::new_v4()),
        RequestContext::authenticated(Uuid::new_v4(), owner, "user"),
    ] {
        let expected = if ctx.actor.is_none() {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::FORBIDDEN
        };
        let app = routes(&db, ctx);
        for (method, path) in [("GET", "/api/v2/ai/catalog"), ("PUT", "/api/v2/ai/catalog")] {
            assert_eq!(call(&app, method, path, json!({})).await.0, expected);
        }
        assert_eq!(
            call(
                &app,
                "POST",
                &format!("/api/v2/ai/models/{}/test", c.defaults.chat.unwrap()),
                json!({})
            )
            .await
            .0,
            expected
        );
    }
    let app = routes(&db, admin(owner));
    let (status, mut body) = call(&app, "GET", "/api/v2/ai/catalog", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(body["providers"][0]["has_api_key"], true);
    assert!(!body.to_string().contains("secret-fixture"));
    let user = routes(
        &db,
        RequestContext::authenticated(Uuid::new_v4(), owner, "user"),
    );
    let (status, safe) = call(&user, "GET", "/api/v2/ai/models", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(safe["models"].as_array().unwrap().len(), 3);
    assert!(!safe.to_string().contains("base_url"));
    assert!(!safe.to_string().contains("api_key"));
    assert!(!safe.to_string().contains("http://"));
    body["expected_revision"] = body["revision"].clone();
    body.as_object_mut().unwrap().remove("revision");
    for p in body["providers"].as_array_mut().unwrap() {
        p.as_object_mut().unwrap().remove("has_api_key");
    }
    body["providers"][0]["name"] = json!("renamed provider");
    assert_eq!(
        call(&app, "PUT", "/api/v2/ai/catalog", body.clone())
            .await
            .0,
        200
    );
    assert_eq!(
        call(&app, "PUT", "/api/v2/ai/catalog", body).await.0,
        StatusCode::CONFLICT
    );
    let mut off = catalog::load(db.pool()).await.unwrap().definition;
    off.enabled = false;
    catalog::save(db.pool(), off.revision, off, Default::default())
        .await
        .unwrap();
    let (_, safe) = call(&user, "GET", "/api/v2/ai/models", Value::Null).await;
    assert_eq!(safe["enabled"], false);
    assert!(safe["models"].as_array().unwrap().is_empty());
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn three_features_route_distinct_models() {
    let a = fixture::model().await;
    let b = fixture::model().await;
    let c = fixture::model().await;
    let embedding = fixture::model().await;
    let (db, owner, _) = setup([&a.base_url, &b.base_url, &c.base_url]).await;
    notes(&db, owner, &embedding, "Owned note evidence").await;
    let app = routes(&db, admin(owner));
    for (path, body, model) in [
        (
            "/api/v2/ai/chat/stream",
            json!({"messages":[{"role":"user","content":"question"}]}),
            "chat-model",
        ),
        (
            "/api/v2/ai/write/stream",
            json!({"action":"rewrite","text":"draft"}),
            "writer-model",
        ),
        (
            "/api/v2/ai/summarize",
            json!({"text":"draft"}),
            "writer-model",
        ),
        (
            "/api/v2/rag/answer",
            json!({"query":"question","top_k":1}),
            "notes-model",
        ),
    ] {
        let (status, body) = call(&app, "POST", path, body).await;
        assert_eq!(status, 200);
        assert!(body.to_string().contains(model));
        assert!(!body.to_string().contains("secret-fixture"));
        assert!(!body.to_string().contains("http://"));
    }
    let repo = PostgresConversationRepository::new(db.pool().clone());
    let conversation = repo
        .create(owner, ConversationMode::Notes, "".into())
        .await
        .unwrap();
    let run = repo
        .create_run(
            owner,
            conversation.id,
            CreateRunInput {
                run_id: Uuid::new_v4(),
                text: "question".into(),
                expected_version: 0,
                parameters: GenerationParameters::default(),
                model_id: None,
            },
        )
        .await
        .unwrap();
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/v2/ai/runs/{}/stream", run.id),
        json!({}),
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.to_string().contains("notes-model"));
    assert_eq!(a.seen.lock().unwrap().len(), 1);
    assert_eq!(b.seen.lock().unwrap().len(), 2);
    assert_eq!(c.seen.lock().unwrap().len(), 2);
    assert_eq!(embedding.seen.lock().unwrap().len(), 2);
    for (mock, model) in [
        (&a, "chat-model"),
        (&b, "writer-model"),
        (&c, "notes-model"),
    ] {
        assert!(
            mock.seen
                .lock()
                .unwrap()
                .iter()
                .all(|r| r.body["model"] == model && r.path.ends_with("/chat/completions"))
        );
    }
    assert!(
        embedding
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.body["model"] == "embedding-model")
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn small_window_stateless_write_summary_and_rag_reject_before_generation() {
    let a = fixture::model().await;
    let b = fixture::model().await;
    let c = fixture::model().await;
    let embedding = fixture::model().await;
    let (db, owner, mut catalog) = setup([&a.base_url, &b.base_url, &c.base_url]).await;
    for m in &mut catalog.models {
        m.budget = ModelBudget {
            context_window: 4096,
            default_output_tokens: 1024,
            max_output_tokens: 2048,
        };
    }
    catalog::save(db.pool(), catalog.revision, catalog, Default::default())
        .await
        .unwrap();
    notes(&db, owner, &embedding, &"evidence".repeat(1700)).await;
    let app = routes(&db, admin(owner));
    for (path, body) in [
        (
            "/api/v2/ai/chat/stream",
            json!({"messages":[{"role":"user","content":"x".repeat(14000)}]}),
        ),
        (
            "/api/v2/ai/write/stream",
            json!({"action":"rewrite","text":"x".repeat(14000)}),
        ),
        ("/api/v2/ai/summarize", json!({"text":"x".repeat(14000)})),
        ("/api/v2/rag/answer", json!({"query":"question","top_k":1})),
    ] {
        assert_eq!(
            call(&app, "POST", path, body).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert!(a.seen.lock().unwrap().is_empty());
    assert!(b.seen.lock().unwrap().is_empty());
    assert!(c.seen.lock().unwrap().is_empty());
    assert_eq!(
        embedding.seen.lock().unwrap().len(),
        1,
        "retrieved source overflow needs retrieval embedding, never generation"
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn model_test_targets_saved_selection_and_respects_one_token_ceiling() {
    let a = fixture::model().await;
    let b = fixture::model().await;
    let c = fixture::model().await;
    let (db, owner, mut catalog) = setup([&a.base_url, &b.base_url, &c.base_url]).await;
    let writer = catalog.defaults.writing.unwrap();
    catalog.enabled = false;
    for m in &mut catalog.models {
        if m.id == writer {
            m.enabled = false;
            m.budget.default_output_tokens = 1;
            m.budget.max_output_tokens = 1;
        }
    }
    let revision = catalog::save(db.pool(), catalog.revision, catalog, Default::default())
        .await
        .unwrap()
        .revision;
    let app = routes(&db, admin(owner));
    assert!(b.seen.lock().unwrap().is_empty());
    let (status, response) = call(
        &app,
        "POST",
        &format!("/api/v2/ai/models/{writer}/test"),
        json!({}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(response["success"], true);
    assert!(!response.to_string().contains("secret-fixture"));
    assert!(!response.to_string().contains("reply from"));
    {
        let seen = b.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].body["model"], "writer-model");
        assert_eq!(seen[0].body["max_tokens"], 1);
        assert_eq!(seen[0].authorization, "Bearer writer-secret-fixture");
    }
    assert!(a.seen.lock().unwrap().is_empty());
    assert!(c.seen.lock().unwrap().is_empty());
    assert_eq!(
        catalog::load(db.pool()).await.unwrap().definition.revision,
        revision
    );
}
