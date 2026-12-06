use blinko_contract::oauth::{
    OAuthCode as Code, OAuthPasswordBootstrap as Bootstrap, OAuthPasswordConfirmation as Password,
    OAuthProof as Proof,
};
// Native OAuth routes. Callback errors are deliberately fixed and query-free in logs.
use crate::{
    ApiError, AppState, auth_user, authenticated_account_id, login_response, require_superadmin,
};
use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post, put},
};
use blinko_core::RequestContext;
use blinko_infra::oauth::{OAuthService, Provider, Start, http::Policy};
use serde::Deserialize;
use serde_json::{Value, json};
fn service(s: &AppState) -> blinko_core::AppResult<OAuthService> {
    Ok(OAuthService::new(
        s.postgres()?.clone(),
        s.auth.clone(),
        Policy::from_env(),
    ))
}
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/oauth/providers", get(providers))
        .route("/api/v2/oauth/admin/providers", get(admin_providers))
        .route("/api/v2/oauth/admin/providers/{id}", put(save))
        .route("/api/v2/oauth/admin/providers/{id}/test", post(test))
        .route("/api/v2/oauth/{id}/start", post(start))
        .route("/api/v2/oauth/{id}/callback", get(callback))
        .route("/api/v2/oauth/exchange", post(exchange))
        .route("/api/v2/oauth/confirm", post(confirm))
        .route("/api/v2/oauth/identities", get(identities))
        .route("/api/v2/oauth/identities/{id}/unlink", post(unlink))
        .route("/api/v2/oauth/password", post(password))
        .layer(axum::extract::DefaultBodyLimit::max(16384))
        .layer(axum::middleware::from_fn(no_cache))
}
async fn no_cache(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut r = next.run(request).await;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    r
}
fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|v| v.trim().strip_prefix("blinko_oauth="))
}
fn set_cookie(s: &OAuthService, browser: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "blinko_oauth={browser}; Path=/api/v2/oauth; HttpOnly; SameSite=Lax; Max-Age=600{}",
            if s.policy.secure_cookie() {
                "; Secure"
            } else {
                ""
            }
        ))
        .expect("fixed cookie alphabet"),
    );
    h
}
async fn providers(State(s): State<AppState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!(service(&s)?.providers(false).await?)))
}
async fn admin_providers(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&c)?;
    Ok(Json(json!(service(&s)?.providers(true).await?)))
}
async fn save(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
    Json(p): Json<Provider>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&c)?;
    Ok(Json(service(&s)?.save(&id, p).await?))
}
async fn test(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_superadmin(&c)?;
    Ok(Json(service(&s)?.test(&id).await?))
}
async fn start(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(p): Json<Start>,
) -> Result<impl IntoResponse, ApiError> {
    let service = service(&s)?;
    let browser = service.browser(cookie(&headers));
    let url = service
        .start(&id, p, c.actor.map(|a| a.account_id), &browser)
        .await?;
    Ok((
        set_cookie(&service, &browser),
        Json(json!({"authorization_url":url})),
    ))
}
#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}
async fn callback(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let service = match service(&s) {
        Ok(service) => service,
        Err(error) => return ApiError::from(error).into_response(),
    };
    let r = service
        .callback(
            &id,
            q.state.as_deref().unwrap_or(""),
            if q.error.is_some() {
                None
            } else {
                q.code.as_deref()
            },
            cookie(&headers).unwrap_or(""),
        )
        .await;
    let path = match r {
        Ok(code) => format!("/oauth-callback?code={code}"),
        Err(error) => {
            tracing::debug!(%error,"OAuth authorization failed");
            "/oauth-callback?error=authorization_failed".into()
        }
    };
    Redirect::to(&path).into_response()
}

async fn exchange(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(p): Json<Code>,
) -> Result<Json<Value>, ApiError> {
    let e = service(&s)?
        .exchange(&p.code, cookie(&headers).unwrap_or(""))
        .await?;
    Ok(Json(
        json!({"user":auth_user(e.login.account),"token":e.login.token,"proof":e.proof,"return_path":e.return_path}),
    ))
}

async fn confirm(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    headers: HeaderMap,
    Json(p): Json<Password>,
) -> Result<impl IntoResponse, ApiError> {
    let service = service(&s)?;
    let browser = service.browser(cookie(&headers));
    let proof = service
        .confirm_password(authenticated_account_id(&c)?, &p.password, &browser)
        .await?;
    Ok((set_cookie(&service, &browser), Json(json!({"proof":proof}))))
}
async fn identities(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        service(&s)?
            .identities(authenticated_account_id(&c)?)
            .await?,
    ))
}

async fn unlink(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(p): Json<Proof>,
) -> Result<Json<Value>, ApiError> {
    service(&s)?
        .unlink(
            authenticated_account_id(&c)?,
            &id,
            &p.proof,
            cookie(&headers).unwrap_or(""),
        )
        .await?;
    Ok(Json(json!({"ok":true})))
}

async fn password(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    headers: HeaderMap,
    Json(p): Json<Bootstrap>,
) -> Result<Json<blinko_contract::api::LoginResponse>, ApiError> {
    Ok(Json(login_response(
        service(&s)?
            .bootstrap_password(
                authenticated_account_id(&c)?,
                &p.proof,
                cookie(&headers).unwrap_or(""),
                &p.password,
            )
            .await?,
    )))
}
