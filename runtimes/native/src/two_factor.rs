//! Native and legacy HTTP routes for 2FA (TOTP) enrollment and Blinko 1.8.9-aligned
//! one-time login challenge verification (5 min TTL, 5 attempts, 60 req/5min/IP rate limit).

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, FromRequestParts, State},
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_contract::api::{
    DisableTwoFactorRequest, EnableTwoFactorRequest, LoginResponse, TwoFactorMutationResponse,
    TwoFactorSetupResponse, TwoFactorStatusResponse, VerifyTwoFactorRequest,
};
use blinko_core::{AppError, AppResult, RequestContext};
use blinko_infra::two_factor::{self, CreatedChallenge};
use serde::Deserialize;
use serde_json::json;

use crate::{
    ApiError, AppState, authenticated_account_id, database_handle::DatabaseHandle, login_response,
};

const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(5 * 60);
const RATE_LIMIT_MAX_REQUESTS: usize = 60;
const RATE_LIMIT_MAX_KEYS: usize = 4096;
const TRUSTED_PROXIES_ENV: &str = "BLINKO_TRUSTED_PROXIES";

#[derive(Clone, Default)]
struct VerifyRateLimiter {
    inner: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl VerifyRateLimiter {
    fn check(&self, key: &str) -> Result<(), ()> {
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= RATE_LIMIT_MAX_KEYS && !map.contains_key(key) {
            map.retain(|_, q| {
                while q
                    .front()
                    .is_some_and(|t| now.duration_since(*t) >= RATE_LIMIT_WINDOW)
                {
                    q.pop_front();
                }
                !q.is_empty()
            });
            if map.len() >= RATE_LIMIT_MAX_KEYS {
                return Err(());
            }
        }
        let entries = map.entry(key.to_owned()).or_default();
        while entries
            .front()
            .is_some_and(|t| now.duration_since(*t) >= RATE_LIMIT_WINDOW)
        {
            entries.pop_front();
        }
        if entries.len() >= RATE_LIMIT_MAX_REQUESTS {
            return Err(());
        }
        entries.push_back(now);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum IpCidr {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl IpCidr {
    fn parse(raw: &str) -> Option<Self> {
        let entry = raw.trim();
        if entry.is_empty() {
            return None;
        }
        if let Some((ip_part, prefix_part)) = entry.split_once('/') {
            let ip: IpAddr = ip_part.trim().parse().ok()?;
            let prefix: u32 = prefix_part.trim().parse().ok()?;
            match ip {
                IpAddr::V4(v4) if prefix <= 32 => {
                    let mask = if prefix == 0 {
                        0
                    } else {
                        !0u32 << (32 - prefix)
                    };
                    Some(Self::V4 {
                        network: u32::from(v4) & mask,
                        mask,
                    })
                }
                IpAddr::V6(v6) if prefix <= 128 => {
                    let mask = if prefix == 0 {
                        0
                    } else {
                        !0u128 << (128 - prefix)
                    };
                    Some(Self::V6 {
                        network: u128::from(v6) & mask,
                        mask,
                    })
                }
                _ => None,
            }
        } else {
            let ip = canonical_ip(entry.parse().ok()?);
            match ip {
                IpAddr::V4(v4) => Some(Self::V4 {
                    network: u32::from(v4),
                    mask: !0u32,
                }),
                IpAddr::V6(v6) => Some(Self::V6 {
                    network: u128::from(v6),
                    mask: !0u128,
                }),
            }
        }
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == network,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == network,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct TrustedProxies {
    cidrs: Vec<IpCidr>,
}

impl TrustedProxies {
    fn from_env() -> Self {
        match std::env::var(TRUSTED_PROXIES_ENV) {
            Ok(raw) => Self::parse(&raw),
            Err(_) => Self::default(),
        }
    }

    fn parse(raw: &str) -> Self {
        let mut cidrs = Vec::new();
        for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match IpCidr::parse(token) {
                Some(cidr) => cidrs.push(cidr),
                None => tracing::warn!(
                    entry = %token,
                    env = TRUSTED_PROXIES_ENV,
                    "ignoring invalid trusted proxy entry"
                ),
            }
        }
        Self { cidrs }
    }

    fn contains(&self, ip: IpAddr) -> bool {
        self.cidrs.iter().any(|cidr| cidr.contains(ip))
    }

    fn client_ip_key(&self, peer: Option<SocketAddr>, headers: &HeaderMap) -> String {
        let Some(peer_ip) = peer.map(|addr| canonical_ip(addr.ip())) else {
            return "unknown".to_owned();
        };
        if !self.contains(peer_ip) {
            return peer_ip.to_string();
        }

        // Walk X-Forwarded-For from right to left so client-spoofed left-most
        // values cannot override the address appended by trusted proxies.
        // If X-Forwarded-For is absent or malformed, fall back to the TCP peer IP.
        for header_value in headers.get_all("x-forwarded-for").iter().rev() {
            let Ok(text) = header_value.to_str() else {
                break;
            };
            for part in text
                .split(',')
                .rev()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let Ok(parsed) = part.parse::<IpAddr>() else {
                    return peer_ip.to_string();
                };
                let ip = canonical_ip(parsed);
                if !self.contains(ip) {
                    return ip.to_string();
                }
            }
        }

        peer_ip.to_string()
    }
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

struct PeerAddr(Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for PeerAddr {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0),
        ))
    }
}

pub(crate) fn router() -> Router<AppState> {
    let limiter = VerifyRateLimiter::default();
    let trusted_proxies = Arc::new(TrustedProxies::from_env());
    Router::new()
        .route("/api/v2/auth/verify-2fa", post(verify_native))
        .route("/api/v2/auth/2fa/status", get(status))
        .route("/api/v2/auth/2fa/setup", post(setup))
        .route("/api/v2/auth/2fa/enable", post(enable))
        .route("/api/v2/auth/2fa/disable", post(disable))
        .route("/api/auth/verify-2fa", post(verify_legacy))
        .layer(Extension(limiter))
        .layer(Extension(trusted_proxies))
}

pub(crate) async fn create_challenge(
    handle: &DatabaseHandle,
    account_id: i64,
    auth_version: i64,
) -> AppResult<CreatedChallenge> {
    match handle {
        DatabaseHandle::Postgres(pool) => {
            two_factor::postgres::create_challenge(pool, account_id, auth_version).await
        }
        DatabaseHandle::Sqlite(pool) => {
            two_factor::sqlite::create_challenge(pool, account_id, auth_version).await
        }
    }
}

async fn verify_challenge(
    handle: &DatabaseHandle,
    challenge: &str,
    code: &str,
) -> AppResult<blinko_core::domain::account::Account> {
    match handle {
        DatabaseHandle::Postgres(pool) => {
            two_factor::postgres::verify_challenge(pool, challenge, code).await
        }
        DatabaseHandle::Sqlite(pool) => {
            two_factor::sqlite::verify_challenge(pool, challenge, code).await
        }
    }
}

fn has_usable_local_password(account: &blinko_core::domain::account::Account) -> bool {
    account.password_hash.starts_with("pbkdf2:")
}

fn verify_local_password(
    state: &AppState,
    account: &blinko_core::domain::account::Account,
    current_password: Option<&str>,
) -> AppResult<()> {
    let provided = current_password.unwrap_or_default();
    if provided.is_empty() || !state.auth.verify_account_password(account, provided) {
        return Err(AppError::Unauthorized(
            "current password is required and must be valid".into(),
        ));
    }
    Ok(())
}

fn verify_local_password_if_present(
    state: &AppState,
    account: &blinko_core::domain::account::Account,
    current_password: Option<&str>,
) -> AppResult<()> {
    if has_usable_local_password(account) {
        verify_local_password(state, account, current_password)?;
    }
    Ok(())
}

async fn status(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
) -> Result<Json<TwoFactorStatusResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let status = match state.database.handle() {
        DatabaseHandle::Postgres(pool) => two_factor::postgres::status(&pool, account_id).await?,
        DatabaseHandle::Sqlite(pool) => two_factor::sqlite::status(&pool, account_id).await?,
    };
    Ok(Json(TwoFactorStatusResponse {
        enabled: status.enabled,
    }))
}

async fn setup(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
) -> Result<Json<TwoFactorSetupResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let account = state.auth.profile(account_id).await?;
    if !has_usable_local_password(&account) {
        return Err(AppError::Forbidden(
            "set a local password before enabling two-factor authentication".into(),
        )
        .into());
    }
    let current = match state.database.handle() {
        DatabaseHandle::Postgres(pool) => two_factor::postgres::status(&pool, account_id).await?,
        DatabaseHandle::Sqlite(pool) => two_factor::sqlite::status(&pool, account_id).await?,
    };
    if current.enabled {
        return Err(
            AppError::Conflict("two-factor authentication is already enabled".into()).into(),
        );
    }
    let generated = two_factor::begin_setup(&account.name);
    Ok(Json(TwoFactorSetupResponse {
        secret: generated.secret,
        otpauth_url: generated.otpauth_url,
    }))
}

async fn enable(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Json(request): Json<EnableTwoFactorRequest>,
) -> Result<Json<TwoFactorMutationResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let account = state.auth.profile(account_id).await?;
    if !has_usable_local_password(&account) {
        return Err(AppError::Forbidden(
            "set a local password before enabling two-factor authentication".into(),
        )
        .into());
    }
    verify_local_password(&state, &account, request.current_password.as_deref())?;

    let updated = match state.database.handle() {
        DatabaseHandle::Postgres(pool) => {
            two_factor::postgres::enable(
                &pool,
                account_id,
                account.auth_version,
                &request.secret,
                &request.code,
            )
            .await?
        }
        DatabaseHandle::Sqlite(pool) => {
            two_factor::sqlite::enable(
                &pool,
                account_id,
                account.auth_version,
                &request.secret,
                &request.code,
            )
            .await?
        }
    };
    let issued = state.auth.issue_verified_session(&updated)?;
    Ok(Json(TwoFactorMutationResponse {
        enabled: true,
        token: issued.token,
    }))
}

async fn disable(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Json(request): Json<DisableTwoFactorRequest>,
) -> Result<Json<TwoFactorMutationResponse>, ApiError> {
    let account_id = authenticated_account_id(&context)?;
    let account = state.auth.profile(account_id).await?;
    verify_local_password_if_present(&state, &account, request.current_password.as_deref())?;

    let updated = match state.database.handle() {
        DatabaseHandle::Postgres(pool) => {
            two_factor::postgres::disable(&pool, account_id, account.auth_version, &request.code)
                .await?
        }
        DatabaseHandle::Sqlite(pool) => {
            two_factor::sqlite::disable(&pool, account_id, account.auth_version, &request.code)
                .await?
        }
    };
    let issued = state.auth.issue_session_for_account(&updated)?;
    Ok(Json(TwoFactorMutationResponse {
        enabled: false,
        token: issued.token,
    }))
}

async fn verify_native(
    State(state): State<AppState>,
    Extension(limiter): Extension<VerifyRateLimiter>,
    Extension(trusted_proxies): Extension<Arc<TrustedProxies>>,
    PeerAddr(peer): PeerAddr,
    headers: HeaderMap,
    Json(request): Json<VerifyTwoFactorRequest>,
) -> Response {
    let key = trusted_proxies.client_ip_key(peer, &headers);
    if limiter.check(&key).is_err() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too many two-factor verification attempts; try again later" })),
        )
            .into_response();
    }
    let handle = state.database.handle();
    match verify_challenge(&handle, &request.challenge, &request.code).await {
        Ok(account) => match state.auth.issue_verified_session(&account) {
            Ok(result) => Json::<LoginResponse>(login_response(result)).into_response(),
            Err(err) => ApiError::from(err).into_response(),
        },
        Err(err) => ApiError::from(err).into_response(),
    }
}

#[derive(Deserialize)]
struct LegacyVerifyTwoFactorRequest {
    challenge: String,
    #[serde(alias = "token")]
    code: String,
}

async fn verify_legacy(
    State(state): State<AppState>,
    Extension(limiter): Extension<VerifyRateLimiter>,
    Extension(trusted_proxies): Extension<Arc<TrustedProxies>>,
    PeerAddr(peer): PeerAddr,
    headers: HeaderMap,
    Json(request): Json<LegacyVerifyTwoFactorRequest>,
) -> Response {
    let key = trusted_proxies.client_ip_key(peer, &headers);
    if limiter.check(&key).is_err() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Too many verification attempts" })),
        )
            .into_response();
    }
    let handle = state.database.handle();
    match verify_challenge(&handle, &request.challenge, &request.code).await {
        Ok(account) => match state.auth.issue_verified_session(&account) {
            Ok(result) => {
                let legacy: blinko_compat::legacy_auth::LegacyLoginResponse =
                    login_response(result).into();
                Json(legacy).into_response()
            }
            Err(err) => ApiError::from(err).into_response(),
        },
        Err(err) => ApiError::from(err).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn sock_v4(a: u8, b: u8, c: u8, d: u8) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, d)), 44321)
    }

    #[test]
    fn direct_deployments_use_peer_ip_and_ignore_forwarded_headers() {
        let proxies = TrustedProxies::default();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        headers.insert("x-real-ip", HeaderValue::from_static("5.6.7.8"));

        assert_eq!(
            proxies.client_ip_key(Some(sock_v4(198, 51, 100, 10)), &headers),
            "198.51.100.10"
        );
        assert_eq!(
            proxies.client_ip_key(Some(sock_v4(198, 51, 100, 11)), &headers),
            "198.51.100.11"
        );
        // IPv4-mapped IPv6 sockets canonicalize to IPv4
        let mapped = SocketAddr::new(
            IpAddr::V6(Ipv4Addr::new(203, 0, 113, 5).to_ipv6_mapped()),
            1234,
        );
        assert_eq!(proxies.client_ip_key(Some(mapped), &headers), "203.0.113.5");
        // Missing peer info never trusts forwarded headers
        assert_eq!(proxies.client_ip_key(None, &headers), "unknown");
    }

    #[test]
    fn trusted_proxies_extract_rightmost_untrusted_ip_and_block_spoofing() {
        let proxies = TrustedProxies::parse("127.0.0.1, 10.0.0.0/8, ::1, invalid-entry");
        let mut headers = HeaderMap::new();
        // Attacker spoofed "1.1.1.1" on the left; reverse proxy appended real client "203.0.113.9"
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.1.1.1, 203.0.113.9, 10.1.2.3"),
        );

        // From a trusted proxy -> returns right-most untrusted client IP
        assert_eq!(
            proxies.client_ip_key(Some(sock_v4(127, 0, 0, 1)), &headers),
            "203.0.113.9"
        );
        assert_eq!(
            proxies.client_ip_key(
                Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8080)),
                &headers
            ),
            "203.0.113.9"
        );

        // From an UNTRUSTED peer -> ignores X-Forwarded-For completely
        assert_eq!(
            proxies.client_ip_key(Some(sock_v4(198, 51, 100, 42)), &headers),
            "198.51.100.42"
        );

        // Without X-Forwarded-For (or when malformed), ignore X-Real-IP and fall back to peer IP
        let mut real_ip_only = HeaderMap::new();
        real_ip_only.insert("x-real-ip", HeaderValue::from_static("198.51.100.77"));
        assert_eq!(
            proxies.client_ip_key(Some(sock_v4(10, 0, 0, 5)), &real_ip_only),
            "10.0.0.5"
        );
        real_ip_only.insert("x-forwarded-for", HeaderValue::from_static("not-an-ip"));
        assert_eq!(
            proxies.client_ip_key(Some(sock_v4(10, 0, 0, 5)), &real_ip_only),
            "10.0.0.5"
        );
    }
}
