//! Faults after publication must not turn a committed object into an upload failure.
use async_trait::async_trait;
use blinko_core::{
    AppError,
    ports::storage::{ObjectStorage, StorageKey, StoragePutOptions},
};
use blinko_infra::storage::S3Storage;
use bytes::Bytes;
use futures_util::{
    StreamExt, TryStreamExt,
    stream::{self, BoxStream},
};
use object_store::{path::Path, *};
use std::{fmt, sync::Arc};

#[derive(Debug)]
struct CleanupFault {
    inner: memory::InMemory,
    fail_copy: bool,
}
impl fmt::Display for CleanupFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cleanup fault store")
    }
}
fn fault() -> Error {
    Error::Generic {
        store: "fault",
        source: "https://secret.invalid/?X-Amz-Signature=do-not-log".into(),
    }
}
#[async_trait]
impl ObjectStore for CleanupFault {
    async fn put_opts(&self, p: &Path, b: PutPayload, o: PutOptions) -> Result<PutResult> {
        self.inner.put_opts(p, b, o).await
    }
    async fn put_multipart_opts(
        &self,
        p: &Path,
        o: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(p, o).await
    }
    async fn get_opts(&self, p: &Path, o: GetOptions) -> Result<GetResult> {
        self.inner.get_opts(p, o).await
    }
    fn delete_stream(
        &self,
        paths: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        paths
            .map(|p| {
                p.and_then(|p| {
                    if p.as_ref().starts_with(".blinko-staging/") {
                        Err(fault())
                    } else {
                        panic!("unexpected final deletion: {p}")
                    }
                })
            })
            .boxed()
    }
    fn list(&self, p: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(p)
    }
    async fn list_with_delimiter(&self, p: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(p).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, o: CopyOptions) -> Result<()> {
        if self.fail_copy {
            return Err(fault());
        }
        self.inner.copy_opts(from, to, o).await
    }
}
fn key(s: &str) -> StorageKey {
    StorageKey::parse(s).unwrap()
}
fn body() -> blinko_core::ports::storage::StorageStream {
    Box::pin(stream::iter([Ok(Bytes::from_static(b"committed bytes"))]))
}

#[tokio::test]
async fn published_bytes_succeed_and_stage_remains_for_reconciliation() {
    let store = Arc::new(CleanupFault {
        inner: memory::InMemory::new(),
        fail_copy: false,
    });
    let storage = S3Storage::from_store(store.clone(), 1024);
    let metadata = storage
        .put(&key("final"), body(), StoragePutOptions::default())
        .await
        .expect("publication succeeded despite cleanup fault");
    assert_eq!(metadata.size, 15);
    assert_eq!(
        store
            .get(&Path::from("final"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        b"committed bytes"[..]
    );
    let stages: Vec<_> = store
        .list(Some(&Path::from(".blinko-staging")))
        .try_collect()
        .await
        .unwrap();
    assert_eq!(stages.len(), 1);
    assert_eq!(
        store
            .get(&stages[0].location)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        b"committed bytes"[..]
    );
    // A repeated upload still cannot overwrite the committed final object.
    assert!(matches!(
        storage
            .put(&key("final"), body(), StoragePutOptions::default())
            .await,
        Err(AppError::InvalidInput(_))
    ));
    assert_eq!(
        store
            .get(&Path::from("final"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        b"committed bytes"[..]
    );
}

#[tokio::test]
async fn failed_copy_and_aborted_stream_remain_errors_despite_cleanup_fault() {
    let store = Arc::new(CleanupFault {
        inner: memory::InMemory::new(),
        fail_copy: true,
    });
    let storage = S3Storage::from_store(store.clone(), 1024);
    let err = storage
        .put(&key("not-published"), body(), StoragePutOptions::default())
        .await
        .unwrap_err();
    assert!(!format!("{err:?}").contains("Signature"));
    assert!(matches!(
        store.head(&Path::from("not-published")).await,
        Err(Error::NotFound { .. })
    ));
    let broken = Box::pin(stream::iter([
        Ok(Bytes::from_static(b"partial")),
        Err(AppError::InvalidInput("broken stream".into())),
    ]));
    assert!(
        storage
            .put(&key("aborted"), broken, StoragePutOptions::default())
            .await
            .is_err()
    );
    assert!(matches!(
        store.head(&Path::from("aborted")).await,
        Err(Error::NotFound { .. })
    ));
    // Only the completed stage from failed publication is retained; abort leaves no object.
    assert_eq!(
        store
            .list(Some(&Path::from(".blinko-staging")))
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn cleanup_failure_still_transitions_attachment_to_ready_without_cleanup_job() {
    use blinko_core::{
        application::attachments::AttachmentService, domain::attachment::AttachmentUpload,
    };
    use blinko_infra::{
        attachments::PostgresAttachmentRepository, config::AppConfig, postgres::Database,
    };
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let name = format!("publication-{}", uuid::Uuid::new_v4());
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(name)
            .fetch_one(db.pool())
            .await
            .unwrap();
    let store = Arc::new(CleanupFault {
        inner: memory::InMemory::new(),
        fail_copy: false,
    });
    let storage = Arc::new(S3Storage::from_store(store.clone(), 1024));
    let service = AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(db.pool().clone())),
        storage,
    );
    let attachment = service
        .upload(
            owner.into(),
            &AttachmentUpload {
                name: "final.txt".into(),
                attachment_type: "text/plain".into(),
                note_id: None,
                expected_size: Some(15),
                metadata: None,
            },
            body(),
        )
        .await
        .unwrap();
    let state: String = sqlx::query_scalar("SELECT \"storageState\" FROM attachments WHERE id=$1")
        .bind(attachment.id as i32)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(state, "ready");
    let (_, mut object) = service.content(owner.into(), attachment.id).await.unwrap();
    assert_eq!(
        object.body.next().await.unwrap().unwrap(),
        b"committed bytes"[..]
    );
    assert_eq!(
        store
            .list(Some(&Path::from(".blinko-staging")))
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
            .len(),
        1
    );
    // No failure cleanup was scheduled for the published final object.
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE payload->>'attachment_id'=$1")
            .bind(attachment.id.to_string())
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(jobs, 0);
    sqlx::query("DELETE FROM attachments WHERE id=$1")
        .bind(attachment.id as i32)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM accounts WHERE id=$1")
        .bind(owner)
        .execute(db.pool())
        .await
        .unwrap();
}
