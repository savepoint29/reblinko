use blinko_infra::{
    config::AppConfig,
    operations::backup::{BackupConfig, Entry, Manifest, restore},
    postgres::Database,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgPoolOptions;
use std::{collections::BTreeMap, io::Write, process::Command};
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and dump/restore clients"]
async fn pre_p10_v1_archive_restores_bytes_timestamps_and_upgrades_only_target() {
    let source_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let target_url = std::env::var("P8_RESTORE_DATABASE_URL").unwrap();
    let source = Database::connect(&AppConfig::for_test(&source_url))
        .await
        .unwrap();
    // Build the genuine historical schema using its immutable migrations. New
    // additive migrations must not leak into this pre-P10 archive fixture.
    let mut historical = sqlx::migrate!("./migrations");
    historical.migrations = historical
        .iter()
        .filter(|m| m.version <= 22)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    historical.run(source.pool()).await.unwrap();
    let owner: i32 = sqlx::query_scalar(
        "INSERT INTO accounts(name,role) VALUES('historical-v1','user') RETURNING id",
    )
    .fetch_one(source.pool())
    .await
    .unwrap();
    let note: i32 = sqlx::query_scalar(r#"INSERT INTO notes(content,"accountId","createdAt","updatedAt") VALUES('historical original timestamp',$1,'2020-01-02T03:04:05Z','2020-02-03T04:05:06Z') RETURNING id"#).bind(owner).fetch_one(source.pool()).await.unwrap();
    sqlx::query(r#"INSERT INTO attachments(name,path,size,type,"accountId","noteId") VALUES('中文%#字.bin','/api/file/中文%#字.bin',4,'application/octet-stream',$1,$2)"#).bind(owner).bind(note).execute(source.pool()).await.unwrap();
    let root = std::env::temp_dir().join(format!("p10-old-v1-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let dump = root.join("database.dump");
    let url = url::Url::parse(&source_url).unwrap();
    assert!(
        Command::new("pg_dump")
            .args(["-Fc", "--no-owner", "--no-acl", "-f"])
            .arg(&dump)
            .env("PGHOST", url.host_str().unwrap())
            .env("PGPORT", url.port().unwrap_or(5432).to_string())
            .env("PGUSER", url.username())
            .env("PGPASSWORD", url.password().unwrap_or(""))
            .env("PGDATABASE", url.path().trim_start_matches('/'))
            .status()
            .unwrap()
            .success()
    );
    let migrations: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('version',version,'checksum',encode(checksum,'hex')) FROM _sqlx_migrations WHERE success ORDER BY version").fetch_all(source.pool()).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables WHERE schemaname='public' ORDER BY tablename",
    )
    .fetch_all(source.pool())
    .await
    .unwrap();
    let mut counts = BTreeMap::new();
    for table in tables {
        if [
            "maintenance_state",
            "jobs",
            "data_operations",
            "mcp_call_audit",
        ]
        .contains(&table.as_str())
        {
            continue;
        }
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM \"{}\"",
            table.replace('"', "\"\"")
        ))
        .fetch_one(source.pool())
        .await
        .unwrap();
        counts.insert(table, count);
    }
    let attachments = sqlx::query_scalar("SELECT to_jsonb(a) FROM attachments a ORDER BY id")
        .fetch_all(source.pool())
        .await
        .unwrap();
    let database_bytes = std::fs::read(&dump).unwrap();
    let file_bytes = [0, 1, 128, 255];
    let entry = |path: &str, bytes: &[u8]| Entry {
        path: path.into(),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(bytes)),
    };
    let major: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(source.pool())
        .await
        .unwrap();
    let manifest = Manifest {
        format: "blinko-backup-v1".into(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        schema_version: 22,
        migrations,
        postgres_major: major.parse::<i32>().unwrap() / 10000,
        created_at: "2020-01-02T03:04:05Z".into(),
        counts,
        database: entry("database.dump", &database_bytes),
        files: vec![entry("files/中文%#字.bin", &file_bytes)],
        objects: vec![],
        storage_identities: BTreeMap::new(),
        attachments,
    };
    let archive = root.join("old-v1.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    let options = zip::write::SimpleFileOptions::default().unix_permissions(0o600);
    // Historical v1 JSON deliberately has no new objects/identity fields.
    let json = serde_json::to_vec_pretty(&manifest).unwrap();
    assert!(!String::from_utf8_lossy(&json).contains("storage_identities"));
    for (name, bytes) in [
        ("manifest.json", json.as_slice()),
        ("database.dump", database_bytes.as_slice()),
        ("files/中文%#字.bin", file_bytes.as_slice()),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
    let target = PgPoolOptions::new().connect(&target_url).await.unwrap();
    let config = BackupConfig {
        database_url: target_url,
        storage_root: root.join("restored-files"),
    };
    restore(&target, &config, &archive).await.unwrap();
    assert_eq!(
        std::fs::read(config.storage_root.join("中文%#字.bin")).unwrap(),
        file_bytes
    );
    let preserved: bool = sqlx::query_scalar(r#"SELECT "createdAt"='2020-01-02T03:04:05Z'::timestamptz AND "updatedAt"='2020-02-03T04:05:06Z'::timestamptz FROM notes WHERE id=$1"#).bind(note).fetch_one(&target).await.unwrap();
    assert!(preserved);
    let current: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&target)
        .await
        .unwrap();
    let latest = sqlx::migrate!("./migrations")
        .iter()
        .map(|m| m.version)
        .max()
        .unwrap();
    assert_eq!(current, latest);
    let original: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(source.pool())
        .await
        .unwrap();
    assert_eq!(original, 22);
    std::fs::remove_dir_all(root).unwrap();
}
