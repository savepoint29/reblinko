use crate::{ApiError, AppState};
use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    routing::{get, post},
};
use blinko_contract::api::AuthUser;
use blinko_core::{RequestContext, application::accounts::AccountService};
use blinko_infra::{
    accounts::PostgresAccountDirectory,
    auth::{LegacyPasswordHasher, LegacyPasswordVerifier},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
fn service(s: &AppState) -> blinko_core::AppResult<AccountService> {
    Ok(AccountService::new(
        Arc::new(PostgresAccountDirectory::new(s.postgres()?.clone())),
        Arc::new(LegacyPasswordHasher),
        Arc::new(LegacyPasswordVerifier),
    ))
}
fn public(a: blinko_core::domain::account::Account) -> AuthUser {
    AuthUser {
        id: a.id,
        name: a.name,
        role: a.role,
        nickname: a.nickname,
        image: a.image,
    }
}
#[derive(Serialize)]
struct Users {
    users: Vec<AuthUser>,
}
#[derive(Deserialize)]
struct Credentials {
    name: String,
    password: String,
}
#[derive(Deserialize)]
struct Profile {
    nickname: String,
    image: String,
}
#[derive(Deserialize)]
struct Password {
    old_password: String,
    new_password: String,
}
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/users", get(list).post(create))
        .route("/api/v2/user-directory", get(directory))
        .route("/api/v2/users/register", post(register))
        .route(
            "/api/v2/users/me/token",
            get(private_token).post(rotate_token),
        )
        .route("/api/v2/users/me/mcp-token", post(mcp_token))
        .route("/api/v2/users/{id}/password-reset", post(reset_password))
        .route(
            "/api/v2/users/{id}",
            get(detail).patch(update).delete(delete),
        )
        .route("/api/v2/users/{id}/password", post(password))
}
async fn list(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Users>, ApiError> {
    Ok(Json(Users {
        users: service(&s)?
            .list(&c)
            .await?
            .into_iter()
            .map(public)
            .collect(),
    }))
}
async fn register(
    State(s): State<AppState>,
    Json(i): Json<Credentials>,
) -> Result<Json<AuthUser>, ApiError> {
    Ok(Json(public(
        service(&s)?.register(&i.name, &i.password).await?,
    )))
}
async fn create(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Json(i): Json<Credentials>,
) -> Result<Json<AuthUser>, ApiError> {
    Ok(Json(public(
        service(&s)?.create_user(&c, &i.name, &i.password).await?,
    )))
}
async fn detail(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<AuthUser>, ApiError> {
    Ok(Json(public(service(&s)?.detail(&c, id).await?)))
}
async fn update(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(i): Json<Profile>,
) -> Result<Json<AuthUser>, ApiError> {
    Ok(Json(public(
        service(&s)?
            .update_profile(&c, id, &i.nickname, &i.image)
            .await?,
    )))
}
async fn delete(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<axum::http::StatusCode, ApiError> {
    service(&s)?.delete(&c, id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
async fn password(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(i): Json<Password>,
) -> Result<axum::http::StatusCode, ApiError> {
    service(&s)?
        .update_password(&c, id, &i.old_password, &i.new_password)
        .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct DirectoryUser {
    id: i64,
    name: String,
    nickname: String,
    image: String,
}
async fn directory(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Vec<DirectoryUser>>, ApiError> {
    Ok(Json(
        service(&s)?
            .public_directory(&c)
            .await?
            .into_iter()
            .map(|a| DirectoryUser {
                id: a.id,
                name: a.name,
                nickname: a.nickname,
                image: a.image,
            })
            .collect(),
    ))
}

#[derive(Serialize)]
struct PrivateToken {
    token: String,
}
fn owner_id(c: &RequestContext) -> Result<i64, blinko_core::AppError> {
    c.actor
        .as_ref()
        .map(|a| a.account_id)
        .ok_or_else(|| blinko_core::AppError::Unauthorized("authentication required".into()))
}
async fn private_token(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<PrivateToken>, ApiError> {
    Ok(Json(PrivateToken {
        token: s.auth.profile(owner_id(&c)?).await?.api_token,
    }))
}
async fn rotate_token(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<PrivateToken>, ApiError> {
    Ok(Json(PrivateToken {
        token: s.auth.rotate_api_token(owner_id(&c)?).await?,
    }))
}
async fn mcp_token(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<PrivateToken>, ApiError> {
    Ok(Json(PrivateToken {
        token: s.auth.issue_mcp_token(owner_id(&c)?).await?,
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetPassword {
    new_password: String,
}
async fn reset_password(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(i): Json<ResetPassword>,
) -> Result<axum::http::StatusCode, ApiError> {
    service(&s)?.reset_password(&c, id, &i.new_password).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
