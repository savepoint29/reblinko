use blinko_core::{
    ActorContext, AppError,
    application::schedules::{ScheduleInput, SchedulesService},
};
use blinko_infra::{
    config::AppConfig,
    postgres::Database,
    scheduler::{SchedulerConfig, scheduler_tick},
    schedules_management::{Repository, register},
    worker::{JobHandlerRegistry, WorkerConfig, WorkerTick, worker_tick},
};
use sqlx::PgPool;
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn schedules_are_persisted_allowlisted_admin_only_and_execute_real_archive() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let service = SchedulesService::new(Arc::new(Repository::new(pool.clone())));
    let admin = ActorContext {
        account_id: 1,
        role: "superadmin".into(),
    };
    let user = ActorContext {
        account_id: 2,
        role: "user".into(),
    };
    let mut input = ScheduleInput {
        task: "archiveBlinko".into(),
        interval_seconds: 86400,
        enabled: true,
        archive_days: 30,
    };
    assert!(matches!(
        service.list(&user).await,
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        service.upsert(&user, &input).await,
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        service.delete(&user, "archiveBlinko").await,
        Err(AppError::Forbidden(_))
    ));
    input.task = "rebuildEmbedding".into();
    assert!(service.upsert(&admin, &input).await.is_err());
    input.task = "archiveBlinko".into();
    input.interval_seconds = 0;
    assert!(service.upsert(&admin, &input).await.is_err());
    input.interval_seconds = 86400;
    input.archive_days = 0;
    assert!(service.upsert(&admin, &input).await.is_err());
    input.archive_days = 30;
    let s = service.upsert(&admin, &input).await.unwrap();
    let restarted = SchedulesService::new(Arc::new(Repository::new(pool.clone())));
    assert_eq!(restarted.list(&admin).await.unwrap(), vec![s.clone()]);
    sqlx::query("INSERT INTO job_schedules(name,job_kind,interval_seconds,enabled,next_run_at)VALUES('private.ai','rag.test',60,false,now())").execute(pool).await.unwrap();
    assert_eq!(service.list(&admin).await.unwrap().len(), 1);
    input.enabled = false;
    service.upsert(&admin, &input).await.unwrap();
    sqlx::query("UPDATE job_schedules SET next_run_at=now()-interval '1 minute' WHERE id=$1")
        .bind(s.id)
        .execute(pool)
        .await
        .unwrap();
    scheduler_tick(pool, SchedulerConfig::default())
        .await
        .unwrap();
    assert_eq!(count(pool, "scheduled.archive").await, 0);
    input.enabled = true;
    service.upsert(&admin, &input).await.unwrap();
    let owner:i32=sqlx::query_scalar("INSERT INTO accounts(name,password,role)VALUES('schedule-owner','unused','user')RETURNING id").fetch_one(pool).await.unwrap();
    let other:i32=sqlx::query_scalar("INSERT INTO accounts(name,password,role)VALUES('schedule-other','unused','user')RETURNING id").fetch_one(pool).await.unwrap();
    for (account, kind, recycle, old) in [
        (owner, 0, false, true),
        (other, 0, false, true),
        (owner, 1, false, true),
        (owner, 0, true, true),
        (owner, 0, false, false),
    ] {
        sqlx::query("INSERT INTO notes(content,type,\"accountId\",\"isRecycle\",\"createdAt\")VALUES('scheduled',$1,$2,$3,CASE WHEN $4 THEN now()-interval '40 days' ELSE now() END)").bind(kind).bind(account).bind(recycle).bind(old).execute(pool).await.unwrap();
    }
    sqlx::query("UPDATE job_schedules SET next_run_at=now()-interval '1 minute' WHERE id=$1")
        .bind(s.id)
        .execute(pool)
        .await
        .unwrap();
    scheduler_tick(pool, SchedulerConfig::default())
        .await
        .unwrap();
    scheduler_tick(pool, SchedulerConfig::default())
        .await
        .unwrap();
    assert_eq!(count(pool, "scheduled.archive").await, 1);
    let mut registry = JobHandlerRegistry::new();
    register(&mut registry, pool.clone()).unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, WorkerConfig::default())
            .await
            .unwrap(),
        WorkerTick::Succeeded(_)
    ));
    let archived: i64 = sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"isArchived\"")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(archived, 2);
    // Worker rejects malformed, arbitrary payloads without note mutations.
    sqlx::query("INSERT INTO jobs(kind,payload,max_attempts)VALUES('scheduled.archive','{\"archive_days\":30,\"ai\":true}',1)").execute(pool).await.unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, WorkerConfig::default())
            .await
            .unwrap(),
        WorkerTick::Retried(_) | WorkerTick::Dead(_)
    ));
    let archived_after_invalid: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notes WHERE \"isArchived\"")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(archived_after_invalid, 2);
    // A subsequent valid archive run leaves already-archived notes untouched.
    sqlx::query(
        "INSERT INTO jobs(kind,payload) VALUES('scheduled.archive','{\"archive_days\":30}')",
    )
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        worker_tick(pool, &registry, WorkerConfig::default())
            .await
            .unwrap(),
        WorkerTick::Succeeded(_)
    ));
    service.delete(&admin, "archiveBlinko").await.unwrap();
    assert!(service.list(&admin).await.unwrap().is_empty());
    let preserved: i64 =
        sqlx::query_scalar("SELECT count(*)FROM job_schedules WHERE name='private.ai'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(preserved, 1);
}
async fn count(pool: &PgPool, kind: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind=$1")
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap()
}
