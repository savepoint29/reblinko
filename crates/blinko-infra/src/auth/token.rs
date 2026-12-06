use std::{
    env,
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use blinko_core::{
    AppError, AppResult,
    domain::account::Account,
    ports::auth::{TokenService, VerifiedToken},
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

const SESSION_TTL_SECONDS: u64 = 60 * 60 * 24 * 30;
const API_TOKEN_TTL_SECONDS: u64 = 60 * 60 * 24 * 365 * 100;
const DEFAULT_NEXTAUTH_SECRET: &str = "my_ultra_secure_nextauth_secret";
const JWT_CONFIG_KEY: &str = "JWT_SECRET";
const JWT_SECRET_LOCK: i64 = 0x424C_494E_4B4F;

#[derive(Clone)]
pub struct LegacyJwtTokenService {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
}

impl std::fmt::Debug for LegacyJwtTokenService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyJwtTokenService")
            .finish_non_exhaustive()
    }
}

impl LegacyJwtTokenService {
    #[must_use]
    pub fn new(secret: impl AsRef<[u8]>) -> Self {
        let secret = secret.as_ref();
        Self {
            encoding_key: EncodingKey::from_secret(secret),
            decoding_key: DecodingKey::from_secret(secret),
        }
    }
}

#[derive(Debug, Serialize)]
struct SessionClaims<'a> {
    sub: i64,
    name: &'a str,
    role: &'a str,
    #[serde(rename = "twoFactorVerified")]
    two_factor_verified: bool,
    exp: u64,
    iat: u64,
    auth_version: i64,
    jti: String,
}

#[derive(Debug, Serialize)]
struct ApiTokenClaims<'a> {
    sub: String,
    name: &'a str,
    role: &'a str,
    exp: u64,
    iat: u64,
    auth_version: i64,
    jti: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<&'a [String]>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Subject {
    Number(i64),
    String(String),
}

impl Subject {
    fn account_id(&self) -> AppResult<i64> {
        match self {
            Self::Number(id) => Ok(*id),
            Self::String(id) => id
                .parse()
                .map_err(|_| AppError::Unauthorized("invalid token subject".to_owned())),
        }
    }
}

#[derive(Debug, Deserialize)]
struct AnyClaims {
    #[serde(default)]
    auth_version: Option<i64>,
    sub: Subject,
    name: String,
    role: String,
    #[serde(rename = "twoFactorVerified", default)]
    two_factor_verified: Option<bool>,
    #[serde(default)]
    permissions: Option<Vec<String>>,
}

impl TokenService for LegacyJwtTokenService {
    fn issue_session(&self, account: &Account, two_factor_verified: bool) -> AppResult<String> {
        let iat = unix_time()?;
        let claims = SessionClaims {
            sub: account.id,
            name: &account.name,
            role: &account.role,
            two_factor_verified,
            exp: iat + SESSION_TTL_SECONDS,
            iat,
            auth_version: account.auth_version,
            jti: uuid::Uuid::new_v4().to_string(),
        };

        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding_key)
            .map_err(|error| AppError::Internal(format!("failed to encode session token: {error}")))
    }

    fn issue_api_token(
        &self,
        account: &Account,
        permissions: Option<&[String]>,
    ) -> AppResult<String> {
        let iat = unix_time()?;
        let claims = ApiTokenClaims {
            sub: account.id.to_string(),
            name: &account.name,
            role: &account.role,
            exp: iat + API_TOKEN_TTL_SECONDS,
            iat,
            auth_version: account.auth_version,
            jti: uuid::Uuid::new_v4().to_string(),
            permissions,
        };

        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding_key)
            .map_err(|error| AppError::Internal(format!("failed to encode API token: {error}")))
    }

    fn verify(&self, token: &str) -> AppResult<VerifiedToken> {
        let validation = Validation::new(Algorithm::HS256);
        let decoded = decode::<AnyClaims>(token, &self.decoding_key, &validation)
            .map_err(|_| AppError::Unauthorized("invalid or expired token".to_owned()))?;

        Ok(VerifiedToken {
            account_id: decoded.claims.sub.account_id()?,
            auth_version: decoded.claims.auth_version,
            name: decoded.claims.name,
            role: decoded.claims.role,
            permissions: decoded.claims.permissions,
            two_factor_verified: decoded.claims.two_factor_verified,
        })
    }
}

pub async fn load_or_create_jwt_secret(pool: &PgPool) -> AppResult<String> {
    if let Ok(secret) = env::var("JWT_SECRET")
        && !secret.is_empty()
        && secret != DEFAULT_NEXTAUTH_SECRET
    {
        return Ok(secret);
    }

    let mut transaction = pool
        .begin()
        .await
        .map_err(|error| AppError::unavailable("postgres auth config", error.to_string()))?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(JWT_SECRET_LOCK)
        .execute(&mut *transaction)
        .await
        .map_err(|error| AppError::unavailable("postgres auth config", error.to_string()))?;

    if let Some(row) = sqlx::query(
        r#"
        SELECT "config"
        FROM "config"
        WHERE "key" = $1
        ORDER BY "id"
        LIMIT 1
        "#,
    )
    .bind(JWT_CONFIG_KEY)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| AppError::unavailable("postgres auth config", error.to_string()))?
    {
        let value: Option<Value> = row
            .try_get("config")
            .map_err(|error| AppError::unavailable("postgres auth config", error.to_string()))?;
        if let Some(secret) = value
            .as_ref()
            .and_then(|config| config.get("value"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            transaction.commit().await.map_err(|error| {
                AppError::unavailable("postgres auth config", error.to_string())
            })?;
            return Ok(secret.to_owned());
        }
    }

    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let secret = STANDARD.encode(bytes);

    sqlx::query(
        r#"
        INSERT INTO "config" ("key", "config")
        VALUES ($1, $2)
        "#,
    )
    .bind(JWT_CONFIG_KEY)
    .bind(json!({ "value": secret }))
    .execute(&mut *transaction)
    .await
    .map_err(|error| AppError::unavailable("postgres auth config", error.to_string()))?;

    transaction
        .commit()
        .await
        .map_err(|error| AppError::unavailable("postgres auth config", error.to_string()))?;

    Ok(secret)
}

fn unix_time() -> AppResult<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|error| AppError::Internal(format!("system clock is before UNIX epoch: {error}")))
}

#[cfg(test)]
mod beta_tests {
    use super::*;
    #[test]
    fn malformed_or_missing_expiry_is_rejected_with_valid_signature() {
        let service = LegacyJwtTokenService::new("synthetic-beta-signing-key");
        for expiry in [
            Value::Null,
            json!("9999999999"),
            json!(-1),
            json!({"value":9999999999_u64}),
        ] {
            let claims = json!({"sub":1,"name":"fixture","role":"user","exp":expiry});
            let token = encode(
                &Header::new(Algorithm::HS256),
                &claims,
                &service.encoding_key,
            )
            .unwrap();
            assert!(service.verify(&token).is_err());
        }
        let missing = encode(
            &Header::new(Algorithm::HS256),
            &json!({"sub":1,"name":"fixture","role":"user"}),
            &service.encoding_key,
        )
        .unwrap();
        assert!(service.verify(&missing).is_err());
        let valid = encode(
            &Header::new(Algorithm::HS256),
            &json!({"sub":"1","name":"fixture","role":"user","exp":unix_time().unwrap()+3600}),
            &service.encoding_key,
        )
        .unwrap();
        assert_eq!(service.verify(&valid).unwrap().account_id, 1);
    }
}
