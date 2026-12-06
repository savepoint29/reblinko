//! Explicit, durable diagnostics. Never inspect or delete an existing user object.
use super::{S3Profile, load_profiles};
use blinko_core::{
    AppError, AppResult,
    ports::storage::{ObjectStorage, StorageKey, StorageRange},
};
use bytes::Bytes;
use futures_util::StreamExt;
use object_store::ObjectStore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
fn db(_: sqlx::Error) -> AppError {
    AppError::unavailable("storage diagnostics", "database operation failed")
}
async fn bytes(mut object: blinko_core::ports::storage::StoredObject) -> AppResult<Vec<u8>> {
    let mut result = Vec::new();
    while let Some(chunk) = object.body.next().await {
        result.extend_from_slice(&chunk?);
        if result.len() > 4096 {
            return Err(AppError::Internal("probe size mismatch".into()));
        }
    }
    Ok(result)
}
pub async fn probe(pool: &PgPool, profile: &S3Profile) -> AppResult<Value> {
    let id = uuid::Uuid::new_v4();
    let key = StorageKey::parse(format!("blinko-diagnostics/{id}/probe.bin"))?;
    // Persist the exact random target before any remote mutation, including failures.
    sqlx::query("INSERT INTO storage_diagnostic_probes(id,profile,object_key) VALUES($1,$2,$3)")
        .bind(id)
        .bind(&profile.id)
        .bind(key.as_str())
        .execute(pool)
        .await
        .map_err(db)?;
    let store = profile.build(4096)?;
    let payload = Bytes::from(format!("blinko-storage-probe:{id}"));
    let mut steps = json!({"configuration":"passed","bucket_access":"skipped","write":"skipped","read":"skipped","hash":"skipped","range":"skipped","delete":"skipped","cleanup":"pending"});
    let raw = profile.build_store()?;
    let prefix = object_store::path::Path::from(format!("blinko-diagnostics/{id}/"));
    steps["bucket_access"] = json!(match raw.list(Some(&prefix)).next().await {
        None | Some(Ok(_)) => "passed",
        Some(Err(object_store::Error::PermissionDenied { .. })) => "permission_denied",
        Some(Err(object_store::Error::NotSupported { .. })) => "unsupported",
        Some(Err(_)) => "connection_failed",
    });
    let write = raw
        .put_opts(
            &object_store::path::Path::from(key.as_str()),
            payload.clone().into(),
            object_store::PutOptions {
                mode: object_store::PutMode::Create,
                ..Default::default()
            },
        )
        .await
        .is_ok();
    steps["write"] = json!(if write { "passed" } else { "failed" });
    sqlx::query("UPDATE storage_diagnostic_probes SET result=$2,updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(&steps)
        .execute(pool)
        .await
        .map_err(db)?;
    if write {
        match store.get(&key).await {
            Ok(object) => match bytes(object).await {
                Ok(actual) => {
                    steps["read"] = json!("passed");
                    steps["hash"] = json!(if Sha256::digest(&actual) == Sha256::digest(&payload) {
                        "passed"
                    } else {
                        "failed"
                    });
                }
                Err(_) => steps["read"] = json!("failed"),
            },
            Err(_) => steps["read"] = json!("failed"),
        }
        steps["range"] = json!(if match store
            .get_range(
                &key,
                StorageRange {
                    start: 1,
                    end_inclusive: 4
                }
            )
            .await
        {
            Ok(object) => bytes(object).await.is_ok_and(|v| v == payload[1..5]),
            Err(_) => false,
        } {
            "passed"
        } else {
            "failed"
        });
    }
    // PUT can fail after the server accepted bytes. Always attempt cleanup of our random key.
    let owned = match store.get(&key).await {
        Ok(object) => bytes(object).await.is_ok_and(|actual| actual == payload),
        Err(AppError::NotFound(_)) => true,
        Err(_) => false,
    };
    let cleanup = owned
        && store.delete(&key).await.is_ok()
        && store.exists(&key).await.is_ok_and(|exists| !exists);
    steps["delete"] = json!(if cleanup { "passed" } else { "failed" });
    steps["cleanup"] = json!(if cleanup { "complete" } else { "failed" });
    let success = write
        && steps["read"] == "passed"
        && steps["hash"] == "passed"
        && steps["range"] == "passed"
        && cleanup;
    let result =
        json!({"id":id,"profile":profile.id,"key":key.as_str(),"success":success,"steps":steps});
    sqlx::query("UPDATE storage_diagnostic_probes SET result=$2,cleanup_state=$3,updated_at=now() WHERE id=$1").bind(id).bind(&result).bind(if cleanup {"complete"} else {"failed"}).execute(pool).await.map_err(db)?;
    Ok(result)
}
pub async fn management(pool: &PgPool, profile: Option<&str>, limit: i64) -> AppResult<Value> {
    if let Some(id) = profile
        && id != "local"
    {
        blinko_core::ports::storage::validate_profile(id)?;
    }
    let profiles = load_profiles(pool).await?;
    let limit = limit.clamp(1, 200);
    let rows: Vec<Value> = sqlx::query_scalar(r#"SELECT jsonb_build_object('id',a.id,'account_id',a."accountId",'note_id',a."noteId",'path',a.path,'size',a.size::text,'type',a.type,'created_at',a."createdAt",'updated_at',a."updatedAt",'storage_state',a."storageState",'body_reference_count',(SELECT count(*) FROM notes n WHERE n."accountId"=a."accountId" AND ((a.path<>'' AND strpos(n.content,a.path)>0) OR strpos(n.content,'/api/v2/resources/'||a.id::text||'/content')>0)),'note_ids',(SELECT COALESCE(jsonb_agg(r.note_id ORDER BY r.note_id),'[]'::jsonb) FROM (SELECT na.note_id FROM note_attachments na WHERE na.attachment_id=a.id UNION SELECT a."noteId" WHERE a."noteId" IS NOT NULL) r),'association',CASE WHEN a."noteId" IS NULL AND NOT EXISTS(SELECT 1 FROM note_attachments na WHERE na.attachment_id=a.id) THEN 'unassociated' ELSE 'associated' END) FROM attachments a WHERE ($1::text IS NULL OR CASE WHEN a.path LIKE '/api/file/%' THEN 'local' WHEN a.path LIKE '/api/s3file/%' THEN 'legacy' ELSE split_part(a.path,'/',4) END=$1) ORDER BY a.id LIMIT $2"#).bind(profile).bind(limit+1).fetch_all(pool).await.map_err(db)?;
    let truncated = rows.len() > limit as usize;
    let mut resources = Vec::new();
    for mut row in rows.into_iter().take(limit as usize) {
        if let Some(path) = row["path"].as_str()
            && let Ok(location) = blinko_core::ports::storage::StorageLocation::parse(path)
        {
            let id = location.profile().unwrap_or("local");
            let p = profiles.iter().find(|p| p.id == id);
            let key = location.key().as_str().to_owned();
            let bucket = p.map(|p| p.bucket.clone());
            row["profile"] = json!(id);
            row["key"] = json!(key);
            row["bucket"] = json!(bucket);
        }
        resources.push(row);
    }
    let usage: Vec<Value> = sqlx::query_scalar(r#"SELECT jsonb_build_object('profile',CASE WHEN path LIKE '/api/file/%' THEN 'local' WHEN path LIKE '/api/s3file/%' THEN 'legacy' ELSE split_part(path,'/',4) END,'count',count(*),'bytes',sum(size)::text) FROM attachments WHERE ($1::text IS NULL OR CASE WHEN path LIKE '/api/file/%' THEN 'local' WHEN path LIKE '/api/s3file/%' THEN 'legacy' ELSE split_part(path,'/',4) END=$1) GROUP BY CASE WHEN path LIKE '/api/file/%' THEN 'local' WHEN path LIKE '/api/s3file/%' THEN 'legacy' ELSE split_part(path,'/',4) END"#).bind(profile).fetch_all(pool).await.map_err(db)?;
    let mut inventory = Vec::new();
    // Explicit report request only. At most 20 profiles and limit objects per profile.
    // Object listing never grants deletion rights or causes automatic cleanup.
    for p in profiles
        .iter()
        .filter(|p| profile.is_none_or(|id| id == p.id))
        .take(20)
    {
        let store = p.build_store()?;
        let scan = async {
            let mut listed = store.list(None);
            let mut objects = Vec::new();
            while objects.len() < limit as usize {
                let Some(item) = listed.next().await else {
                    break;
                };
                let item =
                    item.map_err(|_| AppError::unavailable("storage inventory", "listing failed"))?;
                let key = item.location.to_string();
                let path = format!("/api/storage/{}/{}", p.id, key);
                let legacy = format!("/api/s3file/{key}");
                let associated: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE path=$1 OR ($2='legacy' AND path=$3) UNION ALL SELECT 1 FROM file_operations WHERE source_path=$1 OR target_path=$1 OR ($2='legacy' AND (source_path=$3 OR target_path=$3)))").bind(&path).bind(&p.id).bind(legacy).fetch_one(pool).await.map_err(db)?;
                objects.push(json!({"profile":p.id,"bucket":p.bucket,"key":key,"size":item.size,"state":if key.starts_with(".blinko-staging/") {"staging"} else if key.starts_with("blinko-diagnostics/") {"diagnostic"} else if associated {"catalogued"} else {"suspected_orphan"}}));
            }
            Ok::<_, AppError>(objects)
        };
        match tokio::time::timeout(std::time::Duration::from_secs(10), scan).await {
            Ok(Ok(objects)) => inventory
                .push(json!({"profile":p.id,"objects":objects,"bounded":true,"limit":limit})),
            _ => inventory.push(json!({"profile":p.id,"error":"inventory unavailable"})),
        }
    }
    let probes: Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'profile',profile,'key',object_key,'cleanup_state',cleanup_state,'result',result) FROM storage_diagnostic_probes WHERE cleanup_state<>'complete' AND ($1::text IS NULL OR profile=$1) ORDER BY created_at DESC LIMIT $2").bind(profile).bind(limit).fetch_all(pool).await.map_err(db)?;
    Ok(
        json!({"resources":resources,"failed_cleanup":probes,"limit":limit,"truncated":truncated,"read_only":true,"object_inventory_scanned":true,"inventory":inventory,"usage":usage,"inventory_profile_limit":20}),
    )
}
pub async fn cleanup_probe(pool: &PgPool, id: uuid::Uuid) -> AppResult<Value> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT profile,object_key FROM storage_diagnostic_probes WHERE id=$1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(db)?;
    let (profile, key) = row.ok_or_else(|| AppError::NotFound("probe not found".into()))?;
    // Never accept a caller-supplied key, and require exact correspondence to our UUID.
    if key != format!("blinko-diagnostics/{id}/probe.bin") {
        return Err(AppError::InvalidInput("invalid probe target".into()));
    }
    let p = load_profiles(pool)
        .await?
        .into_iter()
        .find(|p| p.id == profile)
        .ok_or_else(|| AppError::NotFound("profile not found".into()))?;
    let store = p.build(4096)?;
    let key = StorageKey::parse(key)?;
    let expected = format!("blinko-storage-probe:{id}");
    let owned = match store.get(&key).await {
        Ok(object) => bytes(object)
            .await
            .is_ok_and(|actual| actual == expected.as_bytes()),
        Err(AppError::NotFound(_)) => true,
        Err(_) => false,
    };
    let cleaned = owned
        && store.delete(&key).await.is_ok()
        && store.exists(&key).await.is_ok_and(|exists| !exists);
    let state = if cleaned { "complete" } else { "failed" };
    sqlx::query(
        "UPDATE storage_diagnostic_probes SET cleanup_state=$2,updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(state)
    .execute(pool)
    .await
    .map_err(db)?;
    Ok(json!({"id":id,"cleanup_state":state}))
}
