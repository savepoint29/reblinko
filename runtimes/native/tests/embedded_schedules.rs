//! Interval schedules on the embedded engine, through the routes an operator uses.
//!
//! The storage rules are unit-tested in `sqlite::schedules_management` and the tick is
//! tested in `sqlite::scheduler`. What neither of those proves is that the row the
//! route writes is a row the tick can see: those are two different modules reading the
//! same table, and a column renamed on one side would leave both suites green while
//! the schedule never fires. That gap is what this file closes.
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use blinko_core::RequestContext;
use blinko_infra::sqlite::{database::SqliteDatabase, scheduler};
use blinko_native::{database_handle::DatabaseHandle, schedules_management};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const OWNER: i64 = 1;

async fn fixture(role: &str) -> (Router, SqliteDatabase) {
    let directory = std::env::temp_dir().join(format!("blinko-sched-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let database = SqliteDatabase::open(directory.join("sched.db").to_string_lossy().as_ref())
        .await
        .expect("opens");
    let app = schedules_management::router(DatabaseHandle::Sqlite(database.pool().clone())).layer(
        Extension(RequestContext::authenticated(
            uuid::Uuid::nil(),
            OWNER,
            role,
        )),
    );
    (app, database)
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |value| {
            Body::from(serde_json::to_vec(&value).expect("serializes"))
        }))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

fn schedule(interval: i64, days: i32) -> Value {
    json!({
        "task": "archiveBlinko",
        "interval_seconds": interval,
        "enabled": true,
        "archive_days": days,
    })
}

#[tokio::test]
async fn schedules_round_trip_through_the_routes() {
    let (app, _database) = fixture("superadmin").await;

    let (status, body) = send(&app, "GET", "/api/v2/schedules", None).await;
    assert_eq!(status, StatusCode::OK, "got {body}");
    assert_eq!(body, json!([]), "a fresh instance has no schedules");

    let (status, created) = send(&app, "PUT", "/api/v2/schedules", Some(schedule(86400, 30))).await;
    assert_eq!(status, StatusCode::OK, "got {created}");
    assert_eq!(created["task"], json!("archiveBlinko"));
    assert_eq!(created["archive_days"], json!(30));
    assert_eq!(created["enabled"], json!(true));
    let id = created["id"].as_i64().expect("id");
    assert!(
        created["next_run_at"]
            .as_str()
            .is_some_and(|value| value.contains('T')),
        "the contract carries a timestamp string: {created}"
    );

    let (status, list) = send(&app, "GET", "/api/v2/schedules", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().map(Vec::len), Some(1), "got {list}");

    let (status, updated) = send(&app, "PUT", "/api/v2/schedules", Some(schedule(86400, 45))).await;
    assert_eq!(status, StatusCode::OK, "got {updated}");
    assert_eq!(updated["id"], json!(id), "an upsert keeps the row");
    assert_eq!(updated["archive_days"], json!(45));

    let (status, _) = send(&app, "DELETE", "/api/v2/schedules/archiveBlinko", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = send(&app, "GET", "/api/v2/schedules", None).await;
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn unknown_fields_and_tasks_are_refused() {
    let (app, _database) = fixture("superadmin").await;
    let mut body = schedule(86400, 30);
    body["cron"] = json!("0 0 * * *");
    let (status, _) = send(&app, "PUT", "/api/v2/schedules", Some(body)).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "an unknown field is not silently ignored"
    );

    let mut body = schedule(86400, 30);
    body["task"] = json!("somethingElse");
    let (status, _) = send(&app, "PUT", "/api/v2/schedules", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = send(&app, "DELETE", "/api/v2/schedules/somethingElse", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn non_admins_cannot_read_or_write_schedules() {
    let (app, _database) = fixture("user").await;
    for (method, uri, body) in [
        ("GET", "/api/v2/schedules", None),
        ("PUT", "/api/v2/schedules", Some(schedule(86400, 30))),
        ("DELETE", "/api/v2/schedules/archiveBlinko", None),
    ] {
        let (status, _) = send(&app, method, uri, body).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {uri} must require an administrator"
        );
    }
}

/// The pair the two modules have to agree on: a schedule written by the route must be
/// claimed by the tick, with the payload the handler validates.
#[tokio::test]
async fn a_saved_schedule_becomes_a_job_on_the_next_tick() {
    let (app, database) = fixture("superadmin").await;
    send(&app, "PUT", "/api/v2/schedules", Some(schedule(86400, 30))).await;

    // The route schedules the first run one interval out; moving the due instant back
    // is the same thing as waiting a day, without the test taking a day.
    sqlx::query::<sqlx::Sqlite>(r#"UPDATE "job_schedules" SET "next_run_at"=0"#)
        .execute(database.pool())
        .await
        .expect("due now");

    let tick = scheduler::scheduler_tick(database.pool(), scheduler::SchedulerConfig::default())
        .await
        .expect("tick");
    assert_eq!(
        tick,
        scheduler::SchedulerTick::Leader {
            schedules_enqueued: 1,
            expired_jobs_dead: 0,
        },
        "one due schedule, one job"
    );

    let (kind, payload): (String, String) =
        sqlx::query_as::<_, (String, String)>(r#"SELECT "kind","payload" FROM "jobs""#)
            .fetch_one(database.pool())
            .await
            .expect("job");
    assert_eq!(kind, "scheduled.archive");
    let payload: Value = serde_json::from_str(&payload).expect("payload is json");
    assert_eq!(
        payload,
        json!({"archive_days": 30}),
        "the handler rejects any other payload shape"
    );

    // The tick advanced the schedule, so a second tick with nothing due enqueues
    // nothing - a duplicate here would archive on every poll.
    let again = scheduler::scheduler_tick(database.pool(), scheduler::SchedulerConfig::default())
        .await
        .expect("second tick");
    assert_eq!(
        again,
        scheduler::SchedulerTick::Leader {
            schedules_enqueued: 0,
            expired_jobs_dead: 0,
        }
    );
}
