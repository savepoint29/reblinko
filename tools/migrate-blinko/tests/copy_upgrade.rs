use sqlx::postgres::PgPoolOptions;
use std::process::Command;
#[tokio::test]
#[ignore = "requires isolated source and restore PostgreSQL databases"]
async fn audit_and_copy_upgrade_preserve_original_columns_and_deferred_data() {
    let source_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let target_url = std::env::var("P8_RESTORE_DATABASE_URL").unwrap();
    let source = PgPoolOptions::new().connect(&source_url).await.unwrap();
    let target = PgPoolOptions::new().connect(&target_url).await.unwrap();
    let schema = include_str!("../../../fixtures/storage/blinko-1.8.8-schema.sql");
    let data = r#"
    INSERT INTO accounts(id,name,password,"apiToken",role,"createdAt","updatedAt") VALUES
      (1,'original','legacy-kdf','old-token','superadmin','2020-01-01Z','2020-01-02Z'),
      (2,'recipient','','','user','2020-01-01Z','2020-01-02Z');
    INSERT INTO notes(id,content,"accountId","createdAt","updatedAt","isShare","sharePassword","shareEncryptedUrl",metadata) VALUES
      (1,'![old](/api/s3file/前缀/字面%20#图.png)',1,'2020-02-01Z','2020-02-02Z',true,'123456','old-share','{"ai":"retained"}'),
      (2,'reference target',1,'2020-02-01Z','2020-02-02Z',false,'','',null);
    INSERT INTO attachments(id,name,path,size,type,"noteId","accountId","perfixPath","createdAt","updatedAt") VALUES
      (1,'字面%20#图.png','/api/s3file/前缀/字面%20#图.png',17,'image/png',1,1,'前缀','2020-02-01Z','2020-02-02Z'),
      (2,'.folder','/api/s3file/前缀/.folder',0,'folder',null,1,'前缀','2020-02-01Z','2020-02-02Z');
    INSERT INTO tag(id,name,"accountId","updatedAt") VALUES(1,'旧标签',1,'2020-02-02Z');
    INSERT INTO "tagsToNote"("noteId","tagId") VALUES(1,1);
    INSERT INTO "noteReference"("fromNoteId","toNoteId") VALUES(1,2);
    INSERT INTO comments(id,content,"accountId","noteId","updatedAt") VALUES(1,'old comment',2,1,'2020-02-02Z');
    INSERT INTO "noteInternalShare"("noteId","accountId","updatedAt") VALUES(1,2,'2020-02-02Z');
    INSERT INTO "noteHistory"("noteId",content,version,"accountId") VALUES(1,'old history',1,1);
    INSERT INTO config(key,config,"userId") VALUES('objectStorage','{"secretAccessKey":"must-not-be-logged","perfix":"前缀"}',1);
    INSERT INTO "aiProviders"(id,title,provider,"apiKey","updatedAt") VALUES(1,'old AI','deferred','must-not-be-logged','2020-02-02Z');
    INSERT INTO conversation(id,title,"accountId","updatedAt") VALUES(1,'old chat',1,'2020-02-02Z');
    INSERT INTO message(content,role,"conversationId","updatedAt") VALUES('retained AI chat','assistant',1,'2020-02-02Z');
    INSERT INTO "aiScheduledTask"(name,prompt,schedule,"accountId","updatedAt") VALUES('retained task','old prompt','0 0 * * *',1,'2020-02-02Z');
    "#;
    let data = data.replace("前缀", &format!("copy-{}/前缀", uuid::Uuid::new_v4()));
    for pool in [&source, &target] {
        sqlx::raw_sql(schema).execute(pool).await.unwrap();
        sqlx::raw_sql(&data).execute(pool).await.unwrap();
        // A real target is restored from the same dump. Stabilize synthetic
        // default timestamps so these independently seeded databases are exact copies.
        for table in [
            "tag",
            "noteReference",
            "comments",
            "noteInternalShare",
            "noteHistory",
            "aiProviders",
            "conversation",
            "message",
            "aiScheduledTask",
        ] {
            sqlx::query(&format!(
                "UPDATE \"{table}\" SET \"createdAt\"='2020-01-01T03:04:05Z'"
            ))
            .execute(pool)
            .await
            .unwrap();
        }
    }
    let source_tables_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname='public'")
            .fetch_one(&source)
            .await
            .unwrap();
    let root = std::env::temp_dir().join(format!("p10-audit-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_migrate-blinko"))
        .arg("audit")
        .arg(root.join("before.json"))
        .env("BLINKO_MIGRATION_SOURCE_DATABASE_URL", &source_url)
        .status()
        .unwrap();
    assert!(status.success());
    let status = Command::new(env!("CARGO_BIN_EXE_migrate-blinko"))
        .args(["migrate-copy", "--confirm-isolated-copy"])
        .arg(root.join("after.json"))
        .env("BLINKO_MIGRATION_SOURCE_DATABASE_URL", &source_url)
        .env("BLINKO_MIGRATION_TARGET_DATABASE_URL", &target_url)
        .status()
        .unwrap();
    assert!(status.success());
    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("before.json")).unwrap()).unwrap();
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("after.json")).unwrap()).unwrap();
    assert_eq!(before["tables"], after["tables"]);
    assert_eq!(after["native_font_rows_added"], 2);
    assert!(!after.to_string().contains("must-not-be-logged"));
    let source_tables: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname='public'")
            .fetch_one(&source)
            .await
            .unwrap();
    assert_eq!(
        source_tables, source_tables_before,
        "source must remain untouched"
    );
    assert_eq!(before["tables"]["notes"]["rows"], 2);
    assert_eq!(before["tables"]["attachments"]["rows"], 2);
    assert_eq!(before["tables"]["noteInternalShare"]["rows"], 1);
    assert_eq!(before["tables"]["aiProviders"]["rows"], 1);
    use blinko_core::ports::storage::{ObjectStorage, StorageKey, StoragePutOptions};
    let profile = blinko_infra::storage::S3Profile {
        id: "legacy".into(),
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: "blinko-p10-contract".into(),
        region: "us-east-1".into(),
        access_key_id: "minioadmin".into(),
        secret_access_key: "minioadmin".into(),
        upload_prefix: String::new(),
        r2: false,
        ..Default::default()
    };
    let key: String =
        sqlx::query_scalar("SELECT substring(path FROM 13) FROM attachments WHERE id=1")
            .fetch_one(&source)
            .await
            .unwrap();
    let key = StorageKey::parse(key).unwrap();
    let store = profile.build(1024).unwrap();
    let profiles = serde_json::to_string(&vec![profile]).unwrap();
    let inventory = |database: &str, output: &str| {
        Command::new(env!("CARGO_BIN_EXE_migrate-blinko"))
            .args(["audit-objects", root.join(output).to_str().unwrap()])
            .env("BLINKO_MIGRATION_SOURCE_DATABASE_URL", database)
            .env("BLINKO_MIGRATION_STORAGE_PROFILES", &profiles)
            .status()
            .unwrap()
    };
    assert!(!inventory(&source_url, "missing.json").success());
    assert!(
        !root.join("missing.json").exists(),
        "missing ordinary bytes must not publish acceptance"
    );
    store
        .put(
            &key,
            Box::pin(futures_util::stream::iter([Ok(b"real public bytes"
                .to_vec()
                .into())])),
            StoragePutOptions::default(),
        )
        .await
        .unwrap();
    assert!(inventory(&source_url, "source-objects.json").success());
    assert!(inventory(&target_url, "target-objects.json").success());
    let source_objects: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("source-objects.json")).unwrap()).unwrap();
    let target_objects: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("target-objects.json")).unwrap()).unwrap();
    assert_eq!(source_objects["objects"], target_objects["objects"]);
    assert_eq!(source_objects["ordinary_missing_objects_verified"], true);
    assert_eq!(source_objects["objects"][0]["size"], 17);
    assert_eq!(source_objects["objects"][1]["missing_folder_marker"], true);
    assert!(!source_objects.to_string().contains("minioadmin"));
    store.delete(&key).await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
