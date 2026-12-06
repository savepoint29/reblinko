//! Moves application data between a PostgreSQL and an SQLite database.
//!
//! The library in `blinko_infra::platform_snapshot` does the work; what was missing
//! was any way to invoke it. Without this binary the only caller was the test suite,
//! which is why "PG↔SQLite round trip" was still listed as unverified.
//!
//! Usage:
//!
//! ```text
//! blinko-snapshot export --database postgres://user:pass@host/db --file snap.json
//! blinko-snapshot import --database sqlite:/var/lib/blinko/blinko.db --file snap.json
//! ```
//!
//! Import refuses a target that already holds application data. That is the library's
//! rule, not this binary's: merging two libraries silently is worse than failing.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use blinko_infra::platform_snapshot::{self, Snapshot};
use blinko_infra::sqlite::database::SqliteDatabase;
use sqlx::PgPool;

enum Action {
    Export,
    Import,
}

struct Args {
    action: Action,
    database: String,
    file: PathBuf,
}

fn usage() -> &'static str {
    "usage: blinko-snapshot <export|import> --database <url> --file <path>\n\
     \n\
     A postgres:// or postgresql:// URL selects PostgreSQL; anything else is treated\n\
     as an SQLite path. Export never migrates or writes to the source. Import migrates\n\
     the target and refuses one that already holds application data."
}

fn parse() -> Result<Args, String> {
    let mut arguments = std::env::args().skip(1);
    let action = match arguments.next().as_deref() {
        Some("export") => Action::Export,
        Some("import") => Action::Import,
        Some(other) => return Err(format!("unknown action {other}")),
        None => return Err("missing action".to_owned()),
    };
    let mut database = None;
    let mut file = None;
    while let Some(flag) = arguments.next() {
        let value = arguments
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--database" => database = Some(value),
            "--file" => file = Some(PathBuf::from(value)),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(Args {
        action,
        database: database.ok_or("missing --database")?,
        file: file.ok_or("missing --file")?,
    })
}

fn is_postgres(url: &str) -> bool {
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

/// The file an SQLite URL names, for the existence check only.
fn sqlite_path(url: &str) -> &str {
    url.strip_prefix("sqlite:")
        .unwrap_or(url)
        .split('?')
        .next()
        .unwrap_or(url)
}

fn summarize(snapshot: &Snapshot) {
    let rows: usize = snapshot.tables.values().map(|table| table.rows.len()).sum();
    println!(
        "{} tables, {} rows, {} excluded",
        snapshot.tables.len(),
        rows,
        snapshot.excluded.len()
    );
    for (name, table) in &snapshot.tables {
        println!("  {name}: {}", table.rows.len());
    }
    println!(
        "note: snapshot excludes object bytes (attachments, avatars); move the storage \
         directory separately"
    );
}

async fn export(args: &Args) -> Result<(), String> {
    let snapshot = if is_postgres(&args.database) {
        let pool = PgPool::connect(&args.database)
            .await
            .map_err(|error| format!("connect: {error}"))?;
        platform_snapshot::export_postgres(&pool).await
    } else {
        let path = sqlite_path(&args.database);
        if !Path::new(path).exists() {
            // Opening would create and migrate an empty database, and the export
            // would then be a valid, empty snapshot of nothing.
            return Err(format!("{path} does not exist"));
        }
        let database = SqliteDatabase::open_unmigrated(&args.database)
            .await
            .map_err(|error| format!("open: {error}"))?;
        platform_snapshot::export_sqlite(database.pool()).await
    }
    .map_err(|error| format!("export: {error}"))?;

    let json = serde_json::to_vec_pretty(&snapshot).map_err(|error| format!("encode: {error}"))?;
    std::fs::write(&args.file, json).map_err(|error| format!("write: {error}"))?;
    summarize(&snapshot);
    println!("wrote {}", args.file.display());
    Ok(())
}

async fn import(args: &Args) -> Result<(), String> {
    let bytes = std::fs::read(&args.file).map_err(|error| format!("read: {error}"))?;
    let snapshot: Snapshot =
        serde_json::from_slice(&bytes).map_err(|error| format!("decode: {error}"))?;
    // The checksum is the only thing that makes "this file is the snapshot it claims
    // to be" a checked fact rather than a filename.
    snapshot
        .validate()
        .map_err(|error| format!("invalid snapshot: {error}"))?;

    if is_postgres(&args.database) {
        let pool = PgPool::connect(&args.database)
            .await
            .map_err(|error| format!("connect: {error}"))?;
        blinko_infra::postgres::migrate_pool(&pool)
            .await
            .map_err(|error| format!("migrate: {error}"))?;
        platform_snapshot::import_postgres(&pool, &snapshot).await
    } else {
        // `open` runs the embedded migrations first, so the import lands on the
        // current schema instead of on whatever the file happened to be created with.
        let database = SqliteDatabase::open(&args.database)
            .await
            .map_err(|error| format!("open: {error}"))?;
        platform_snapshot::import_sqlite(database.pool(), &snapshot).await
    }
    .map_err(|error| format!("import: {error}"))?;

    summarize(&snapshot);
    println!("imported into {}", args.database);
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let result = match args.action {
        Action::Export => export(&args).await,
        Action::Import => import(&args).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
