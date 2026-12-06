//! Two-factor authentication (TOTP) enrollment and atomic one-time login challenges
//! across both PostgreSQL and SQLite backends (aligned with Blinko 1.8.9 semantics:
//! 5-minute TTL, max 5 attempts, atomic single-use consumption, authVersion binding).

use std::time::{SystemTime, UNIX_EPOCH};

use blinko_core::{
    AppError, AppResult,
    domain::{
        account::Account,
        totp::{build_otpauth_url, encode_base32, normalize_base32_secret, verify_totp_step},
    },
};
use rand::{RngCore, rngs::OsRng};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, SqlitePool};

pub const CHALLENGE_TTL_MS: i64 = 5 * 60 * 1000;
pub const CHALLENGE_MAX_ATTEMPTS: i32 = 5;
const ISSUER: &str = "Blinko";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TwoFactorStatus {
    pub enabled: bool,
    pub has_secret: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TwoFactorSetup {
    pub secret: String,
    pub otpauth_url: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreatedChallenge {
    pub challenge: String,
    pub expires_at_millis: i64,
    pub max_attempts: i32,
}

/// Generates a fresh 160-bit Base32 TOTP secret and `otpauth://` URL without persisting it.
#[must_use]
pub fn begin_setup(account_name: &str) -> TwoFactorSetup {
    let mut raw = [0u8; 20];
    OsRng.fill_bytes(&mut raw);
    let secret = encode_base32(&raw);
    let otpauth_url = build_otpauth_url(ISSUER, account_name, &secret);
    TwoFactorSetup {
        secret,
        otpauth_url,
    }
}

fn generate_challenge_token() -> (String, String) {
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    let token = hex::encode(raw);
    let hash = hash_challenge(&token);
    (token, hash)
}

fn hash_challenge(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn now_millis() -> AppResult<i64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AppError::Internal("system clock before UNIX epoch".into()))?
        .as_millis();
    i64::try_from(millis).map_err(|_| AppError::Internal("timestamp overflow".into()))
}

fn now_seconds() -> AppResult<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AppError::Internal("system clock before UNIX epoch".into()))?
        .as_secs())
}

fn extract_secret(rows: &[Value]) -> Option<String> {
    rows.iter().rev().find_map(|v| {
        v.get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

fn extract_last_step(rows: &[Value]) -> Option<u64> {
    rows.iter()
        .filter_map(|v| v.get("value").and_then(Value::as_u64))
        .max()
}

fn is_enabled_from_values(rows: &[Option<Value>]) -> bool {
    rows.iter().any(|row| {
        row.as_ref()
            .and_then(|v| v.get("value"))
            .and_then(Value::as_bool)
            != Some(false)
    })
}

fn is_enabled_from_sqlite_rows(rows: &[String]) -> bool {
    for row in rows {
        match serde_json::from_str::<Value>(row)
            .ok()
            .and_then(|v| v.get("value").and_then(Value::as_bool))
        {
            Some(false) => {}
            _ => return true,
        }
    }
    false
}

pub mod postgres {
    use super::*;

    #[derive(FromRow)]
    struct PgAccountRow {
        id: i32,
        auth_version: i64,
        name: String,
        nickname: String,
        password_hash: String,
        image: String,
        api_token: String,
        role: String,
        login_type: String,
    }

    impl From<PgAccountRow> for Account {
        fn from(row: PgAccountRow) -> Self {
            Self {
                id: i64::from(row.id),
                auth_version: row.auth_version,
                name: row.name,
                nickname: row.nickname,
                password_hash: row.password_hash,
                image: row.image,
                api_token: row.api_token,
                role: row.role,
                login_type: row.login_type,
            }
        }
    }

    #[derive(FromRow)]
    struct PgChallengeRow {
        account_id: i32,
        auth_version: i64,
        attempts: i32,
        max_attempts: i32,
        consumed: bool,
        expired: bool,
    }

    fn db(e: sqlx::Error) -> AppError {
        AppError::unavailable("postgres two-factor", e.to_string())
    }

    fn pg_id(id: i64) -> AppResult<i32> {
        i32::try_from(id).map_err(|_| AppError::Internal("account id out of PG range".into()))
    }

    pub async fn status(pool: &PgPool, account_id: i64) -> AppResult<TwoFactorStatus> {
        let enabled_rows: Vec<Option<Value>> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorEnabled' AND "userId"::bigint = $1"#,
        )
        .bind(account_id)
        .fetch_all(pool)
        .await
        .map_err(db)?;
        let secret_rows: Vec<Value> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorSecret' AND "userId"::bigint = $1 AND "config" IS NOT NULL"#,
        )
        .bind(account_id)
        .fetch_all(pool)
        .await
        .map_err(db)?;
        Ok(TwoFactorStatus {
            enabled: is_enabled_from_values(&enabled_rows),
            has_secret: extract_secret(&secret_rows).is_some(),
        })
    }

    pub async fn enable(
        pool: &PgPool,
        account_id: i64,
        expected_auth_version: i64,
        secret_input: &str,
        code: &str,
    ) -> AppResult<Account> {
        enable_at(
            pool,
            account_id,
            expected_auth_version,
            secret_input,
            code,
            now_seconds()?,
        )
        .await
    }

    pub async fn enable_at(
        pool: &PgPool,
        account_id: i64,
        expected_auth_version: i64,
        secret_input: &str,
        code: &str,
        unix_seconds: u64,
    ) -> AppResult<Account> {
        let secret = normalize_base32_secret(secret_input)?;
        let id = pg_id(account_id)?;
        let mut tx = pool.begin().await.map_err(db)?;

        let current_auth_version: Option<i64> = sqlx::query_scalar(
            r#"SELECT "authVersion" FROM "accounts" WHERE "id" = $1 FOR UPDATE"#,
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some(current_auth_version) = current_auth_version else {
            return Err(AppError::NotFound("account not found".into()));
        };
        if current_auth_version != expected_auth_version {
            return Err(AppError::Unauthorized(
                "credentials changed; restart sign-in".into(),
            ));
        }

        let enabled_rows: Vec<Option<Value>> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorEnabled' AND "userId" = $1"#,
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        if is_enabled_from_values(&enabled_rows) {
            return Err(AppError::Conflict(
                "two-factor authentication is already enabled".into(),
            ));
        }

        let Some(matched_step) = verify_totp_step(&secret, code, unix_seconds)? else {
            return Err(AppError::Unauthorized(
                "invalid two-factor verification code".into(),
            ));
        };

        sqlx::query(
            r#"DELETE FROM "config" WHERE "userId" = $1 AND "key" IN ('twoFactorEnabled', 'twoFactorSecret', 'twoFactorLastStep')"#,
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(
            r#"INSERT INTO "config" ("key", "config", "userId") VALUES ('twoFactorSecret', $1, $2), ('twoFactorEnabled', $3, $2), ('twoFactorLastStep', $4, $2)"#,
        )
        .bind(json!({ "value": secret }))
        .bind(id)
        .bind(json!({ "value": true }))
        .bind(json!({ "value": matched_step }))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("DELETE FROM auth_two_factor_challenges WHERE account_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let account: PgAccountRow = sqlx::query_as(
            r#"
            UPDATE "accounts"
            SET "authVersion" = "authVersion" + 1, "apiToken" = '', "updatedAt" = now()
            WHERE "id" = $1
            RETURNING
                "id",
                "authVersion" AS auth_version,
                "name",
                "nickname",
                "password" AS password_hash,
                "image",
                "apiToken" AS api_token,
                "role",
                "loginType" AS login_type
            "#,
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::NotFound("account not found".into()))?;
        tx.commit().await.map_err(db)?;
        Ok(account.into())
    }

    pub async fn disable(
        pool: &PgPool,
        account_id: i64,
        expected_auth_version: i64,
        code: &str,
    ) -> AppResult<Account> {
        disable_at(
            pool,
            account_id,
            expected_auth_version,
            code,
            now_seconds()?,
        )
        .await
    }

    pub async fn disable_at(
        pool: &PgPool,
        account_id: i64,
        expected_auth_version: i64,
        code: &str,
        unix_seconds: u64,
    ) -> AppResult<Account> {
        let id = pg_id(account_id)?;
        let mut tx = pool.begin().await.map_err(db)?;
        let current_auth_version: Option<i64> = sqlx::query_scalar(
            r#"SELECT "authVersion" FROM "accounts" WHERE "id" = $1 FOR UPDATE"#,
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some(current_auth_version) = current_auth_version else {
            return Err(AppError::NotFound("account not found".into()));
        };
        if current_auth_version != expected_auth_version {
            return Err(AppError::Unauthorized(
                "credentials changed; restart sign-in".into(),
            ));
        }

        let secret_rows: Vec<Value> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorSecret' AND "userId" = $1 AND "config" IS NOT NULL"#,
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let secret = extract_secret(&secret_rows).ok_or_else(|| {
            AppError::Forbidden("two-factor authentication is not configured".into())
        })?;
        let last_step_rows: Vec<Value> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorLastStep' AND "userId" = $1 AND "config" IS NOT NULL"#,
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let last_step = extract_last_step(&last_step_rows);
        let Some(matched_step) = verify_totp_step(&secret, code, unix_seconds)? else {
            return Err(AppError::Unauthorized(
                "invalid two-factor verification code".into(),
            ));
        };
        if last_step.is_some_and(|prev| matched_step <= prev) {
            return Err(AppError::Unauthorized(
                "two-factor verification code has already been used; wait for the next code".into(),
            ));
        }
        sqlx::query(
            r#"DELETE FROM "config" WHERE "userId" = $1 AND "key" IN ('twoFactorEnabled', 'twoFactorSecret', 'twoFactorLastStep')"#,
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("DELETE FROM auth_two_factor_challenges WHERE account_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let account: PgAccountRow = sqlx::query_as(
            r#"
            UPDATE "accounts"
            SET "authVersion" = "authVersion" + 1, "apiToken" = '', "updatedAt" = now()
            WHERE "id" = $1
            RETURNING
                "id",
                "authVersion" AS auth_version,
                "name",
                "nickname",
                "password" AS password_hash,
                "image",
                "apiToken" AS api_token,
                "role",
                "loginType" AS login_type
            "#,
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::NotFound("account not found".into()))?;
        tx.commit().await.map_err(db)?;
        Ok(account.into())
    }

    pub async fn create_challenge(
        pool: &PgPool,
        account_id: i64,
        auth_version: i64,
    ) -> AppResult<CreatedChallenge> {
        let id = pg_id(account_id)?;
        let secret_rows: Vec<Value> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorSecret' AND "userId" = $1 AND "config" IS NOT NULL"#,
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(db)?;
        let secret = extract_secret(&secret_rows).ok_or_else(|| {
            AppError::Forbidden(
                "two-factor authentication is enabled but no valid secret is configured".into(),
            )
        })?;
        normalize_base32_secret(&secret).map_err(|_| {
            AppError::Forbidden(
                "two-factor authentication is enabled but the configured secret is invalid".into(),
            )
        })?;

        let (token, challenge_hash) = generate_challenge_token();
        let expires_at_millis = now_millis()? + CHALLENGE_TTL_MS;

        // Clean up expired/consumed challenges in a separate auto-committed statement
        // before inserting so cleanup row locks on `auth_two_factor_challenges` are never
        // held while INSERT acquires a FK `FOR KEY SHARE` lock on `accounts` (which would
        // invert the `accounts` -> `auth_two_factor_challenges` lock order used by
        // enable/disable/verify).
        sqlx::query("DELETE FROM auth_two_factor_challenges WHERE expires_at <= now() OR consumed")
            .execute(pool)
            .await
            .map_err(db)?;
        sqlx::query(
            r#"
            INSERT INTO auth_two_factor_challenges (
                challenge_hash, account_id, auth_version, attempts, max_attempts, consumed, expires_at
            )
            VALUES ($1, $2, $3, 0, $4, FALSE, now() + ($5 * interval '1 millisecond'))
            "#,
        )
        .bind(&challenge_hash)
        .bind(id)
        .bind(auth_version)
        .bind(CHALLENGE_MAX_ATTEMPTS)
        .bind(CHALLENGE_TTL_MS)
        .execute(pool)
        .await
        .map_err(db)?;

        Ok(CreatedChallenge {
            challenge: token,
            expires_at_millis,
            max_attempts: CHALLENGE_MAX_ATTEMPTS,
        })
    }

    pub async fn verify_challenge(
        pool: &PgPool,
        raw_challenge: &str,
        code: &str,
    ) -> AppResult<Account> {
        verify_challenge_at(pool, raw_challenge, code, now_seconds()?).await
    }

    pub async fn verify_challenge_at(
        pool: &PgPool,
        raw_challenge: &str,
        code: &str,
        unix_seconds: u64,
    ) -> AppResult<Account> {
        let raw_challenge = raw_challenge.trim();
        if raw_challenge.is_empty() {
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        }
        let challenge_hash = hash_challenge(raw_challenge);
        let mut tx = pool.begin().await.map_err(db)?;

        // Lock `accounts` before `auth_two_factor_challenges` to keep lock ordering
        // consistent with `enable_at`/`disable` and serialize concurrent challenges
        // for the same account against `twoFactorLastStep`.
        let challenge_account_id: Option<i32> = sqlx::query_scalar(
            "SELECT account_id FROM auth_two_factor_challenges WHERE challenge_hash = $1",
        )
        .bind(&challenge_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some(challenge_account_id) = challenge_account_id else {
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        };

        let account: Option<PgAccountRow> = sqlx::query_as(
            r#"
            SELECT
                "id",
                "authVersion" AS auth_version,
                "name",
                "nickname",
                "password" AS password_hash,
                "image",
                "apiToken" AS api_token,
                "role",
                "loginType" AS login_type
            FROM "accounts"
            WHERE "id" = $1
            FOR UPDATE
            "#,
        )
        .bind(challenge_account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;

        let row: Option<PgChallengeRow> = sqlx::query_as(
            r#"
            SELECT
                account_id,
                auth_version,
                attempts,
                max_attempts,
                consumed,
                (expires_at <= now()) AS expired
            FROM auth_two_factor_challenges
            WHERE challenge_hash = $1
            FOR UPDATE
            "#,
        )
        .bind(&challenge_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;

        let Some(row) = row else {
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        };
        if row.consumed || row.expired || row.attempts >= row.max_attempts {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = TRUE WHERE challenge_hash = $1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        }

        let Some(account) = account.filter(|acc| acc.id == row.account_id) else {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = TRUE WHERE challenge_hash = $1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        };

        if account.auth_version != row.auth_version {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = TRUE WHERE challenge_hash = $1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "credentials changed; restart sign-in".into(),
            ));
        }

        let enabled_rows: Vec<Option<Value>> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorEnabled' AND "userId" = $1"#,
        )
        .bind(row.account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let secret_rows: Vec<Value> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorSecret' AND "userId" = $1 AND "config" IS NOT NULL"#,
        )
        .bind(row.account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let last_step_rows: Vec<Value> = sqlx::query_scalar(
            r#"SELECT "config" FROM "config" WHERE "key" = 'twoFactorLastStep' AND "userId" = $1 AND "config" IS NOT NULL"#,
        )
        .bind(row.account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;

        let Some(secret) =
            extract_secret(&secret_rows).filter(|_| is_enabled_from_values(&enabled_rows))
        else {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = TRUE WHERE challenge_hash = $1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "two-factor authentication is not properly configured".into(),
            ));
        };

        let next_attempts = row.attempts + 1;
        let last_step = extract_last_step(&last_step_rows);
        let matched_step = verify_totp_step(&secret, code, unix_seconds).ok().flatten();
        let replayed = matched_step.is_some_and(|step| last_step.is_some_and(|prev| step <= prev));

        if let Some(step) = matched_step.filter(|_| !replayed) {
            sqlx::query(
                r#"DELETE FROM "config" WHERE "userId" = $1 AND "key" = 'twoFactorLastStep'"#,
            )
            .bind(row.account_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            sqlx::query(
                r#"INSERT INTO "config" ("key", "config", "userId") VALUES ('twoFactorLastStep', $1, $2)"#,
            )
            .bind(json!({ "value": step }))
            .bind(row.account_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET attempts = $2, consumed = TRUE WHERE challenge_hash = $1",
            )
            .bind(&challenge_hash)
            .bind(next_attempts)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            Ok(account.into())
        } else {
            let exhausted = next_attempts >= row.max_attempts;
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET attempts = $2, consumed = $3 WHERE challenge_hash = $1",
            )
            .bind(&challenge_hash)
            .bind(next_attempts)
            .bind(exhausted)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            Err(AppError::Unauthorized(
                if exhausted {
                    "two-factor challenge exhausted; restart sign-in"
                } else if replayed {
                    "two-factor verification code has already been used; wait for the next code"
                } else {
                    "invalid two-factor verification code"
                }
                .into(),
            ))
        }
    }
}

pub mod sqlite {
    use super::*;

    #[derive(FromRow)]
    struct SqliteAccountRow {
        id: i64,
        auth_version: i64,
        name: String,
        nickname: String,
        password_hash: String,
        image: String,
        api_token: String,
        role: String,
        login_type: String,
    }

    impl From<SqliteAccountRow> for Account {
        fn from(row: SqliteAccountRow) -> Self {
            Self {
                id: row.id,
                auth_version: row.auth_version,
                name: row.name,
                nickname: row.nickname,
                password_hash: row.password_hash,
                image: row.image,
                api_token: row.api_token,
                role: row.role,
                login_type: row.login_type,
            }
        }
    }

    #[derive(FromRow)]
    struct SqliteChallengeRow {
        account_id: i64,
        auth_version: i64,
        attempts: i32,
        max_attempts: i32,
        consumed: i32,
        expires_at: i64,
    }

    fn db(e: sqlx::Error) -> AppError {
        AppError::unavailable("sqlite two-factor", e.to_string())
    }

    fn parse_values(rows: &[String]) -> Vec<Value> {
        rows.iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .collect()
    }

    pub async fn status(pool: &SqlitePool, account_id: i64) -> AppResult<TwoFactorStatus> {
        let enabled_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorEnabled' AND "userId"=?"#,
        )
        .bind(account_id)
        .fetch_all(pool)
        .await
        .map_err(db)?;
        let secret_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorSecret' AND "userId"=?"#,
        )
        .bind(account_id)
        .fetch_all(pool)
        .await
        .map_err(db)?;
        Ok(TwoFactorStatus {
            enabled: is_enabled_from_sqlite_rows(&enabled_rows),
            has_secret: extract_secret(&parse_values(&secret_rows)).is_some(),
        })
    }

    pub async fn enable(
        pool: &SqlitePool,
        account_id: i64,
        expected_auth_version: i64,
        secret_input: &str,
        code: &str,
    ) -> AppResult<Account> {
        enable_at(
            pool,
            account_id,
            expected_auth_version,
            secret_input,
            code,
            now_seconds()?,
        )
        .await
    }

    pub async fn enable_at(
        pool: &SqlitePool,
        account_id: i64,
        expected_auth_version: i64,
        secret_input: &str,
        code: &str,
        unix_seconds: u64,
    ) -> AppResult<Account> {
        let secret = normalize_base32_secret(secret_input)?;
        let now = now_millis()?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;

        let current_auth_version: Option<i64> =
            sqlx::query_scalar(r#"SELECT "authVersion" FROM accounts WHERE id = ?1"#)
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        let Some(current_auth_version) = current_auth_version else {
            return Err(AppError::NotFound("account not found".into()));
        };
        if current_auth_version != expected_auth_version {
            return Err(AppError::Unauthorized(
                "credentials changed; restart sign-in".into(),
            ));
        }

        let enabled_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorEnabled' AND "userId"=?"#,
        )
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        if is_enabled_from_sqlite_rows(&enabled_rows) {
            return Err(AppError::Conflict(
                "two-factor authentication is already enabled".into(),
            ));
        }

        let Some(matched_step) = verify_totp_step(&secret, code, unix_seconds)? else {
            return Err(AppError::Unauthorized(
                "invalid two-factor verification code".into(),
            ));
        };

        sqlx::query(
            r#"DELETE FROM config WHERE "userId"=? AND key IN ('twoFactorEnabled', 'twoFactorSecret', 'twoFactorLastStep')"#,
        )
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(r#"INSERT INTO config(key, config, "userId") VALUES('twoFactorSecret', ?, ?)"#)
            .bind(json!({ "value": secret }).to_string())
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query(
            r#"INSERT INTO config(key, config, "userId") VALUES('twoFactorEnabled', ?, ?)"#,
        )
        .bind(json!({ "value": true }).to_string())
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(
            r#"INSERT INTO config(key, config, "userId") VALUES('twoFactorLastStep', ?, ?)"#,
        )
        .bind(json!({ "value": matched_step }).to_string())
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("DELETE FROM auth_two_factor_challenges WHERE account_id=?")
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let account: SqliteAccountRow = sqlx::query_as(
            r#"
            UPDATE accounts
            SET "authVersion" = "authVersion" + 1, "apiToken" = '', "updatedAt" = ?2
            WHERE id = ?1
            RETURNING
                id,
                "authVersion" AS auth_version,
                name,
                nickname,
                password AS password_hash,
                image,
                "apiToken" AS api_token,
                role,
                "loginType" AS login_type
            "#,
        )
        .bind(account_id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::NotFound("account not found".into()))?;
        tx.commit().await.map_err(db)?;
        Ok(account.into())
    }

    pub async fn disable(
        pool: &SqlitePool,
        account_id: i64,
        expected_auth_version: i64,
        code: &str,
    ) -> AppResult<Account> {
        disable_at(
            pool,
            account_id,
            expected_auth_version,
            code,
            now_seconds()?,
        )
        .await
    }

    pub async fn disable_at(
        pool: &SqlitePool,
        account_id: i64,
        expected_auth_version: i64,
        code: &str,
        unix_seconds: u64,
    ) -> AppResult<Account> {
        let now = now_millis()?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let current_auth_version: Option<i64> =
            sqlx::query_scalar(r#"SELECT "authVersion" FROM accounts WHERE id = ?1"#)
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        let Some(current_auth_version) = current_auth_version else {
            return Err(AppError::NotFound("account not found".into()));
        };
        if current_auth_version != expected_auth_version {
            return Err(AppError::Unauthorized(
                "credentials changed; restart sign-in".into(),
            ));
        }

        let secret_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorSecret' AND "userId"=?"#,
        )
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let secret = extract_secret(&parse_values(&secret_rows)).ok_or_else(|| {
            AppError::Forbidden("two-factor authentication is not configured".into())
        })?;
        let last_step_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorLastStep' AND "userId"=?"#,
        )
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let last_step = extract_last_step(&parse_values(&last_step_rows));
        let Some(matched_step) = verify_totp_step(&secret, code, unix_seconds)? else {
            return Err(AppError::Unauthorized(
                "invalid two-factor verification code".into(),
            ));
        };
        if last_step.is_some_and(|prev| matched_step <= prev) {
            return Err(AppError::Unauthorized(
                "two-factor verification code has already been used; wait for the next code".into(),
            ));
        }
        sqlx::query(
            r#"DELETE FROM config WHERE "userId"=? AND key IN ('twoFactorEnabled', 'twoFactorSecret', 'twoFactorLastStep')"#,
        )
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("DELETE FROM auth_two_factor_challenges WHERE account_id=?")
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let account: SqliteAccountRow = sqlx::query_as(
            r#"
            UPDATE accounts
            SET "authVersion" = "authVersion" + 1, "apiToken" = '', "updatedAt" = ?2
            WHERE id = ?1
            RETURNING
                id,
                "authVersion" AS auth_version,
                name,
                nickname,
                password AS password_hash,
                image,
                "apiToken" AS api_token,
                role,
                "loginType" AS login_type
            "#,
        )
        .bind(account_id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::NotFound("account not found".into()))?;
        tx.commit().await.map_err(db)?;
        Ok(account.into())
    }

    pub async fn create_challenge(
        pool: &SqlitePool,
        account_id: i64,
        auth_version: i64,
    ) -> AppResult<CreatedChallenge> {
        let secret_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorSecret' AND "userId"=?"#,
        )
        .bind(account_id)
        .fetch_all(pool)
        .await
        .map_err(db)?;
        let secret = extract_secret(&parse_values(&secret_rows)).ok_or_else(|| {
            AppError::Forbidden(
                "two-factor authentication is enabled but no valid secret is configured".into(),
            )
        })?;
        normalize_base32_secret(&secret).map_err(|_| {
            AppError::Forbidden(
                "two-factor authentication is enabled but the configured secret is invalid".into(),
            )
        })?;

        let (token, challenge_hash) = generate_challenge_token();
        let now = now_millis()?;
        let expires_at_millis = now + CHALLENGE_TTL_MS;

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        sqlx::query(
            "DELETE FROM auth_two_factor_challenges WHERE expires_at <= ? OR consumed != 0",
        )
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(
            r#"
            INSERT INTO auth_two_factor_challenges (
                challenge_hash, account_id, auth_version, attempts, max_attempts, consumed, expires_at, created_at
            )
            VALUES (?1, ?2, ?3, 0, ?4, 0, ?5, ?6)
            "#,
        )
        .bind(&challenge_hash)
        .bind(account_id)
        .bind(auth_version)
        .bind(CHALLENGE_MAX_ATTEMPTS)
        .bind(expires_at_millis)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;

        Ok(CreatedChallenge {
            challenge: token,
            expires_at_millis,
            max_attempts: CHALLENGE_MAX_ATTEMPTS,
        })
    }

    pub async fn verify_challenge(
        pool: &SqlitePool,
        raw_challenge: &str,
        code: &str,
    ) -> AppResult<Account> {
        verify_challenge_at(pool, raw_challenge, code, now_seconds()?).await
    }

    pub async fn verify_challenge_at(
        pool: &SqlitePool,
        raw_challenge: &str,
        code: &str,
        unix_seconds: u64,
    ) -> AppResult<Account> {
        let raw_challenge = raw_challenge.trim();
        if raw_challenge.is_empty() {
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        }
        let challenge_hash = hash_challenge(raw_challenge);
        let now = now_millis()?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;

        let row: Option<SqliteChallengeRow> = sqlx::query_as(
            r#"
            SELECT account_id, auth_version, attempts, max_attempts, consumed, expires_at
            FROM auth_two_factor_challenges
            WHERE challenge_hash = ?1
            "#,
        )
        .bind(&challenge_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;

        let Some(row) = row else {
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        };
        if row.consumed != 0 || row.expires_at <= now || row.attempts >= row.max_attempts {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = 1 WHERE challenge_hash = ?1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        }

        let account: Option<SqliteAccountRow> = sqlx::query_as(
            r#"
            SELECT
                id,
                "authVersion" AS auth_version,
                name,
                nickname,
                password AS password_hash,
                image,
                "apiToken" AS api_token,
                role,
                "loginType" AS login_type
            FROM accounts
            WHERE id = ?1
            LIMIT 1
            "#,
        )
        .bind(row.account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;

        let Some(account) = account else {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = 1 WHERE challenge_hash = ?1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "invalid or expired two-factor challenge".into(),
            ));
        };

        if account.auth_version != row.auth_version {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = 1 WHERE challenge_hash = ?1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "credentials changed; restart sign-in".into(),
            ));
        }

        let enabled_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorEnabled' AND "userId"=?"#,
        )
        .bind(row.account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let secret_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorSecret' AND "userId"=?"#,
        )
        .bind(row.account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let last_step_rows: Vec<String> = sqlx::query_scalar(
            r#"SELECT config FROM config WHERE key='twoFactorLastStep' AND "userId"=?"#,
        )
        .bind(row.account_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;

        let Some(secret) = extract_secret(&parse_values(&secret_rows))
            .filter(|_| is_enabled_from_sqlite_rows(&enabled_rows))
        else {
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET consumed = 1 WHERE challenge_hash = ?1",
            )
            .bind(&challenge_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Err(AppError::Unauthorized(
                "two-factor authentication is not properly configured".into(),
            ));
        };

        let next_attempts = row.attempts + 1;
        let last_step = extract_last_step(&parse_values(&last_step_rows));
        let matched_step = verify_totp_step(&secret, code, unix_seconds).ok().flatten();
        let replayed = matched_step.is_some_and(|step| last_step.is_some_and(|prev| step <= prev));

        if let Some(step) = matched_step.filter(|_| !replayed) {
            sqlx::query(r#"DELETE FROM config WHERE "userId"=? AND key='twoFactorLastStep'"#)
                .bind(row.account_id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            sqlx::query(
                r#"INSERT INTO config(key, config, "userId") VALUES('twoFactorLastStep', ?, ?)"#,
            )
            .bind(json!({ "value": step }).to_string())
            .bind(row.account_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET attempts = ?2, consumed = 1 WHERE challenge_hash = ?1",
            )
            .bind(&challenge_hash)
            .bind(next_attempts)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            Ok(account.into())
        } else {
            let exhausted = i32::from(next_attempts >= row.max_attempts);
            sqlx::query(
                "UPDATE auth_two_factor_challenges SET attempts = ?2, consumed = ?3 WHERE challenge_hash = ?1",
            )
            .bind(&challenge_hash)
            .bind(next_attempts)
            .bind(exhausted)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            tx.commit().await.map_err(db)?;
            Err(AppError::Unauthorized(
                if exhausted != 0 {
                    "two-factor challenge exhausted; restart sign-in"
                } else if replayed {
                    "two-factor verification code has already been used; wait for the next code"
                } else {
                    "invalid two-factor verification code"
                }
                .into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::database::SqliteDatabase;
    use blinko_core::domain::totp::{decode_base32_secret, totp_at};

    #[tokio::test]
    async fn sqlite_two_factor_lifecycle_attempt_limit_and_anti_replay() {
        let db = SqliteDatabase::open("sqlite::memory:").await.unwrap();
        let pool = db.pool();
        let account_id: i64 = sqlx::query_scalar(
            r#"INSERT INTO accounts(name, nickname, password, role) VALUES('alice', 'Alice', 'pbkdf2:aa:bb', 'superadmin') RETURNING id"#,
        )
        .fetch_one(pool)
        .await
        .unwrap();

        let initial = sqlite::status(pool, account_id).await.unwrap();
        assert!(!initial.enabled);

        let setup = begin_setup("alice");
        assert!(setup.otpauth_url.contains("otpauth://totp/Blinko:alice"));
        let secret_bytes = decode_base32_secret(&setup.secret).unwrap();
        let t0 = now_seconds().unwrap();
        let code_t0 = totp_at(&secret_bytes, t0);
        let code_t1 = totp_at(&secret_bytes, t0 + 30);
        let code_t2 = totp_at(&secret_bytes, t0 + 60);
        let code_t3 = totp_at(&secret_bytes, t0 + 90);
        let wrong = ["000000", "123456", "654321", "999999", "888888"]
            .into_iter()
            .find(|c| *c != code_t0 && *c != code_t1 && *c != code_t2 && *c != code_t3)
            .unwrap();

        // Stale expected_auth_version must be rejected before enabling 2FA
        let stale_enable = sqlite::enable_at(pool, account_id, 99, &setup.secret, &code_t0, t0)
            .await
            .unwrap_err();
        assert!(matches!(stale_enable, AppError::Unauthorized(_)));
        assert!(!sqlite::status(pool, account_id).await.unwrap().enabled);

        // Wrong code must not enable 2FA
        assert!(
            sqlite::enable_at(pool, account_id, 0, &setup.secret, wrong, t0)
                .await
                .is_err()
        );
        assert!(!sqlite::status(pool, account_id).await.unwrap().enabled);

        // Valid code enables 2FA and bumps authVersion
        let enabled_account = sqlite::enable_at(pool, account_id, 0, &setup.secret, &code_t0, t0)
            .await
            .unwrap();
        assert_eq!(enabled_account.auth_version, 1);
        let st = sqlite::status(pool, account_id).await.unwrap();
        assert!(st.enabled && st.has_secret);

        // Duplicate enable attempt with a different secret must fail with Conflict and keep original secret
        let stale_setup = begin_setup("alice");
        let stale_bytes = decode_base32_secret(&stale_setup.secret).unwrap();
        let stale_code = totp_at(&stale_bytes, t0);
        let dup_err = sqlite::enable_at(
            pool,
            account_id,
            enabled_account.auth_version,
            &stale_setup.secret,
            &stale_code,
            t0,
        )
        .await
        .unwrap_err();
        assert!(matches!(dup_err, AppError::Conflict(_)));

        // 5 failed attempts exhaust the challenge; even a valid 6th attempt fails
        let ch1 = sqlite::create_challenge(pool, account_id, enabled_account.auth_version)
            .await
            .unwrap();
        for _ in 0..CHALLENGE_MAX_ATTEMPTS {
            assert!(
                sqlite::verify_challenge_at(pool, &ch1.challenge, wrong, t0 + 30)
                    .await
                    .is_err()
            );
        }
        assert!(
            sqlite::verify_challenge_at(pool, &ch1.challenge, &code_t1, t0 + 30)
                .await
                .is_err()
        );

        // Replaying the enrollment TOTP step on a login challenge is rejected
        let ch2 = sqlite::create_challenge(pool, account_id, enabled_account.auth_version)
            .await
            .unwrap();
        assert!(
            sqlite::verify_challenge_at(pool, &ch2.challenge, &code_t0, t0)
                .await
                .is_err(),
            "enrollment TOTP step must not be replayable for login"
        );

        // Next TOTP step succeeds on ch2, then cannot be reused on ch2 or a separate ch3
        let verified = sqlite::verify_challenge_at(pool, &ch2.challenge, &code_t1, t0 + 30)
            .await
            .unwrap();
        assert_eq!(verified.id, account_id);
        assert!(
            sqlite::verify_challenge_at(pool, &ch2.challenge, &code_t1, t0 + 30)
                .await
                .is_err(),
            "consumed challenge cannot be replayed"
        );

        let ch3 = sqlite::create_challenge(pool, account_id, enabled_account.auth_version)
            .await
            .unwrap();
        assert!(
            sqlite::verify_challenge_at(pool, &ch3.challenge, &code_t1, t0 + 30)
                .await
                .is_err(),
            "same TOTP step cannot verify a second challenge"
        );
        // Advancing to t0 + 60 with the fresh step code succeeds on ch3
        let verified_next = sqlite::verify_challenge_at(pool, &ch3.challenge, &code_t2, t0 + 60)
            .await
            .unwrap();
        assert_eq!(verified_next.id, account_id);

        // Disable rejects stale expected_auth_version, wrong code, and replayed login TOTP step
        let stale_disable = sqlite::disable_at(pool, account_id, 0, &code_t3, t0 + 90)
            .await
            .unwrap_err();
        assert!(matches!(stale_disable, AppError::Unauthorized(_)));
        assert!(
            sqlite::disable_at(
                pool,
                account_id,
                enabled_account.auth_version,
                wrong,
                t0 + 90
            )
            .await
            .is_err()
        );
        assert!(
            sqlite::disable_at(
                pool,
                account_id,
                enabled_account.auth_version,
                &code_t2,
                t0 + 60
            )
            .await
            .is_err(),
            "TOTP step already used to log in must not disable 2FA"
        );
        assert!(sqlite::status(pool, account_id).await.unwrap().enabled);

        // Fresh TOTP step + matching auth_version disables 2FA, clears last step, and bumps authVersion
        let disabled = sqlite::disable_at(
            pool,
            account_id,
            enabled_account.auth_version,
            &code_t3,
            t0 + 90,
        )
        .await
        .unwrap();
        assert_eq!(disabled.auth_version, 2);
        let after = sqlite::status(pool, account_id).await.unwrap();
        assert!(!after.enabled && !after.has_secret);
        let remaining_step_rows: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM config WHERE key='twoFactorLastStep' AND "userId"=?"#,
        )
        .bind(account_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(remaining_step_rows, 0);
    }
}
