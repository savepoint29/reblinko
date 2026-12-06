//! Local instance archives and offline, empty-target restore.
use super::{Repository, db, hash_file, invalid};
use crate::{jobs::ClaimedJob, maintenance::Maintenance};
use blinko_core::{
    AppError, AppResult,
    ports::storage::{ObjectStorage, StorageLocation, StoragePutOptions},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};
const MAX_ARCHIVE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_FILES: usize = 100_000;
#[derive(Clone)]
pub struct BackupConfig {
    pub database_url: String,
    pub storage_root: PathBuf,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub app_version: String,
    pub schema_version: i64,
    pub migrations: Vec<Value>,
    pub postgres_major: i32,
    pub created_at: String,
    pub counts: BTreeMap<String, i64>,
    pub database: Entry,
    pub files: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<Entry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub storage_identities: BTreeMap<String, String>,
    pub attachments: Vec<Value>,
}
fn safe() -> AppError {
    AppError::unavailable(
        "backup",
        "backup or restore failed; consult the documented prerequisites",
    )
}
fn pg_command(program: &str, database_url: &str) -> AppResult<Command> {
    let url = url::Url::parse(database_url).map_err(|_| safe())?;
    if !["postgres", "postgresql"].contains(&url.scheme()) {
        return Err(safe());
    }
    let mut c = Command::new(program);
    c.kill_on_drop(true);

    c.env("PGHOST", url.host_str().ok_or_else(safe)?)
        .env("PGPORT", url.port().unwrap_or(5432).to_string())
        .env("PGUSER", decode_url(url.username()))
        .env("PGPASSWORD", decode_url(url.password().unwrap_or("")))
        .env("PGDATABASE", decode_url(url.path().trim_start_matches('/')));
    for (key, value) in url.query_pairs() {
        if key == "sslmode" {
            c.env("PGSSLMODE", value.as_ref());
        }
    }
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Ok(c)
}
fn decode_url(value: &str) -> String {
    let encoded = format!("v={}", value.replace('+', "%2B"));
    url::form_urlencoded::parse(encoded.as_bytes())
        .next()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}
async fn run_pg(mut command: Command) -> AppResult<()> {
    let status = tokio::time::timeout(Duration::from_secs(600), command.status())
        .await
        .map_err(|_| safe())?
        .map_err(|_| safe())?;
    if !status.success() {
        return Err(safe());
    }
    Ok(())
}
async fn schema(pool: &PgPool) -> AppResult<Vec<Value>> {
    sqlx::query_scalar("SELECT jsonb_build_object('version',version,'checksum',encode(checksum,'hex')) FROM _sqlx_migrations WHERE success ORDER BY version").fetch_all(pool).await.map_err(db)
}
async fn counts(pool: &PgPool) -> AppResult<BTreeMap<String, i64>> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables WHERE schemaname='public' ORDER BY tablename",
    )
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let mut counts = BTreeMap::new();
    for table in tables {
        if matches!(
            table.as_str(),
            "maintenance_state" | "jobs" | "data_operations" | "mcp_call_audit"
        ) {
            continue;
        }
        let name = table.replace('"', "\"\"");
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM \"{name}\""))
            .fetch_one(pool)
            .await
            .map_err(db)?;
        counts.insert(table, n);
    }
    Ok(counts)
}
async fn attachments(pool: &PgPool) -> AppResult<Vec<Value>> {
    sqlx::query_scalar("SELECT to_jsonb(a) FROM attachments a ORDER BY id")
        .fetch_all(pool)
        .await
        .map_err(db)
}
async fn major(pool: &PgPool) -> AppResult<i32> {
    let n: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(pool)
        .await
        .map_err(db)?;
    Ok(n.parse::<i32>().map_err(|_| safe())? / 10000)
}
pub async fn create(
    repo: &Repository,
    config: &BackupConfig,
    job: &ClaimedJob,
    id: Uuid,
) -> AppResult<()> {
    repo.prepare().await?;
    let storage = tokio::fs::canonicalize(&config.storage_root)
        .await
        .map_err(|_| safe())?;
    let operations = tokio::fs::canonicalize(&repo.root)
        .await
        .map_err(|_| safe())?;
    if operations.starts_with(&storage) {
        return Err(invalid(
            "operations directory must be outside local file storage",
        ));
    }

    let token = Uuid::new_v4();
    // Atomically announce the window, stopping new readers before draining old ones.
    let acquired=sqlx::query("UPDATE maintenance_state SET owner_token=$1,expires_at=now()+interval '15 minutes',started_at=now(),reason='backup' WHERE id=1 AND (owner_token IS NULL OR expires_at<=now())").bind(token).execute(&repo.pool).await.map_err(db)?.rows_affected();
    if acquired != 1 {
        return Err(invalid("another maintenance window is active"));
    }
    let work = async {
        let gate = Maintenance::new(&repo.pool);
        let _guard = gate.exclusive().await?;
        // An expired/replaced lease cannot proceed, even after a long drain.
        let owns:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM maintenance_state WHERE id=1 AND owner_token=$1 AND expires_at>now())").bind(token).fetch_one(&repo.pool).await.map_err(db)?;
        if !owns {
            return Err(safe());
        }
        let stage = repo.root.join(format!(".backup-{id}-{}", Uuid::new_v4()));
        tokio::fs::create_dir(&stage).await.map_err(|_| safe())?;
        let result = async {
            let storage = config.storage_root.clone();
            let entries = tokio::task::spawn_blocking(move || file_entries(&storage))
                .await
                .map_err(|_| safe())??;
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM file_operations WHERE state='pending')",
            )
            .fetch_one(&repo.pool)
            .await
            .map_err(db)?;
            if pending {
                return Err(invalid("recover pending file operations before backup"));
            }
            // All ready attachment objects must be local and represented by real files.
            let catalog = attachments(&repo.pool).await?;
            for attachment in &catalog {
                if attachment["storageState"] == "ready" {
                    let path = attachment["path"].as_str().ok_or_else(safe)?;
                    if StorageLocation::parse(path)
                        .is_ok_and(|location| location.profile().is_some())
                    {
                        continue;
                    }
                    let key = local_attachment_path(path)?;
                    if !entries.iter().any(|e| e.path == format!("files/{key}")) {
                        return Err(invalid(
                            "ready attachment is missing from local storage; backup aborted",
                        ));
                    }
                }
            }
            let router = crate::storage::read_storage(
                &repo.pool,
                config.storage_root.to_str().ok_or_else(safe)?,
                MAX_ARCHIVE,
            )
            .await?;
            let objects = stage_remote_objects(router.as_ref(), &catalog, &stage).await?;
            let storage_identities = crate::storage::load_profiles(&repo.pool)
                .await?
                .iter()
                .map(|p| Ok((p.id.clone(), p.identity()?)))
                .collect::<AppResult<BTreeMap<_, _>>>()?;
            let file_bytes = entries
                .iter()
                .chain(&objects)
                .try_fold(0u64, |sum, e| sum.checked_add(e.size).ok_or_else(safe))?;
            let database_bytes: i64 =
                sqlx::query_scalar("SELECT pg_database_size(current_database())")
                    .fetch_one(&repo.pool)
                    .await
                    .map_err(db)?;
            ensure_space(
                &repo.root,
                file_bytes
                    .saturating_mul(2)
                    .saturating_add(database_bytes.unsigned_abs().saturating_mul(2))
                    .saturating_add(64 * 1024 * 1024),
            )
            .await?;
            let dump = stage.join("database.dump");
            let mut command = pg_command(
                &std::env::var("BLINKO_PG_DUMP").unwrap_or_else(|_| "pg_dump".into()),
                &config.database_url,
            )?;
            command
                .args(["--format=custom", "--no-owner", "--no-acl", "--file"])
                .arg(&dump);
            run_pg(command).await?;
            let (size, sha) = hash_file(&dump).await?;
            if size.saturating_add(file_bytes) > MAX_ARCHIVE {
                return Err(invalid("backup exceeds 4 GiB"));
            }
            let migrations = schema(&repo.pool).await?;
            let schema_version = migrations
                .last()
                .and_then(|v| v["version"].as_i64())
                .ok_or_else(safe)?;
            let created_at: String = sqlx::query_scalar("SELECT now()::text")
                .fetch_one(&repo.pool)
                .await
                .map_err(db)?;
            let manifest = Manifest {
                format: if objects.is_empty() {
                    "blinko-backup-v1"
                } else {
                    "blinko-backup-v2"
                }
                .into(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                schema_version,
                migrations,
                postgres_major: major(&repo.pool).await?,
                created_at,
                counts: counts(&repo.pool).await?,
                database: Entry {
                    path: "database.dump".into(),
                    size,
                    sha256: sha,
                },
                files: entries,
                objects,
                storage_identities,
                attachments: catalog,
            };
            let archive = stage.join("backup.zip");
            let destination = archive.clone();
            let source = config.storage_root.clone();
            let dump_path = dump.clone();
            tokio::task::spawn_blocking(move || {
                write_archive(&destination, &source, &dump_path, &manifest)
            })
            .await
            .map_err(|_| safe())??;
            repo.publish(job, id, &archive, "zip", "application/zip", 1)
                .await
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&stage).await;
        result
    };
    // Refresh only our maintenance lease while dump/copy is running. This does
    // not change attachment data. Worker heartbeat independently fences the job.
    tokio::pin!(work);
    let mut timer = tokio::time::interval(Duration::from_secs(30));
    timer.tick().await;
    let result = loop {
        tokio::select! {r=&mut work=>break r,_=timer.tick()=>{let n=sqlx::query("UPDATE maintenance_state SET expires_at=now()+interval '15 minutes' WHERE owner_token=$1").bind(token).execute(&repo.pool).await.map_err(db)?.rows_affected();if n!=1{break Err(safe())}}}
    };
    let cleared=sqlx::query("UPDATE maintenance_state SET owner_token=NULL,expires_at=NULL,reason=NULL WHERE owner_token=$1").bind(token).execute(&repo.pool).await.map_err(db);
    result?;
    cleared?;
    Ok(())
}
fn local_attachment_path(path: &str) -> AppResult<String> {
    // Native canonical keys and frozen local facade URL variants.
    let raw = path
        .strip_prefix("/api/file/")
        .or_else(|| path.strip_prefix("/api/v1/file/"))
        .or_else(|| path.strip_prefix("/api/v2/files/"))
        .unwrap_or(path);
    let raw = raw.trim_start_matches('/');
    blinko_core::ports::storage::StorageKey::parse(raw.to_owned())
        .map_err(|_| invalid("external or invalid attachment path cannot be backed up"))?;
    if raw.contains("://") {
        return Err(invalid("external attachment storage is unsupported"));
    }
    Ok(raw.into())
}
fn file_entries(root: &Path) -> AppResult<Vec<Entry>> {
    let mut entries = Vec::new();
    if !root.exists() {
        return Ok(entries);
    }
    if std::fs::symlink_metadata(root)
        .map_err(|_| safe())?
        .file_type()
        .is_symlink()
    {
        return Err(invalid("storage root must not be a symlink"));
    }
    let mut dirs = vec![root.to_path_buf()];
    let mut total = 0u64;
    while let Some(dir) = dirs.pop() {
        for item in std::fs::read_dir(dir).map_err(|_| safe())? {
            let item = item.map_err(|_| safe())?;
            let path = item.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|_| safe())?;
            if metadata.file_type().is_symlink() {
                return Err(invalid("backup refuses storage symlinks"));
            }
            if metadata.is_dir() {
                dirs.push(path);
                continue;
            }
            if !metadata.is_file() {
                return Err(invalid("backup refuses special files"));
            }
            let name = path
                .strip_prefix(root)
                .map_err(|_| safe())?
                .to_str()
                .ok_or_else(safe)?
                .replace('\\', "/");
            safe_path(&format!("files/{name}"))?;
            let mut file = std::fs::File::open(&path).map_err(|_| safe())?;
            let mut hash = Sha256::new();
            let mut bytes = 0;
            let mut buf = [0; 65536];
            loop {
                let n = file.read(&mut buf).map_err(|_| safe())?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
                bytes += n as u64;
            }
            total = total.checked_add(bytes).ok_or_else(safe)?;
            if total > MAX_ARCHIVE || entries.len() >= MAX_FILES {
                return Err(invalid("backup size or file count limit exceeded"));
            }
            entries.push(Entry {
                path: format!("files/{name}"),
                size: bytes,
                sha256: hex::encode(hash.finalize()),
            });
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}
fn write_archive(path: &Path, storage: &Path, dump: &Path, manifest: &Manifest) -> AppResult<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let f = options.open(path).map_err(|_| safe())?;
    let mut zip = ZipWriter::new(f);
    let opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o600);
    zip.start_file("manifest.json", opts).map_err(|_| safe())?;
    zip.write_all(&serde_json::to_vec_pretty(manifest).map_err(|_| safe())?)
        .map_err(|_| safe())?;
    for entry in std::iter::once(&manifest.database)
        .chain(&manifest.files)
        .chain(&manifest.objects)
    {
        zip.start_file(&entry.path, opts).map_err(|_| safe())?;
        let source = if entry.path == "database.dump" {
            dump.to_path_buf()
        } else if entry.path.starts_with("objects/") {
            dump.parent().ok_or_else(safe)?.join(&entry.path)
        } else {
            storage.join(entry.path.strip_prefix("files/").ok_or_else(safe)?)
        };
        let mut f = std::fs::File::open(source).map_err(|_| safe())?;
        let mut hash = Sha256::new();
        let mut bytes = 0;
        let mut buf = [0; 65536];
        loop {
            let n = f.read(&mut buf).map_err(|_| safe())?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            bytes += n as u64;
            zip.write_all(&buf[..n]).map_err(|_| safe())?;
        }
        if bytes != entry.size || hex::encode(hash.finalize()) != entry.sha256 {
            return Err(invalid(
                "storage changed during maintenance; backup aborted",
            ));
        }
    }
    zip.finish()
        .map_err(|_| safe())?
        .sync_all()
        .map_err(|_| safe())?;
    Ok(())
}
fn safe_path(value: &str) -> AppResult<()> {
    if value.is_empty()
        || value.starts_with('/')
        || value.contains('\\')
        || value.contains(':')
        || value.chars().any(char::is_control)
        || value
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(invalid("unsafe archive entry"));
    }
    Ok(())
}
async fn ensure_space(path: &Path, required: u64) -> AppResult<()> {
    let out = Command::new("df")
        .args(["-Pk", "--"])
        .arg(path)
        .output()
        .await
        .map_err(|_| safe())?;
    if !out.status.success() {
        return Err(safe());
    }
    let text = String::from_utf8(out.stdout).map_err(|_| safe())?;
    let available = text
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3))
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(safe)?
        .saturating_mul(1024);
    if available < required {
        return Err(invalid(
            "insufficient free disk space for backup or restore",
        ));
    }
    Ok(())
}
fn validate_archive(path: &Path, stage: &Path) -> AppResult<Manifest> {
    let file = std::fs::File::open(path).map_err(|_| safe())?;
    let mut zip = ZipArchive::new(file).map_err(|_| invalid("invalid backup ZIP"))?;
    if zip.len() > MAX_FILES + 2 {
        return Err(invalid("too many backup entries"));
    }
    let mut names = BTreeSet::new();
    for index in 0..zip.len() {
        let f = zip.by_index(index).map_err(|_| safe())?;
        safe_path(f.name())?;
        if f.is_dir()
            || f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
            || !names.insert(f.name().to_owned())
        {
            return Err(invalid("duplicate, directory or symlink backup entry"));
        }
    }
    let mut f = zip
        .by_name("manifest.json")
        .map_err(|_| invalid("missing manifest"))?;
    if f.size() > 16 * 1024 * 1024 {
        return Err(invalid("manifest exceeds limit"));
    }
    let mut bytes = Vec::new();
    f.by_ref()
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| safe())?;
    drop(f);
    let manifest: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| invalid("invalid manifest"))?;
    if !["blinko-backup-v1", "blinko-backup-v2"].contains(&manifest.format.as_str())
        || manifest.app_version != env!("CARGO_PKG_VERSION")
        || manifest.schema_version > crate::postgres::current_schema_version()
        || manifest.schema_version <= 0
        || manifest.files.len().saturating_add(manifest.objects.len()) > MAX_FILES
        || manifest.database.path != "database.dump"
    {
        return Err(invalid("unsupported backup app/schema/format version"));
    }
    if manifest.format == "blinko-backup-v1" && !manifest.objects.is_empty() {
        return Err(invalid("remote objects require backup v2"));
    }
    for entry in &manifest.objects {
        let raw = entry.path.strip_prefix("objects/").ok_or_else(safe)?;
        let (profile, key) = raw.split_once('/').ok_or_else(safe)?;
        blinko_core::ports::storage::validate_profile(profile)?;
        blinko_core::ports::storage::StorageKey::parse(key)?;
        if !manifest.storage_identities.contains_key(profile) {
            return Err(invalid("object profile identity missing"));
        }
    }
    if manifest
        .migrations
        .last()
        .and_then(|v| v["version"].as_i64())
        != Some(manifest.schema_version)
    {
        return Err(invalid(
            "manifest schema version differs from migration history",
        ));
    }
    let mut declared = BTreeSet::from(["manifest.json".to_owned()]);
    let mut total = 0u64;
    for entry in std::iter::once(&manifest.database)
        .chain(&manifest.files)
        .chain(&manifest.objects)
    {
        safe_path(&entry.path)?;
        if entry.path != "database.dump"
            && !entry.path.starts_with("files/")
            && !entry.path.starts_with("objects/")
        {
            return Err(invalid("invalid backup file path"));
        }
        if !declared.insert(entry.path.clone())
            || entry.sha256.len() != 64
            || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid("invalid backup file manifest"));
        }
        total = total.checked_add(entry.size).ok_or_else(safe)?;
        if total > MAX_ARCHIVE {
            return Err(invalid("backup exceeds restore limit"));
        }
    }
    if names != declared {
        return Err(invalid("backup entries differ from manifest"));
    }
    // Stage while hashing, never extract archive names without validation.
    for entry in std::iter::once(&manifest.database)
        .chain(&manifest.files)
        .chain(&manifest.objects)
    {
        let mut f = zip.by_name(&entry.path).map_err(|_| safe())?;
        if f.size() != entry.size {
            return Err(invalid("backup file size mismatch"));
        }
        let target = stage.join(&entry.path);
        std::fs::create_dir_all(target.parent().ok_or_else(safe)?).map_err(|_| safe())?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut out = o.open(target).map_err(|_| safe())?;
        let mut hash = Sha256::new();
        let mut read = 0u64;
        let mut buf = [0; 65536];
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|_| invalid("corrupt backup entry"))?;
            if n == 0 {
                break;
            }
            read += n as u64;
            if read > entry.size {
                return Err(invalid("backup file exceeds declared size"));
            }
            hash.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|_| safe())?;
        }
        if read != entry.size || hex::encode(hash.finalize()) != entry.sha256 {
            return Err(invalid("backup hash mismatch"));
        }
        out.sync_all().map_err(|_| safe())?;
    }
    for a in &manifest.attachments {
        if a["storageState"] == "ready" {
            let path = a["path"].as_str().ok_or_else(safe)?;
            let location = StorageLocation::parse(path);
            let exists = if let Ok(location) = location
                && let Some(profile) = location.profile()
            {
                manifest
                    .objects
                    .iter()
                    .any(|e| e.path == format!("objects/{profile}/{}", location.key()))
            } else {
                let key = local_attachment_path(path)?;
                manifest
                    .files
                    .iter()
                    .any(|e| e.path == format!("files/{key}"))
            };
            if !exists {
                return Err(invalid("manifest attachment file is missing"));
            }
        }
    }
    Ok(manifest)
}
async fn empty_target(pool: &PgPool, root: &Path) -> AppResult<()> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname='public'")
        .fetch_one(pool)
        .await
        .map_err(db)?;
    if count != 0 {
        return Err(invalid(
            "restore requires an empty database; existing data is never overwritten",
        ));
    }
    if root.exists() {
        let metadata = tokio::fs::symlink_metadata(root)
            .await
            .map_err(|_| safe())?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(invalid("restore storage must be a real directory"));
        }
        let mut dir = tokio::fs::read_dir(root).await.map_err(|_| safe())?;
        if dir.next_entry().await.map_err(|_| safe())?.is_some() {
            return Err(invalid("restore requires empty local storage"));
        }
    }
    Ok(())
}
pub async fn restore(pool: &PgPool, config: &BackupConfig, archive: &Path) -> AppResult<Manifest> {
    let gate = Maintenance::new(pool);
    let _guard = gate.exclusive().await?;
    empty_target(pool, &config.storage_root).await?;
    let parent = config.storage_root.parent().ok_or_else(safe)?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|_| safe())?;
    let stage = parent.join(format!(".blinko-restore-{}", Uuid::new_v4()));
    tokio::fs::create_dir(&stage).await.map_err(|_| safe())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|_| safe())?;
    }
    let mut published = Vec::new();
    let mut database_restored = false;
    let mut remote_published = Vec::new();
    let mut remote_router: Option<crate::storage::StorageRouter> = None;
    let result=async {
  let archive_size=tokio::fs::metadata(archive).await.map_err(|_|safe())?.len();if archive_size>MAX_ARCHIVE{return Err(invalid("archive exceeds 4 GiB"))}
  // Check decompressed requirements before staging to prevent ZIP bombs/full disk.
  let p=archive.to_path_buf();let required=tokio::task::spawn_blocking(move||{let mut z=ZipArchive::new(std::fs::File::open(p).map_err(|_|safe())?).map_err(|_|safe())?;let mut size=0u64;for i in 0..z.len(){size=size.checked_add(z.by_index(i).map_err(|_|safe())?.size()).ok_or_else(safe)?;if size>MAX_ARCHIVE+16*1024*1024{return Err(invalid("archive expands beyond limit"))}}Ok::<_,AppError>(size)}).await.map_err(|_|safe())??;
  ensure_space(parent,required.saturating_mul(2).saturating_add(64*1024*1024)).await?;
  let p=archive.to_path_buf();let s=stage.clone();let manifest=tokio::task::spawn_blocking(move||validate_archive(&p,&s)).await.map_err(|_|safe())??;
  if major(pool).await?!=manifest.postgres_major{return Err(invalid("restore PostgreSQL major must match backup source"))}
  // Compare immutable migration checksums against the binary's embedded set.
  crate::postgres::validate_backup_migrations(&manifest.migrations)?;
  empty_target(pool,&config.storage_root).await?;
  tokio::fs::create_dir_all(&config.storage_root).await.map_err(|_|safe())?;
  // Explicit isolated destinations are required; never use restored live credentials.
  let targets = restore_targets(&manifest)?;
  if !targets.is_empty() {
      let stores=targets.iter().map(|p|Ok((p.id.clone(),std::sync::Arc::new(p.build(MAX_ARCHIVE)?)))).collect::<AppResult<_>>()?;
      let router=crate::storage::StorageRouter::new(std::sync::Arc::new(crate::storage::LocalStorage::new(&config.storage_root,MAX_ARCHIVE)),stores,None,String::new())?;
      if !router.remote_destinations_empty().await? {return Err(invalid("restore requires independent empty destination buckets"));}
      remote_router=Some(router);
      for entry in &manifest.objects {
          let raw=entry.path.strip_prefix("objects/").ok_or_else(safe)?;
          let key=remote_router.as_ref().ok_or_else(safe)?.key_for_path(&format!("/api/storage/{raw}"))?;
          let file=tokio::fs::File::open(stage.join(&entry.path)).await.map_err(|_|safe())?;
          let body=Box::pin(tokio_util::io::ReaderStream::new(file).map(|r|r.map_err(|_|safe())));
          remote_published.push(key.clone());
          remote_router.as_ref().ok_or_else(safe)?.put(&key,body,StoragePutOptions{expected_size:Some(entry.size)}).await?;
          let mut object=remote_router.as_ref().ok_or_else(safe)?.get(&key).await?;
          let mut hash=Sha256::new();let mut size=0u64;
          while let Some(chunk)=object.body.next().await {let chunk=chunk?;size+=chunk.len() as u64;hash.update(chunk);}
          if size!=entry.size || hex::encode(hash.finalize())!=entry.sha256 {return Err(invalid("restored object verification failed"));}
      }
  }
  let staged_files=stage.join("files");
  ensure_space(&config.storage_root, manifest.files.iter().map(|entry| entry.size).sum::<u64>().saturating_add(64*1024*1024)).await?;
  // A Docker attachment volume can be a different filesystem from staging.
  // Reserve each destination without overwriting, then copy and sync its bytes.
  for entry in &manifest.files {
      let relative=entry.path.strip_prefix("files/").ok_or_else(safe)?;
      let target=config.storage_root.join(relative);
      tokio::fs::create_dir_all(target.parent().ok_or_else(safe)?).await.map_err(|_|safe())?;
      let mut options=tokio::fs::OpenOptions::new();
      options.write(true).create_new(true);
      #[cfg(unix)] options.mode(0o600);
      let mut destination=options.open(&target).await.map_err(|_|safe())?;
      published.push(target);
      let mut source=tokio::fs::File::open(staged_files.join(relative)).await.map_err(|_|safe())?;
      let copied=tokio::io::copy(&mut source,&mut destination).await.map_err(|_|safe())?;
      if copied!=entry.size{return Err(invalid("staged file size changed"))}
      destination.sync_all().await.map_err(|_|safe())?;
  }
  let mut command=pg_command(&std::env::var("BLINKO_PG_RESTORE").unwrap_or_else(|_|"pg_restore".into()),&config.database_url)?;command.args(["--exit-on-error","--single-transaction","--no-owner","--no-acl","--dbname"]).arg(decode_url(url::Url::parse(&config.database_url).map_err(|_|safe())?.path().trim_start_matches('/'))).arg(stage.join("database.dump"));
  run_pg(command).await?;
  database_restored = true;
  if schema(pool).await?!=manifest.migrations||counts(pool).await?!=manifest.counts||attachments(pool).await?!=manifest.attachments{return Err(invalid("restored database differs from backup manifest"))}
  for entry in &manifest.files{let path=config.storage_root.join(entry.path.strip_prefix("files/").ok_or_else(safe)?);let (size,sha)=hash_file(&path).await?;if size!=entry.size||sha!=entry.sha256{return Err(invalid("restored file verification failed"))}}
  crate::postgres::migrate_pool(pool).await?;
  let mut tx=pool.begin().await.map_err(db)?;
  for target in &targets {
      sqlx::query("UPDATE storage_profiles SET identity=$2,config=$3 WHERE id=$1").bind(&target.id).bind(target.identity()?).bind(serde_json::to_value(target).map_err(|_|safe())?).execute(&mut *tx).await.map_err(db)?;
  }
  crate::attachments::direct_upload::fence_after_restore(&mut tx).await?;
  sqlx::query("UPDATE maintenance_state SET owner_token=NULL,expires_at=NULL,started_at=NULL,reason=NULL").execute(&mut *tx).await.map_err(db)?;
  sqlx::query("UPDATE data_operations SET state='failed',artifact=NULL,error_code='artifact_unavailable_after_restore',updated_at=now() WHERE kind IN ('backup.create','export.notes')").execute(&mut *tx).await.map_err(db)?;
  sqlx::query("UPDATE jobs SET state='dead',lock_token=NULL,lease_expires_at=NULL,last_error='artifact operation not replayed after restore' WHERE kind IN ('backup.create','export.notes') AND state IN ('running','pending')").execute(&mut *tx).await.map_err(db)?;
  sqlx::query("UPDATE jobs SET state='pending',lock_token=NULL,lease_expires_at=NULL,lease_generation=lease_generation+1,available_at=now(),updated_at=now() WHERE state='running'").execute(&mut *tx).await.map_err(db)?;
  sqlx::query("UPDATE mcp_call_audit SET status='failed',error_code='remote_outcome_unknown_after_restore',updated_at=now() WHERE status='running'").execute(&mut *tx).await.map_err(db)?;
  tx.commit().await.map_err(db)?;
  Ok(manifest)
 }.await;
    // pg_restore is transactional. Before it commits, clean every destination
    // created by this invocation, even if publishing or command setup failed.
    // After commit, keep the instance offline and retain files for inspection.
    if result.is_err() && !database_restored {
        if let Some(router) = remote_router {
            for key in remote_published {
                router.delete(&key).await?;
            }
        }
        for file in published {
            tokio::fs::remove_file(file).await.map_err(|_| safe())?;
        }
        remove_empty_dirs(&config.storage_root)?;
    }
    let _ = tokio::fs::remove_dir_all(stage).await;
    result
}
fn remove_empty_dirs(root: &Path) -> AppResult<()> {
    if !root.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(root).map_err(|_| safe())? {
        let path = entry.map_err(|_| safe())?.path();
        if entry_metadata_is_directory(&path)? {
            remove_empty_dirs(&path)?;
            if std::fs::read_dir(&path)
                .map_err(|_| safe())?
                .next()
                .is_none()
            {
                std::fs::remove_dir(path).map_err(|_| safe())?;
            }
        }
    }
    // Keep the target root: it may be a Docker volume mount point.
    Ok(())
}
fn entry_metadata_is_directory(path: &Path) -> AppResult<bool> {
    Ok(std::fs::symlink_metadata(path)
        .map_err(|_| safe())?
        .is_dir())
}
/// Stream every registered ready remote attachment to private archive staging.
/// External bucket writers must be stopped; checksum changes fail the archive.
pub async fn stage_remote_objects(
    storage: &dyn ObjectStorage,
    catalog: &[Value],
    stage: &Path,
) -> AppResult<Vec<Entry>> {
    let mut entries = BTreeMap::<String, Entry>::new();
    let mut total = 0u64;
    for attachment in catalog {
        if attachment["storageState"] != "ready" {
            continue;
        }
        let path = attachment["path"].as_str().ok_or_else(safe)?;
        if !path.starts_with("/api/s3file/") && !path.starts_with("/api/storage/") {
            local_attachment_path(path)?;
            continue;
        }
        let location = StorageLocation::parse(path)?;
        let Some(profile) = location.profile() else {
            continue;
        };
        let relative = format!("objects/{profile}/{}", location.key());
        if entries.contains_key(&relative) {
            continue;
        }
        if entries.len() >= MAX_FILES {
            return Err(invalid("too many storage objects"));
        }
        let object = storage.get(&storage.key_for_path(path)?).await?;
        if total.saturating_add(object.metadata.size) > MAX_ARCHIVE {
            return Err(invalid("backup exceeds 4 GiB"));
        }
        let target = stage.join(&relative);
        tokio::fs::create_dir_all(target.parent().ok_or_else(safe)?)
            .await
            .map_err(|_| safe())?;
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .await
            .map_err(|_| safe())?;
        let mut stream = object.body;
        let mut hash = Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            size = size.checked_add(chunk.len() as u64).ok_or_else(safe)?;
            if size > object.metadata.size || total.saturating_add(size) > MAX_ARCHIVE {
                return Err(invalid("remote object changed or exceeds backup bound"));
            }
            hash.update(&chunk);
            file.write_all(&chunk).await.map_err(|_| safe())?;
        }
        if size != object.metadata.size {
            return Err(invalid("remote object size changed"));
        }
        file.sync_all().await.map_err(|_| safe())?;
        total += size;
        entries.insert(
            relative.clone(),
            Entry {
                path: relative,
                size,
                sha256: hex::encode(hash.finalize()),
            },
        );
    }
    Ok(entries.into_values().collect())
}

fn restore_targets(manifest: &Manifest) -> AppResult<Vec<crate::storage::S3Profile>> {
    if manifest.storage_identities.is_empty() {
        return Ok(Vec::new());
    }
    let raw = std::env::var("BLINKO_STORAGE_RESTORE_PROFILES").map_err(|_| {
        invalid("set explicit isolated restore profiles before restoring remote storage")
    })?;
    if raw.len() > 65536 {
        return Err(invalid("restore profile configuration exceeds limit"));
    }
    let targets: Vec<crate::storage::S3Profile> =
        serde_json::from_str(&raw).map_err(|_| invalid("invalid restore profiles"))?;
    validate_restore_targets(manifest, &targets)?;
    Ok(targets)
}

fn validate_restore_targets(
    manifest: &Manifest,
    targets: &[crate::storage::S3Profile],
) -> AppResult<()> {
    let mut ids = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    for target in targets {
        let identity = target.identity()?;
        if !ids.insert(target.id.clone())
            || !manifest.storage_identities.contains_key(&target.id)
            || manifest
                .storage_identities
                .values()
                .any(|source| source == &identity)
            || !destinations.insert(identity)
        {
            return Err(invalid(
                "restore targets must be unique independent destinations",
            ));
        }
    }
    if ids != manifest.storage_identities.keys().cloned().collect() {
        return Err(invalid(
            "restore requires an isolated target for every source profile",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restore_rejects_every_source_identity_and_shared_destinations() {
        use crate::storage::S3Profile;
        let profile = |id: &str, bucket: &str| S3Profile {
            id: id.into(),
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: bucket.into(),
            region: "auto".into(),
            access_key_id: "test".into(),
            secret_access_key: "test".into(),
            upload_prefix: String::new(),
            r2: false,
            ..Default::default()
        };
        let manifest = Manifest {
            format: "blinko-instance-v2".into(),
            app_version: String::new(),
            schema_version: 23,
            migrations: vec![],
            postgres_major: 14,
            created_at: String::new(),
            counts: BTreeMap::new(),
            database: Entry {
                path: "database.dump".into(),
                size: 0,
                sha256: String::new(),
            },
            files: vec![],
            objects: vec![],
            attachments: vec![],
            storage_identities: BTreeMap::from([
                ("a".into(), profile("a", "source-a").identity().unwrap()),
                ("b".into(), profile("b", "source-b").identity().unwrap()),
            ]),
        };
        assert!(
            validate_restore_targets(
                &manifest,
                &[profile("a", "source-b"), profile("b", "fresh-b")]
            )
            .is_err()
        );
        assert!(
            validate_restore_targets(&manifest, &[profile("a", "fresh"), profile("b", "fresh")])
                .is_err()
        );
        assert!(
            validate_restore_targets(
                &manifest,
                &[profile("a", "fresh-a"), profile("b", "fresh-b")]
            )
            .is_ok()
        );
    }
    #[test]
    fn postgres_urls_preserve_literal_plus_and_decode_escaped_components() {
        assert_eq!(decode_url("user+name"), "user+name");
        assert_eq!(decode_url("p%40ss%2Bword"), "p@ss+word");
        assert_eq!(decode_url("db%20name"), "db name");
    }
    #[test]
    fn rejects_traversal_and_external_storage() {
        for p in [
            "/absolute",
            "files/../escape",
            "files//a",
            "files/a\\b",
            "files/a:b",
        ] {
            assert!(safe_path(p).is_err())
        }
        assert!(local_attachment_path("https://example.com/file").is_err());
        assert_eq!(
            local_attachment_path("/api/file/accounts/1/a.txt").unwrap(),
            "accounts/1/a.txt"
        );
    }
}
