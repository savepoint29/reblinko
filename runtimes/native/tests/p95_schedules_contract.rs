use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode},
};
use blinko_core::RequestContext;
use blinko_native::schedules_management;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;
#[tokio::test]
async fn routes_enforce_roles_and_reject_unknown_fields_without_database() {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgresql://unused@127.0.0.1:1/unused")
        .unwrap();
    for (context, expected) in [
        (
            RequestContext::anonymous(Uuid::nil()),
            StatusCode::UNAUTHORIZED,
        ),
        (
            RequestContext::authenticated(Uuid::nil(), 1, "user"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let app: Router =
            schedules_management::router(blinko_native::DatabaseHandle::Postgres(pool.clone()))
                .layer(Extension(context));
        for (method, path) in [
            ("GET", "/api/v2/schedules"),
            ("PUT", "/api/v2/schedules"),
            ("DELETE", "/api/v2/schedules/archiveBlinko"),
        ] {
            let req=Request::builder().method(method).uri(path).header("content-type","application/json").body(Body::from(r#"{"task":"archiveBlinko","enabled":true,"interval_seconds":86400,"archive_days":90}"#)).unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), expected);
        }
    }
    let app: Router =
        schedules_management::router(blinko_native::DatabaseHandle::Postgres(pool)).layer(
            Extension(RequestContext::authenticated(Uuid::nil(), 1, "superadmin")),
        );
    for body in [
        r#"{"task":"archiveBlinko","enabled":true,"interval_seconds":86400,"archive_days":90,"payload":{"ai":true}}"#,
        r#"{"task":"archiveBlinko","enabled":true,"interval_seconds":86400,"archive_days":90,"cron":"0 0 * * *"}"#,
    ] {
        let req = Request::builder()
            .method("PUT")
            .uri("/api/v2/schedules")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
}
