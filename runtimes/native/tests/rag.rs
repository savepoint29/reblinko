use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_native::rag;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;
#[tokio::test]
async fn rag_authorizes_before_parsing_or_touching_storage() {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgresql://unused@127.0.0.1:1/unused")
        .unwrap();
    for (ctx, status) in [
        (
            RequestContext::anonymous(Uuid::nil()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            RequestContext::authenticated(Uuid::nil(), 1, "user"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let app: Router = rag::router(blinko_native::database_handle::DatabaseHandle::Postgres(
            pool.clone(),
        ))
        .layer(Extension(ctx));
        for (method, path) in [
            ("GET", "config"),
            ("PUT", "config"),
            ("GET", "status"),
            ("POST", "rebuild"),
            ("POST", "rebuild/resume"),
            ("POST", "rebuild/cancel"),
        ] {
            let r = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(format!("/api/v2/rag/{path}"))
                        .header("content-type", "application/json")
                        .body(Body::from("malformed-json"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(r.status(), status);
        }
    }
    let app: Router = rag::router(blinko_native::database_handle::DatabaseHandle::Postgres(
        pool.clone(),
    ))
    .layer(Extension(RequestContext::anonymous(Uuid::nil())));
    for path in ["search", "answer"] {
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/v2/rag/{path}"))
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let app: Router = rag::router(blinko_native::database_handle::DatabaseHandle::Postgres(
        pool,
    ))
    .layer(Extension(RequestContext::authenticated(
        Uuid::nil(),
        1,
        "user",
    )));
    for body in [
        r#"{"query":""}"#,
        r#"{"query":"test","top_k":99}"#,
        r#"{"query":"test","extra":1}"#,
    ] {
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/v2/rag/search")
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
}
