//! Public delivery is a validating proxy, never an anonymous bucket URL.
use crate::storage::load_profiles;
use blinko_core::{AppError, AppResult};
use sqlx::PgPool;
fn db(_: sqlx::Error) -> AppError {
    AppError::unavailable("public delivery", "database operation failed")
}
fn denied() -> AppError {
    AppError::NotFound("public resource unavailable".into())
}
#[derive(serde::Serialize)]
pub struct Delivery {
    pub enabled: bool,
    pub url: Option<String>,
}
async fn eligible(pool: &PgPool, id: i64, require_enabled: bool) -> AppResult<(i64, String)> {
    let row:Option<(i32,String)>=sqlx::query_as(r#"SELECT a."accountId",a.path FROM attachments a WHERE a.id::bigint=$1 AND a."storageState"='ready' AND (NOT $2 OR a."publicDeliveryEnabled") AND EXISTS(SELECT 1 FROM notes n WHERE n."accountId"=a."accountId" AND (n.id=a."noteId" OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND n."isShare" AND NOT n."isRecycle" AND n."sharePassword"='' AND (n."shareExpiryDate" IS NULL OR n."shareExpiryDate">now()) AND (n."shareMaxView" IS NULL OR n."shareMaxView"<=0))"#).bind(id).bind(require_enabled).fetch_optional(pool).await.map_err(db)?;
    let (owner, path) = row.ok_or_else(denied)?;
    let profile = load_profiles(pool)
        .await?
        .into_iter()
        .find(|p| {
            path.starts_with(&format!("/api/storage/{}/", p.id))
                || (p.id == "legacy" && path.starts_with("/api/s3file/"))
        })
        .ok_or_else(denied)?;
    let origin = profile.public_cdn_origin.ok_or_else(denied)?;
    Ok((
        owner.into(),
        format!(
            "{}/api/v2/public-resources/{id}/content",
            origin.trim_end_matches('/')
        ),
    ))
}
pub async fn public_owner(pool: &PgPool, id: i64) -> AppResult<i64> {
    Ok(eligible(pool, id, true).await?.0)
}
pub async fn status(pool: &PgPool, actor: i64, id: i64) -> AppResult<Delivery> {
    let enabled:Option<bool>=sqlx::query_scalar("SELECT \"publicDeliveryEnabled\" FROM attachments WHERE id::bigint=$1 AND \"accountId\"::bigint=$2 AND \"storageState\"='ready'").bind(id).bind(actor).fetch_optional(pool).await.map_err(db)?;
    let enabled = enabled.ok_or_else(denied)?;
    let url = if enabled {
        eligible(pool, id, true).await.ok().map(|(_, u)| u)
    } else {
        None
    };
    Ok(Delivery { enabled, url })
}
pub async fn set(pool: &PgPool, actor: i64, id: i64, enabled: bool) -> AppResult<Delivery> {
    if enabled {
        let (owner, _) = eligible(pool, id, false).await?;
        if owner != actor {
            return Err(denied());
        }
    }
    let mut tx = pool.begin().await.map_err(db)?;
    // Serialize explicit publication with note edits/deletion via attachment row lock.
    let owned:Option<i32>=sqlx::query_scalar("SELECT id FROM attachments WHERE id::bigint=$1 AND \"accountId\"::bigint=$2 AND \"storageState\"='ready' FOR UPDATE").bind(id).bind(actor).fetch_optional(&mut *tx).await.map_err(db)?;
    owned.ok_or_else(denied)?;
    sqlx::query("UPDATE attachments SET \"publicDeliveryEnabled\"=$3,\"updatedAt\"=now() WHERE id::bigint=$1 AND \"accountId\"::bigint=$2").bind(id).bind(actor).bind(enabled).execute(&mut *tx).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    status(pool, actor, id).await
}
