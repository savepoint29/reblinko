//! Opaque, short-lived media capabilities. Only digests are persisted.
use blinko_core::{AppError, AppResult};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
#[derive(FromRow)]
pub struct MediaGrant {
    pub attachment_id: i64,
    pub account_id: i64,
    pub auth_version: Option<i64>,
    pub share_key: Option<String>,
    pub share_ticket: Option<String>,
}
fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("media grants", e.to_string())
}
pub async fn issue(
    pool: &PgPool,
    id: i64,
    account: i64,
    share: Option<(&str, &str)>,
) -> AppResult<String> {
    let version: Option<i64> = if share.is_none() {
        Some(
            sqlx::query_scalar("SELECT \"authVersion\" FROM accounts WHERE id=$1")
                .bind(account as i32)
                .fetch_one(pool)
                .await
                .map_err(db)?,
        )
    } else {
        None
    };
    persist(pool, id, account, share, version).await
}
/// Bind the version observed by authentication, rather than a later DB version.
pub async fn issue_authenticated(
    pool: &PgPool,
    id: i64,
    account: i64,
    version: i64,
) -> AppResult<String> {
    persist(pool, id, account, None, Some(version)).await
}
async fn persist(
    pool: &PgPool,
    id: i64,
    account: i64,
    share: Option<(&str, &str)>,
    version: Option<i64>,
) -> AppResult<String> {
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    sqlx::query("DELETE FROM media_grants WHERE expires_at <= now() ")
        .execute(pool)
        .await
        .map_err(db)?;
    sqlx::query("INSERT INTO media_grants(token_hash,attachment_id,account_id,auth_version,share_key,share_ticket,expires_at) VALUES($1,$2,$3,$4,$5,$6,now()+interval '5 minutes')")
 .bind(digest(&token)).bind(id).bind(account).bind(version).bind(share.map(|s|s.0)).bind(share.map(|s|s.1)).execute(pool).await.map_err(db)?;
    Ok(token)
}
pub async fn lookup(pool: &PgPool, token: &str) -> AppResult<MediaGrant> {
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Forbidden("Media grant expired or revoked".into()));
    }
    sqlx::query_as("SELECT attachment_id,account_id,auth_version,share_key,share_ticket FROM media_grants g WHERE token_hash=$1 AND expires_at>now() AND (auth_version IS NULL OR EXISTS (SELECT 1 FROM accounts a WHERE a.id=g.account_id AND a.\"authVersion\"=g.auth_version))")
 .bind(digest(token)).fetch_optional(pool).await.map_err(db)?.ok_or(AppError::Forbidden("Media grant expired or revoked".into()))
}
