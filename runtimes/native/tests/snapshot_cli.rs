//! The snapshot binary, exercised the way an operator runs it.
//!
//! The library round trip is covered by unit tests; what they cannot prove is that a
//! real process can be pointed at a real database file. Two things only appear here:
//! exporting a path that does not exist (the library would create an empty database
//! and cheerfully export it), and importing twice (the second run must refuse rather
//! than merge).
use std::process::Command;

use blinko_infra::sqlite::database::SqliteDatabase;

fn snapshot_binary() -> &'static str {
    env!("CARGO_BIN_EXE_blinko-snapshot")
}

async fn seeded(path: &std::path::Path) -> SqliteDatabase {
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    sqlx::query::<sqlx::Sqlite>(
        r#"INSERT INTO "accounts"("id","name","password") VALUES(1,'owner','hash')"#,
    )
    .execute(database.pool())
    .await
    .expect("account");
    database
}

#[tokio::test]
async fn export_import_round_trip_between_two_sqlite_files() {
    let directory = std::env::temp_dir().join(format!("blinko-snapshot-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let source = directory.join("source.db");
    let target = directory.join("target.db");
    let file = directory.join("snapshot.json");
    let _database = seeded(&source).await;

    let export = Command::new(snapshot_binary())
        .args(["export", "--database"])
        .arg(&source)
        .args(["--file"])
        .arg(&file)
        .output()
        .expect("runs export");
    assert!(
        export.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&export.stderr)
    );
    assert!(file.exists(), "export must write the snapshot");

    let import = Command::new(snapshot_binary())
        .args(["import", "--database"])
        .arg(&target)
        .args(["--file"])
        .arg(&file)
        .output()
        .expect("runs import");
    assert!(
        import.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&import.stderr)
    );

    let imported = SqliteDatabase::open(target.to_string_lossy().as_ref())
        .await
        .expect("opens the target");
    let accounts: i64 =
        sqlx::query_scalar::<sqlx::Sqlite, i64>(r#"SELECT count(*) FROM "accounts""#)
            .fetch_one(imported.pool())
            .await
            .expect("count");
    assert_eq!(accounts, 1, "the seeded account must survive the trip");

    // A second import must refuse: the target now holds application data, and
    // merging two libraries silently is worse than failing.
    let again = Command::new(snapshot_binary())
        .args(["import", "--database"])
        .arg(&target)
        .args(["--file"])
        .arg(&file)
        .output()
        .expect("runs import");
    assert!(
        !again.status.success(),
        "a non-empty target must be refused"
    );
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("not empty"),
        "the refusal must name the reason: {}",
        String::from_utf8_lossy(&again.stderr)
    );
}

#[tokio::test]
async fn exporting_a_missing_database_is_an_error_not_an_empty_snapshot() {
    let directory = std::env::temp_dir().join(format!("blinko-snapshot-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("temp directory");
    let missing = directory.join("absent.db");
    let file = directory.join("snapshot.json");

    let export = Command::new(snapshot_binary())
        .args(["export", "--database"])
        .arg(&missing)
        .args(["--file"])
        .arg(&file)
        .output()
        .expect("runs export");

    assert!(
        !export.status.success(),
        "a typo must not look like success"
    );
    assert!(
        !file.exists(),
        "no snapshot may be written for a database that was never there"
    );
    assert!(
        String::from_utf8_lossy(&export.stderr).contains("does not exist"),
        "the error must say what is missing: {}",
        String::from_utf8_lossy(&export.stderr)
    );
}
