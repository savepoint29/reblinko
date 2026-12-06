//! Read-only source audit and explicitly isolated full-database-copy upgrade.
mod objects;
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeMap, path::Path};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Table {
    columns: Vec<String>,
    rows: u64,
    sha256: String,
}
#[derive(Serialize, Deserialize)]
struct Audit {
    format: String,
    tables: BTreeMap<String, Table>,
    attachment_paths: BTreeMap<String, u64>,
    ordinary_missing_objects_verified: bool,
    #[serde(default)]
    native_font_rows_added: u64,
}
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
async fn connect(name: &str) -> Result<PgPool> {
    let raw = std::env::var(name).map_err(|_| format!("set {name} securely"))?;
    PgPoolOptions::new()
        .max_connections(2)
        .connect(&raw)
        .await
        .map_err(|_| "database connection failed".into())
}
async fn table(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
    columns: &[String],
    font_ids: Option<&[i32]>,
) -> Result<Table> {
    let projected = columns
        .iter()
        .map(|c| quote(c))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT to_jsonb(t)::text FROM (SELECT {projected} FROM {} {}) t ORDER BY to_jsonb(t)::text",
        quote(name),
        if font_ids.is_some() {
            "WHERE id=ANY($1)"
        } else {
            ""
        }
    );
    let query = sqlx::query_scalar::<_, String>(&sql);
    let query = if let Some(ids) = font_ids {
        query.bind(ids)
    } else {
        query
    };
    let mut rows = query.fetch(&mut **tx);
    let mut hash = Sha256::new();
    let mut count = 0u64;
    while let Some(row) = rows.try_next().await? {
        if row.len() > 16 * 1024 * 1024 {
            return Err("audit row exceeds 16 MiB".into());
        }
        hash.update((row.len() as u64).to_be_bytes());
        hash.update(row.as_bytes());
        count += 1;
    }
    Ok(Table {
        columns: columns.to_vec(),
        rows: count,
        sha256: hex::encode(hash.finalize()),
    })
}
async fn audit(pool: &PgPool, expected: Option<&BTreeMap<String, Table>>) -> Result<Audit> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL TIME ZONE 'UTC'")
        .execute(&mut *tx)
        .await?;
    let names:Vec<String>=sqlx::query_scalar("SELECT tablename FROM pg_tables WHERE schemaname='public' AND tablename<>'_sqlx_migrations' ORDER BY tablename").fetch_all(&mut *tx).await?;
    let mut tables = BTreeMap::new();
    for name in names {
        let columns = if let Some(expected) = expected {
            let Some(t) = expected.get(&name) else {
                continue;
            };
            t.columns.clone()
        } else {
            sqlx::query_scalar("SELECT column_name FROM information_schema.columns WHERE table_schema='public' AND table_name=$1 ORDER BY ordinal_position").bind(&name).fetch_all(&mut *tx).await?
        };
        tables.insert(name.clone(), table(&mut tx, &name, &columns, None).await?);
    }
    let mut paths = BTreeMap::new();
    if tables.contains_key("attachments") {
        let rows: Vec<String> = sqlx::query_scalar("SELECT path FROM attachments ORDER BY id")
            .fetch_all(&mut *tx)
            .await?;
        for path in rows {
            let class = if path.starts_with("/api/file/") {
                "local"
            } else if path.starts_with("/api/s3file/") {
                "legacy_s3"
            } else if path.starts_with("/api/storage/") {
                "profile_s3"
            } else {
                "external_or_unknown"
            };
            *paths.entry(class.to_owned()).or_insert(0) += 1;
        }
    }
    tx.commit().await?;
    Ok(Audit {
        format: "blinko-p10-audit-v1".into(),
        tables,
        attachment_paths: paths,
        ordinary_missing_objects_verified: false,
        native_font_rows_added: 0,
    })
}
fn isolated_target(source: &str, target: &str) -> Result<()> {
    let source = url::Url::parse(source)?;
    let target = url::Url::parse(target)?;
    let name = target.path().trim_start_matches('/');
    if source.path() == target.path() {
        return Err("source and target must differ".into());
    }
    if !name.starts_with("blinko_p10_copy_") && !name.starts_with("p85_ci_") {
        return Err("target database name must start with blinko_p10_copy_".into());
    }
    Ok(())
}
async fn write(path: &Path, audit: &Audit) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut f = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    f.write_all(&serde_json::to_vec_pretty(audit)?).await?;
    f.sync_all().await?;
    Ok(())
}
async fn verify_original_fonts(
    pool: &PgPool,
    columns: &[String],
    original_ids: &[i32],
) -> Result<(Table, u64)> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL TIME ZONE 'UTC'")
        .execute(&mut *tx)
        .await?;
    let extra: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT to_jsonb(f) FROM fonts f WHERE NOT (id=ANY($1)) ORDER BY name")
            .bind(original_ids)
            .fetch_all(&mut *tx)
            .await?;
    if extra.len() > 2
        || extra.iter().any(|row| {
            let name = row["name"].as_str().unwrap_or("");
            row["fileData"] != serde_json::Value::Null
                || row["isLocal"] != false
                || match name {
                    "Roboto" => {
                        row["displayName"] != "Roboto"
                            || row["url"] != "/fonts/Roboto/font.css"
                            || row["isSystem"] != false
                            || row["weights"]
                                != serde_json::json!([100, 200, 300, 400, 500, 600, 700, 800, 900])
                            || row["category"] != "sans-serif"
                            || row["sortOrder"] != 0
                    }
                    "default" => {
                        row["displayName"] != "System default"
                            || row["url"] != serde_json::Value::Null
                            || row["isSystem"] != true
                            || row["weights"] != serde_json::json!([400])
                            || row["category"] != "sans-serif"
                            || row["sortOrder"] != -1
                    }
                    _ => true,
                }
        })
    {
        return Err("unrecognized added font rows; copy acceptance rejected".into());
    }
    let original = table(&mut tx, "fonts", columns, Some(original_ids)).await?;
    tx.commit().await?;
    Ok((original, extra.len() as u64))
}
async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str){
        Some("audit-objects") if args.len()==2=>{ objects::run(Path::new(&args[1])).await?; },
        Some("audit") if args.len()==2=>{
            let source=connect("BLINKO_MIGRATION_SOURCE_DATABASE_URL").await?;
            let audit=audit(&source,None).await?;write(Path::new(&args[1]),&audit).await?;
            println!("Read-only audit: {} tables; object byte/key reconciliation remains required",audit.tables.len());
        },
        Some("migrate-copy") if args.len()==3 && args[1]=="--confirm-isolated-copy"=>{
            let source_url=std::env::var("BLINKO_MIGRATION_SOURCE_DATABASE_URL")?;let target_url=std::env::var("BLINKO_MIGRATION_TARGET_DATABASE_URL")?;
            isolated_target(&source_url,&target_url)?;
            let source=connect("BLINKO_MIGRATION_SOURCE_DATABASE_URL").await?;let target=connect("BLINKO_MIGRATION_TARGET_DATABASE_URL").await?;
            let before=audit(&source,None).await?;let copy=audit(&target,Some(&before.tables)).await?;
            if before.tables!=copy.tables{eprintln!("Copy mismatch tables: {}",before.tables.iter().filter(|(name,table)|copy.tables.get(*name)!=Some(*table)).map(|(name,_)|name.as_str()).collect::<Vec<_>>().join(","));return Err("target is not a complete matching database copy; no migrations applied".into());}
            let original_fonts: Vec<i32> = if before.tables.contains_key("fonts") { sqlx::query_scalar("SELECT id FROM fonts ORDER BY id").fetch_all(&target).await? } else { vec![] };
            if before.tables.contains_key("tag") {
                let duplicate: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tag GROUP BY COALESCE(\"accountId\",0),COALESCE(parent,0),name HAVING count(*)>1)").fetch_one(&target).await?;
                if duplicate {return Err("legacy duplicate tags require a separate preservation plan; no schema migration applied".into());}
            }
            // Keep every original column/table, including deferred AI/config data.
            // A changed original value is a failed acceptance, never silently allowed.
            blinko_infra::postgres::migrate_pool(&target).await.map_err(|_|"copy schema upgrade failed; keep target offline and inspect")?;
            let mut after=audit(&target,Some(&before.tables)).await?;
            if let Some(fonts)=before.tables.get("fonts") {
                let (original,added)=verify_original_fonts(&target,&fonts.columns,&original_fonts).await?;
                after.tables.insert("fonts".into(),original);after.native_font_rows_added=added;
            }
            write(Path::new(&args[2]),&after).await?;
            if before.tables!=after.tables{eprintln!("Upgrade mismatch tables: {}",before.tables.iter().filter(|(name,table)|after.tables.get(*name)!=Some(*table)).map(|(name,_)|name.as_str()).collect::<Vec<_>>().join(","));return Err("original database values changed during upgrade; audit retained; target must remain offline".into());}
            println!("Copy-only schema upgrade verified: {} original tables unchanged. Configure isolated legacy storage and reconcile object bytes before startup.",after.tables.len());
        },
        _=>return Err("usage: migrate-blinko audit OUTPUT.json | audit-objects OUTPUT.json | migrate-copy --confirm-isolated-copy OUTPUT.json; URLs come from BLINKO_MIGRATION_SOURCE_DATABASE_URL / BLINKO_MIGRATION_TARGET_DATABASE_URL".into())
    }
    Ok(())
}
#[tokio::main]
async fn main() {
    if run().await.is_err() {
        eprintln!(
            "migration audit/upgrade failed; validate arguments, secure connection settings, complete copy and original-column parity; target must remain offline"
        );
        std::process::exit(1)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cannot_target_live_source_or_unmarked_database() {
        assert!(isolated_target("postgresql://a@host/prod", "postgresql://a@host/prod").is_err());
        assert!(isolated_target("postgresql://a@host/prod", "postgresql://a@host/other").is_err());
        assert!(
            isolated_target(
                "postgresql://a@host/prod",
                "postgresql://a@host/blinko_p10_copy_test"
            )
            .is_ok()
        );
    }
}
