//! Owned disposable DB and random MinIO prefix only. Never migrate the supplied base DB.
use blinko_infra::{
    attachments::direct_upload::{self, Initiate},
    config::AppConfig,
    postgres::Database,
    storage::{S3Profile, save_profile},
};
use uuid::Uuid;
fn request(profile: &str, note: Option<i64>) -> Initiate {
    Initiate {
        name: "历史%25.txt".into(),
        size: 4,
        content_type: "text/plain".into(),
        note_id: note,
        profile_id: profile.into(),
    }
}
async fn put(
    g: &direct_upload::Grant,
    body: &'static [u8],
    wrong_mime: bool,
) -> reqwest::StatusCode {
    let mut r = reqwest::Client::new().put(&g.upload_url).body(body);
    for (k, v) in g.headers.as_object().unwrap() {
        r = r.header(k, v.as_str().unwrap());
    }
    if wrong_mime {
        r = r.header("Content-Type", "application/octet-stream");
    }
    r.send().await.expect("local PUT transport").status()
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and local MinIO"]
async fn direct_upload_lifecycle() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let database = Database::connect(&AppConfig::for_test(&url)).await.unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let actor: i32 = sqlx::query_scalar(
        "INSERT INTO accounts(name,role) VALUES('direct-owner','superadmin') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let note: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('direct test',$1) RETURNING id",
    )
    .bind(actor)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut profile = S3Profile {
        id: "direct".into(),
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: std::env::var("P2_BUCKET_A").expect("owned MinIO bucket fixture"),
        region: "us-east-1".into(),
        access_key_id: "minioadmin".into(),
        secret_access_key: "minioadmin".into(),
        upload_prefix: format!("p2-direct-{}", Uuid::new_v4()),
        ..Default::default()
    };
    save_profile(pool, &profile).await.unwrap();
    assert!(
        direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
            .await
            .is_err()
    );
    profile.direct_upload_enabled = true;
    save_profile(pool, &profile).await.unwrap();
    assert!(
        direct_upload::initiate(pool, actor.into(), request("direct", None), 3)
            .await
            .is_err()
    );
    let g = direct_upload::initiate(
        pool,
        actor.into(),
        request("direct", Some(note.into())),
        100,
    )
    .await
    .unwrap();
    let grace:f64=sqlx::query_scalar("SELECT extract(epoch FROM cleanup_after-expires_at)::float8 FROM direct_upload_sessions WHERE id=$1").bind(g.session_id).fetch_one(pool).await.unwrap();
    assert!(grace >= 600.0);
    let parsed = url::Url::parse(&g.upload_url).unwrap();
    let query: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
    assert_eq!(query["X-Amz-Expires"], "300");
    assert_eq!(
        query["X-Amz-SignedHeaders"],
        "content-length;content-type;host;if-none-match;x-amz-meta-blinko-session"
    );
    assert_eq!(put(&g, b"five!", false).await.as_u16(), 403);
    assert_eq!(put(&g, b"data", true).await.as_u16(), 403);
    for omit in ["If-None-Match", "x-amz-meta-blinko-session"] {
        let mut r = reqwest::Client::new().put(&g.upload_url).body("data");
        for (key, value) in g.headers.as_object().unwrap() {
            if key != omit {
                r = r.header(key, value.as_str().unwrap());
            }
        }
        let status = r
            .send()
            .await
            .expect("negative PUT transport")
            .status()
            .as_u16();
        assert!(matches!(status, 400 | 403));
    }
    assert!(put(&g, b"data", false).await.is_success());
    assert_eq!(put(&g, b"evil", false).await.as_u16(), 412);
    assert!(
        direct_upload::complete(pool, actor as i64 + 1, g.session_id)
            .await
            .is_err()
    );
    let (stage_before, final_before): (String, String) =
        sqlx::query_as("SELECT stage_key,final_key FROM direct_upload_sessions WHERE id=$1")
            .bind(g.session_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let original_store =
        blinko_infra::storage::direct_upload::DirectUploadStorage::new(&profile).unwrap();
    assert!(
        original_store
            .exists(&stage_before)
            .await
            .expect("original SDK stage HEAD")
    );
    assert!(
        !original_store
            .exists(&final_before)
            .await
            .expect("original SDK missing final HEAD")
    );
    original_store
        .verify(&stage_before, g.session_id, 4, "text/plain")
        .await
        .expect("original SDK stage GET");
    let pinned_secret: String = sqlx::query_scalar(
        "SELECT profile_snapshot->>'secret_access_key' FROM direct_upload_sessions WHERE id=$1",
    )
    .bind(g.session_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(pinned_secret == "minioadmin");
    // Profile credentials rotate after reservation; session must keep original snapshot.
    profile.secret_access_key = "rotated-invalid-for-minio".into();
    save_profile(pool, &profile).await.unwrap();
    let (a, b) = tokio::join!(
        direct_upload::complete(pool, actor.into(), g.session_id),
        direct_upload::complete(pool, actor.into(), g.session_id)
    );
    let a = a.unwrap();
    assert_eq!(a.attachment_id, b.unwrap().attachment_id);
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM note_attachments WHERE note_id=$1 AND attachment_id=$2)",
    )
    .bind(note)
    .bind(g.attachment_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(linked);
    let completed = direct_upload::complete(pool, actor.into(), g.session_id)
        .await
        .unwrap();
    assert_eq!(a.path, completed.path);
    let renamed_path = format!("/api/storage/direct/renamed-{}", Uuid::new_v4());
    sqlx::query("UPDATE attachments SET path=$2 WHERE id=$1")
        .bind(g.attachment_id)
        .bind(&renamed_path)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        direct_upload::complete(pool, actor.into(), g.session_id)
            .await
            .expect("completed receipt remains idempotent after relocation")
            .path,
        renamed_path
    );
    sqlx::query("UPDATE attachments SET path=$2 WHERE id=$1")
        .bind(g.attachment_id)
        .bind(&a.path)
        .execute(pool)
        .await
        .unwrap();
    direct_upload::abort(pool, actor.into(), g.session_id)
        .await
        .unwrap();
    assert!(
        direct_upload::complete(pool, actor.into(), g.session_id)
            .await
            .is_ok()
    );
    profile.secret_access_key = "minioadmin".into();
    save_profile(pool, &profile).await.unwrap();
    // Crash after final PutObject, before catalog publication; metatag receipt recovers.
    let recovery = direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
        .await
        .unwrap();
    assert!(put(&recovery, b"data", false).await.is_success());
    let (stage, final_key): (String, String) =
        sqlx::query_as("SELECT stage_key,final_key FROM direct_upload_sessions WHERE id=$1")
            .bind(recovery.session_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let store = blinko_infra::storage::direct_upload::DirectUploadStorage::new(&profile).unwrap();
    store
        .publish(&stage, &final_key, recovery.session_id, 4, "text/plain")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE direct_upload_sessions SET expires_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(recovery.session_id)
    .execute(pool)
    .await
    .unwrap();
    assert!(
        direct_upload::complete(pool, actor.into(), recovery.session_id)
            .await
            .is_ok()
    );
    // Revoked note ownership rejects complete despite a successful direct PUT.
    let revoked = direct_upload::initiate(
        pool,
        actor.into(),
        request("direct", Some(note.into())),
        100,
    )
    .await
    .unwrap();
    assert!(put(&revoked, b"data", false).await.is_success());
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        direct_upload::complete(pool, actor.into(), revoked.session_id)
            .await
            .is_err()
    );
    direct_upload::abort(pool, actor.into(), revoked.session_id)
        .await
        .unwrap();
    let expired = direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
        .await
        .unwrap();
    assert!(put(&expired, b"data", false).await.is_success());
    sqlx::query(
        "UPDATE direct_upload_sessions SET expires_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(expired.session_id)
    .execute(pool)
    .await
    .unwrap();
    assert!(
        direct_upload::complete(pool, actor.into(), expired.session_id)
            .await
            .is_err()
    );
    // Sweep only owned stages using real registered handler; force logical due time,
    // keep ordinary successful stages until their original signed URL expires.
    use blinko_infra::{jobs::ClaimedJob, worker::JobHandler};
    let cleanup = direct_upload::CleanupHandler { pool: pool.clone() };
    sqlx::query(
        "UPDATE direct_upload_sessions SET cleanup_after=now()-interval '1 second' WHERE id=$1",
    )
    .bind(expired.session_id)
    .execute(pool)
    .await
    .unwrap();
    cleanup
        .handle(&ClaimedJob {
            id: 1,
            kind: direct_upload::CLEANUP_JOB.into(),
            payload: serde_json::json!({"session_id":expired.session_id}),
            payload_version: 1,
            attempts: 1,
            max_attempts: 5,
            lock_token: Uuid::new_v4(),
            lease_generation: 1,
            lease_expires_at_millis: 0,
        })
        .await
        .unwrap();
    let state: String = sqlx::query_scalar("SELECT state FROM direct_upload_sessions WHERE id=$1")
        .bind(expired.session_id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(state, "expired");
    // Completed replay remains valid after cleanup scrubs the credential snapshot.
    sqlx::query("UPDATE notes SET \"isRecycle\"=false WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE direct_upload_sessions SET cleanup_after=now()-interval '1 second' WHERE id=$1",
    )
    .bind(g.session_id)
    .execute(pool)
    .await
    .unwrap();
    cleanup
        .handle(&ClaimedJob {
            id: 3,
            kind: direct_upload::CLEANUP_JOB.into(),
            payload: serde_json::json!({"session_id":g.session_id}),
            payload_version: 1,
            attempts: 1,
            max_attempts: 5,
            lock_token: Uuid::new_v4(),
            lease_generation: 1,
            lease_expires_at_millis: 0,
        })
        .await
        .unwrap();
    let retained: bool = sqlx::query_scalar(
        "SELECT profile_snapshot ? 'secret_access_key' FROM direct_upload_sessions WHERE id=$1",
    )
    .bind(g.session_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!retained);
    assert!(
        direct_upload::complete(pool, actor.into(), g.session_id)
            .await
            .is_ok()
    );
    // A retained cleanup receipt must not prevent the normal attachment delete job
    // from removing its catalog row after object deletion.
    store.cleanup(&final_before).await.unwrap();
    sqlx::query("DELETE FROM attachments WHERE id=$1")
        .bind(g.attachment_id)
        .execute(pool)
        .await
        .expect("direct receipts must not block catalog deletion");
    let receipt_kept: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM direct_upload_sessions WHERE id=$1 AND cleanup_done)",
    )
    .bind(g.session_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(receipt_kept);
    // A same-size foreign final with a different receipt is never accepted/overwritten.
    let foreign = direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
        .await
        .unwrap();
    assert!(put(&foreign, b"data", false).await.is_success());
    let (foreign_stage, foreign_key): (String, String) =
        sqlx::query_as("SELECT stage_key,final_key FROM direct_upload_sessions WHERE id=$1")
            .bind(foreign.session_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let other = Uuid::new_v4();
    store
        .publish(&foreign_stage, &foreign_key, other, 4, "text/plain")
        .await
        .unwrap();
    assert!(
        direct_upload::complete(pool, actor.into(), foreign.session_id)
            .await
            .is_err()
    );
    assert!(
        store
            .verify(&foreign_key, other, 4, "text/plain")
            .await
            .is_ok()
    );
    // Maintenance prevents session reservation before any upload capability is issued.
    let barrier = blinko_infra::maintenance::Maintenance::new(pool)
        .exclusive()
        .await
        .unwrap();
    assert!(
        direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
            .await
            .is_err()
    );
    barrier.rollback().await.unwrap();
    // Actual Chromium File body must supply the signed Content-Length itself.
    let browser = direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
        .await
        .unwrap();
    // The backend gate also runs on machines without Node/browser packages.
    // Actual Chromium is an explicit acceptance step, also covered by app E2E.
    if std::env::var("BLINKO_DIRECT_BROWSER_TEST").as_deref() == Ok("1") {
        let grant_path =
            std::env::temp_dir().join(format!("p2-direct-browser-{}.json", Uuid::new_v4()));
        {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&grant_path).unwrap();
            file.write_all(serde_json::to_string(&browser).unwrap().as_bytes())
                .unwrap();
        }
        let status = std::process::Command::new("node")
            .env(
                "BLINKO_PLAYWRIGHT_MODULE",
                std::env::var("BLINKO_PLAYWRIGHT_MODULE").unwrap_or_else(|_| {
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../web/node_modules/playwright")
                        .to_string_lossy()
                        .into_owned()
                }),
            )
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/p2-direct-browser.cjs"
            ))
            .arg(&grant_path)
            .status()
            .unwrap();
        std::fs::remove_file(grant_path).unwrap();
        assert!(status.success());
    } else {
        assert!(put(&browser, b"data", false).await.is_success());
    }
    assert!(
        direct_upload::complete(pool, actor.into(), browser.session_id)
            .await
            .is_ok()
    );
    // Revocation after final publication must retire only verified session bytes.
    sqlx::query("UPDATE notes SET \"isRecycle\"=false WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    let lost = direct_upload::initiate(
        pool,
        actor.into(),
        request("direct", Some(note.into())),
        100,
    )
    .await
    .unwrap();
    assert!(put(&lost, b"data", false).await.is_success());
    let (lost_stage, lost_final): (String, String) =
        sqlx::query_as("SELECT stage_key,final_key FROM direct_upload_sessions WHERE id=$1")
            .bind(lost.session_id)
            .fetch_one(pool)
            .await
            .unwrap();
    store
        .publish(&lost_stage, &lost_final, lost.session_id, 4, "text/plain")
        .await
        .unwrap();
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE direct_upload_sessions SET cleanup_after=now()-interval '1 second' WHERE id=$1",
    )
    .bind(lost.session_id)
    .execute(pool)
    .await
    .unwrap();
    let job = ClaimedJob {
        id: 2,
        kind: direct_upload::CLEANUP_JOB.into(),
        payload: serde_json::json!({"session_id":lost.session_id}),
        payload_version: 1,
        attempts: 1,
        max_attempts: 5,
        lock_token: Uuid::new_v4(),
        lease_generation: 1,
        lease_expires_at_millis: 0,
    };
    assert!(cleanup.handle(&job).await.is_err());
    cleanup.handle(&job).await.unwrap();
    assert!(!store.exists(&lost_final).await.unwrap());
    // Independent cleanup evidence survives deleted accounts/catalog rows, but
    // cannot authorize deletion after a resource is rebound to another owner.
    for tombstone in ["account", "catalog", "rebound"] {
        let victim: i32 =
            sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
                .bind(format!("direct-tombstone-{}", Uuid::new_v4()))
                .fetch_one(pool)
                .await
                .unwrap();
        let grant = direct_upload::initiate(pool, victim.into(), request("direct", None), 100)
            .await
            .unwrap();
        assert!(put(&grant, b"data", false).await.is_success());
        let (stage, key): (String, String) =
            sqlx::query_as("SELECT stage_key,final_key FROM direct_upload_sessions WHERE id=$1")
                .bind(grant.session_id)
                .fetch_one(pool)
                .await
                .unwrap();
        store
            .publish(&stage, &key, grant.session_id, 4, "text/plain")
            .await
            .unwrap();
        match tombstone {
            "account" => {
                sqlx::query("DELETE FROM accounts WHERE id=$1")
                    .bind(victim)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            "catalog" => {
                sqlx::query("DELETE FROM attachments WHERE id=$1")
                    .bind(grant.attachment_id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            _ => {
                sqlx::query("UPDATE attachments SET \"accountId\"=$2 WHERE id=$1")
                    .bind(grant.attachment_id)
                    .bind(actor)
                    .execute(pool)
                    .await
                    .unwrap();
            }
        }
        sqlx::query(
            "UPDATE direct_upload_sessions SET cleanup_after=now()-interval '1 second' WHERE id=$1",
        )
        .bind(grant.session_id)
        .execute(pool)
        .await
        .unwrap();
        let job = ClaimedJob {
            id: 4,
            kind: direct_upload::CLEANUP_JOB.into(),
            payload: serde_json::json!({"session_id":grant.session_id}),
            payload_version: 1,
            attempts: 1,
            max_attempts: 5,
            lock_token: Uuid::new_v4(),
            lease_generation: 1,
            lease_expires_at_millis: 0,
        };
        assert!(cleanup.handle(&job).await.is_err());
        if tombstone == "rebound" {
            assert!(cleanup.handle(&job).await.is_err());
            assert!(store.exists(&key).await.unwrap());
            assert!(store.exists(&stage).await.unwrap());
        } else {
            cleanup.handle(&job).await.expect(
                "deleted owner/catalog must not strand verified publication or credentials",
            );
            assert!(!store.exists(&key).await.unwrap());
            assert!(!store.exists(&stage).await.unwrap());
            let scrubbed:bool=sqlx::query_scalar("SELECT cleanup_done AND NOT(profile_snapshot ? 'secret_access_key') FROM direct_upload_sessions WHERE id=$1").bind(grant.session_id).fetch_one(pool).await.unwrap();
            assert!(scrubbed);
        }
    }
    // Quota is durable and serialized per owner.
    for _ in 0..9 {
        let _ = direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
            .await
            .unwrap();
    }
    assert!(
        direct_upload::initiate(pool, actor.into(), request("direct", None), 100)
            .await
            .is_err()
    );
    // Delete this test's remaining random stages and final objects only.
    let keys: Vec<(String, String)> =
        sqlx::query_as("SELECT stage_key,final_key FROM direct_upload_sessions")
            .fetch_all(pool)
            .await
            .unwrap();
    for (stage, final_key) in keys {
        store.cleanup(&stage).await.unwrap();
        store.cleanup(&final_key).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and local MinIO"]
async fn restored_sessions_never_contact_original_destination() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let actor: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("restore-direct-{}", Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let profile = S3Profile {
        id: "restore-direct".into(),
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: std::env::var("P2_BUCKET_A").unwrap(),
        region: "us-east-1".into(),
        access_key_id: "minioadmin".into(),
        secret_access_key: "minioadmin".into(),
        direct_upload_enabled: true,
        ..Default::default()
    };
    save_profile(pool, &profile).await.unwrap();
    let grant = direct_upload::initiate(pool, actor.into(), request("restore-direct", None), 100)
        .await
        .unwrap();
    assert!(put(&grant, b"data", false).await.is_success());
    let (stage, key): (String, String) =
        sqlx::query_as("SELECT stage_key,final_key FROM direct_upload_sessions WHERE id=$1")
            .bind(grant.session_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let source = blinko_infra::storage::direct_upload::DirectUploadStorage::new(&profile).unwrap();
    let mut target = profile.clone();
    target.bucket = std::env::var("P2_BUCKET_B").unwrap();
    sqlx::query("UPDATE storage_profiles SET identity=$2,config=$3 WHERE id=$1")
        .bind(&target.id)
        .bind(target.identity().unwrap())
        .bind(serde_json::to_value(&target).unwrap())
        .execute(pool)
        .await
        .unwrap();
    assert!(
        direct_upload::complete(pool, actor.into(), grant.session_id)
            .await
            .is_err(),
        "restored session must not publish into original bucket"
    );
    assert!(!source.exists(&key).await.unwrap());
    assert!(source.exists(&stage).await.unwrap());
    sqlx::query(
        "UPDATE direct_upload_sessions SET cleanup_after=now()-interval '1 second' WHERE id=$1",
    )
    .bind(grant.session_id)
    .execute(pool)
    .await
    .unwrap();
    use blinko_infra::{jobs::ClaimedJob, worker::JobHandler};
    let handler = direct_upload::CleanupHandler { pool: pool.clone() };
    let job = ClaimedJob {
        id: 8,
        kind: direct_upload::CLEANUP_JOB.into(),
        payload: serde_json::json!({"session_id":grant.session_id}),
        payload_version: 1,
        attempts: 1,
        max_attempts: 5,
        lock_token: Uuid::new_v4(),
        lease_generation: 1,
        lease_expires_at_millis: 0,
    };
    assert!(handler.handle(&job).await.is_err());
    assert!(
        source.exists(&stage).await.unwrap(),
        "restored cleanup must not delete original stage"
    );
    let mut tx = pool.begin().await.unwrap();
    direct_upload::fence_after_restore(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    handler
        .handle(&job)
        .await
        .expect("fenced cleanup is a no-op");
    assert!(source.exists(&stage).await.unwrap());
    assert!(!source.exists(&key).await.unwrap());
    let sanitized:bool=sqlx::query_scalar("SELECT cleanup_done AND state='expired' AND NOT(profile_snapshot ? 'secret_access_key') FROM direct_upload_sessions WHERE id=$1").bind(grant.session_id).fetch_one(pool).await.unwrap();
    assert!(sanitized);
    let state: String = sqlx::query_scalar("SELECT \"storageState\" FROM attachments WHERE id=$1")
        .bind(grant.attachment_id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(state, "failed");
    let replayable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind=$1 AND state IN ('pending','running')",
    )
    .bind(direct_upload::CLEANUP_JOB)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(replayable, 0);
}
