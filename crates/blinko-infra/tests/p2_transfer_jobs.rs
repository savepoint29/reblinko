use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    ports::attachments::AttachmentRepository,
    ports::storage::{
        ObjectStorage, StorageKey, StorageMetadata, StoragePutOptions, StorageRange, StorageStream,
        StoredObject,
    },
};
use blinko_infra::{
    attachments::{self, PostgresAttachmentRepository},
    config::AppConfig,
    jobs::{self, ClaimedJob},
    postgres::Database,
    resource_transfers::{self, TRANSFER_JOB, TransferHandler},
    storage::{LocalStorage, S3Profile, StorageRouter, save_profile},
    worker::JobHandler,
};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use sqlx::PgPool;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct InterruptAfterMove {
    inner: Arc<dyn ObjectStorage>,
    fail: AtomicBool,
}
#[async_trait]
impl ObjectStorage for InterruptAfterMove {
    fn key_for_path(&self, p: &str) -> AppResult<StorageKey> {
        self.inner.key_for_path(p)
    }
    async fn put(
        &self,
        k: &StorageKey,
        b: StorageStream,
        o: StoragePutOptions,
    ) -> AppResult<StorageMetadata> {
        self.inner.put(k, b, o).await
    }
    async fn get(&self, k: &StorageKey) -> AppResult<StoredObject> {
        self.inner.get(k).await
    }
    async fn get_range(&self, k: &StorageKey, r: StorageRange) -> AppResult<StoredObject> {
        self.inner.get_range(k, r).await
    }
    async fn move_object(&self, s: &StorageKey, t: &StorageKey) -> AppResult<()> {
        self.inner.move_object(s, t).await?;
        if self.fail.swap(false, Ordering::SeqCst) {
            return Err(AppError::Internal(
                "injected after source removal before catalog commit".into(),
            ));
        }
        Ok(())
    }
    async fn exists(&self, k: &StorageKey) -> AppResult<bool> {
        self.inner.exists(k).await
    }
    async fn delete(&self, k: &StorageKey) -> AppResult<bool> {
        self.inner.delete(k).await
    }
    async fn metadata(&self, k: &StorageKey) -> AppResult<StorageMetadata> {
        self.inner.metadata(k).await
    }
    async fn health(&self) -> AppResult<()> {
        self.inner.health().await
    }
}
async fn bytes(s: &dyn ObjectStorage, path: &str) -> Vec<u8> {
    let mut obj = s.get(&s.key_for_path(path).unwrap()).await.unwrap();
    let mut out = vec![];
    while let Some(c) = obj.body.next().await {
        out.extend_from_slice(&c.unwrap());
    }
    out
}
async fn claim(pool: &PgPool) -> ClaimedJob {
    let mut c = pool.acquire().await.unwrap();
    jobs::claim_next_job_for_kinds(&mut c, Duration::from_secs(600), &[TRANSFER_JOB.into()])
        .await
        .unwrap()
        .unwrap()
}
async fn succeed(pool: &PgPool, job: &ClaimedJob) {
    let mut c = pool.acquire().await.unwrap();
    assert!(jobs::mark_job_succeeded(&mut c, job.lease()).await.unwrap());
}
async fn counts(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM file_operations WHERE state='pending'")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires independently owned PostgreSQL DB and two isolated real MinIO buckets"]
async fn real_minio_jobs_preserve_identity_resume_and_enforce_revocation() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'superadmin') RETURNING id")
            .bind(format!("p2-transfer-{}", uuid::Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let n1: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('original body',$1) RETURNING id",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let n2: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,\"accountId\") VALUES('second body',$1) RETURNING id",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let root = std::env::temp_dir().join(format!("p2-jobs-{}", uuid::Uuid::new_v4()));
    let mut stores = BTreeMap::new();
    for (id, var) in [("transfer-a", "P2_BUCKET_A"), ("transfer-b", "P2_BUCKET_B")] {
        let p = S3Profile {
            id: id.into(),
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: std::env::var(var).unwrap(),
            region: "us-east-1".into(),
            access_key_id: "minioadmin".into(),
            secret_access_key: "minioadmin".into(),
            ..Default::default()
        };
        save_profile(pool, &p).await.unwrap();
        stores.insert(id.into(), Arc::new(p.build(1024 * 1024).unwrap()));
    }
    let storage: Arc<dyn ObjectStorage> = Arc::new(
        StorageRouter::new(
            Arc::new(LocalStorage::new(&root, 1024 * 1024)),
            stores,
            None,
            String::new(),
        )
        .unwrap(),
    );
    let path = format!("/api/file/源%25 空格-{}.bin", uuid::Uuid::new_v4());
    let key = storage.key_for_path(&path).unwrap();
    let payload = Bytes::from(vec![0x9b; 131077]);
    storage
        .put(
            &key,
            Box::pin(stream::iter([Ok(payload.clone())])),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    let id:i32=sqlx::query_scalar("INSERT INTO attachments(name,path,size,type,\"accountId\",\"noteId\") VALUES('original.bin',$1,$2,'application/octet-stream',$3,$4) RETURNING id").bind(&path).bind(payload.len() as i64).bind(owner).bind(n1).fetch_one(pool).await.unwrap();
    for note in [n1, n2] {
        sqlx::query("INSERT INTO note_attachments(note_id,attachment_id) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(note).bind(id).execute(pool).await.unwrap();
    }
    let repo = PostgresAttachmentRepository::new(pool.clone());
    let mut aliases = vec![path.clone()];
    for (index, target) in ["transfer-a", "transfer-b", "local"]
        .into_iter()
        .enumerate()
    {
        let preview =
            resource_transfers::preview(pool, storage.as_ref(), owner.into(), &[id.into()], target)
                .await
                .unwrap();
        assert_eq!(preview.bytes, payload.len() as u64);
        assert_eq!(preview.references, 2);
        assert!(
            resource_transfers::enqueue(
                pool,
                storage.as_ref(),
                owner.into(),
                &[id.into()],
                target,
                false,
                0
            )
            .await
            .is_err()
        );
        let jid = resource_transfers::enqueue(
            pool,
            storage.as_ref(),
            owner.into(),
            &[id.into()],
            target,
            true,
            0,
        )
        .await
        .unwrap();
        let mut job = claim(pool).await;
        assert_eq!(job.id, jid);
        if index == 0 {
            let faulty = Arc::new(InterruptAfterMove {
                inner: storage.clone(),
                fail: AtomicBool::new(true),
            });
            assert!(
                TransferHandler::new(pool.clone(), faulty)
                    .handle(&job)
                    .await
                    .is_err()
            );
            assert_eq!(counts(pool).await, 1);
            // Explicit exhausted-job retry preserves the issued journal/target.
            sqlx::query(
                "UPDATE jobs SET state='dead',lock_token=NULL,lease_expires_at=NULL WHERE id=$1",
            )
            .bind(jid)
            .execute(pool)
            .await
            .unwrap();
            assert!(
                resource_transfers::retry(pool, owner.into(), jid, 0, false)
                    .await
                    .is_err()
            );
            resource_transfers::retry(pool, owner.into(), jid, 0, true)
                .await
                .unwrap();
            let original_target = job.payload["items"][0]["target_path"].clone();
            job = claim(pool).await;
            assert_eq!(job.payload["items"][0]["target_path"], original_target);
            // Resume an already-issued journal; target exists and source was removed.
        }
        TransferHandler::new(pool.clone(), storage.clone())
            .handle(&job)
            .await
            .unwrap();
        assert_eq!(counts(pool).await, 0);
        let current = repo
            .find_owned(owner.into(), id.into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.id, i64::from(id));
        assert_eq!(current.name, "original.bin");
        assert_eq!(current.note_id, Some(n1.into()));
        assert_eq!(bytes(storage.as_ref(), &current.path).await, payload);
        for alias in &aliases {
            assert_eq!(
                repo.find_owned_by_path(owner.into(), alias)
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                i64::from(id)
            );
        }
        let memberships: Vec<i32> = sqlx::query_scalar(
            "SELECT note_id FROM note_attachments WHERE attachment_id=$1 ORDER BY note_id",
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(memberships, vec![n1, n2]);
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=$1")
                .bind(n1)
                .fetch_one(pool)
                .await
                .unwrap(),
            "original body"
        );
        let status = resource_transfers::status(pool, owner.into(), jid)
            .await
            .unwrap();
        assert_eq!(status["plan"]["completed"].as_array().unwrap().len(), 1);
        // Model lost progress checkpoint after catalog publication: replay carries
        // original empty completed list and must recognize the completed journal.
        if index == 1 {
            sqlx::query("UPDATE jobs SET payload=$2 WHERE id=$1")
                .bind(jid)
                .bind(job.payload.clone())
                .execute(pool)
                .await
                .unwrap();
        }
        // Replay after durable publication/progress is harmless.
        TransferHandler::new(pool.clone(), storage.clone())
            .handle(&job)
            .await
            .unwrap();
        succeed(pool, &job).await;
        aliases.push(current.path);
    }
    // A foreign object at a reserved destination is never overwritten/cleaned.
    let jid = resource_transfers::enqueue(
        pool,
        storage.as_ref(),
        owner.into(),
        &[id.into()],
        "transfer-a",
        true,
        0,
    )
    .await
    .unwrap();
    let job = claim(pool).await;
    let target = job.payload["items"][0]["target_path"].as_str().unwrap();
    storage
        .put(
            &storage.key_for_path(target).unwrap(),
            Box::pin(stream::iter([Ok(Bytes::from_static(b"foreign bytes"))])),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    assert!(
        TransferHandler::new(pool.clone(), storage.clone())
            .handle(&job)
            .await
            .is_err()
    );
    assert_eq!(bytes(storage.as_ref(), target).await, b"foreign bytes");
    let source = job.payload["items"][0]["source_path"].as_str().unwrap();
    assert_eq!(bytes(storage.as_ref(), source).await, payload);
    assert_eq!(counts(pool).await, 0);
    storage
        .delete(&storage.key_for_path(target).unwrap())
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET state='dead',lock_token=NULL,lease_expires_at=NULL WHERE id=$1")
        .bind(jid)
        .execute(pool)
        .await
        .unwrap();
    // Revoked queued jobs have not issued a relocation journal, so generic offline
    // recovery cannot execute them. Each case starts from the same owned object.
    for mode in ["role", "version", "recycle", "association"] {
        let version: i64 = sqlx::query_scalar("SELECT \"authVersion\" FROM accounts WHERE id=$1")
            .bind(owner)
            .fetch_one(pool)
            .await
            .unwrap();
        let jid = resource_transfers::enqueue(
            pool,
            storage.as_ref(),
            owner.into(),
            &[id.into()],
            "transfer-a",
            true,
            version,
        )
        .await
        .unwrap();
        let job = claim(pool).await;
        match mode {
            "role" => {
                sqlx::query("UPDATE accounts SET role='user' WHERE id=$1")
                    .bind(owner)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            "version" => {
                sqlx::query("UPDATE accounts SET \"authVersion\"=\"authVersion\"+1 WHERE id=$1")
                    .bind(owner)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            "recycle" => {
                sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
                    .bind(n2)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            _ => {
                sqlx::query("DELETE FROM note_attachments WHERE attachment_id=$1 AND note_id=$2")
                    .bind(id)
                    .bind(n2)
                    .execute(pool)
                    .await
                    .unwrap();
            }
        }
        let before = repo
            .find_owned(owner.into(), id.into())
            .await
            .unwrap()
            .unwrap()
            .path;
        assert!(
            TransferHandler::new(pool.clone(), storage.clone())
                .handle(&job)
                .await
                .is_err(),
            "{mode}"
        );
        assert_eq!(counts(pool).await, 0);
        assert_eq!(
            attachments::relocation::recover(pool, storage.as_ref(), false)
                .await
                .unwrap(),
            0
        );
        assert_eq!(bytes(storage.as_ref(), &before).await, payload);
        sqlx::query(
            "UPDATE jobs SET state='dead',lock_token=NULL,lease_expires_at=NULL WHERE id=$1",
        )
        .bind(jid)
        .execute(pool)
        .await
        .unwrap();
        match mode {
            "role" => {
                sqlx::query("UPDATE accounts SET role='superadmin' WHERE id=$1")
                    .bind(owner)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            "recycle" => {
                sqlx::query("UPDATE notes SET \"isRecycle\"=false WHERE id=$1")
                    .bind(n2)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            "association" => {
                sqlx::query("INSERT INTO note_attachments(note_id,attachment_id) VALUES($1,$2)")
                    .bind(n2)
                    .bind(id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            _ => {}
        }
    }
    let current = repo
        .find_owned(owner.into(), id.into())
        .await
        .unwrap()
        .unwrap();
    storage
        .delete(&storage.key_for_path(&current.path).unwrap())
        .await
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
    println!(
        "real MinIO Local→A→B→Local bytes, aliases, memberships, injected checkpoint recovery and 4 revocation paths verified"
    );
}
