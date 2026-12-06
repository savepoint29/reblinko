use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_infra::{config::AppConfig, postgres::Database};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
async fn call(app: Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn organization_routes_are_owner_only_and_validate_commands() {
    let mut c = AppConfig::from_env().unwrap();
    c.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&c).await.unwrap();
    db.migrate().await.unwrap();
    let a: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
        .bind(Uuid::new_v4().to_string())
        .fetch_one(db.pool())
        .await
        .unwrap();
    let n: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('private body',$1) RETURNING id",
    )
    .bind(a)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let routes = || {
        blinko_native::organization::router(std::sync::Arc::new(
            blinko_infra::organization::Repository::new(db.pool().clone()),
        ))
    };
    let app = routes().layer(Extension(RequestContext::authenticated(
        Uuid::new_v4(),
        i64::from(a),
        "user",
    )));
    let (status, s) = call(
        app.clone(),
        "GET",
        "/api/v2/ai/organization/settings",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(s["automatic"], false);
    assert_eq!(
        call(
            app.clone(),
            "PUT",
            "/api/v2/ai/organization/settings",
            json!({"version":1,"automatic":false,"tags":false,"summary":false,"model_id":null})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let p = format!("/api/v2/notes/{n}/organization");
    assert_eq!(
        call(app.clone(), "GET", &p, Value::Null).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(app.clone(), "POST", &p, json!({"model_id":"invalid"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, v) = call(app.clone(), "POST", &p, json!({"model_id":null})).await;
    assert_eq!(status, StatusCode::OK);
    let id = v["suggestion"]["id"].as_str().unwrap();
    let apply = format!("{p}/{id}/apply");
    assert_eq!(
        call(
            app.clone(),
            "POST",
            &apply,
            json!({"version":1,"tags":["invented"],"summary":true})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let other = routes().layer(Extension(RequestContext::authenticated(
        Uuid::new_v4(),
        i64::from(a) + 100000,
        "user",
    )));
    assert_eq!(
        call(other, "GET", &p, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    let anonymous = routes().layer(Extension(RequestContext::anonymous(Uuid::new_v4())));
    assert_eq!(
        call(anonymous, "GET", &p, Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
}
