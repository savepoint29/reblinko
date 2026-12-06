//! Verified identity storage and short-lived authorization capabilities.
pub mod http;
use crate::auth::{LegacyPasswordHasher, LegacyPasswordVerifier};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use blinko_core::{
    AppError, AppResult,
    application::{
        auth::{AuthService, LoginResult},
        oauth::{require_registration, require_remaining_method, safe_return_path},
    },
    ports::{auth::PasswordVerifier, setup::PasswordHasher},
};
use http::{Endpoints, Policy};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::Arc;

fn invalid(message: &str) -> AppError {
    AppError::InvalidInput(message.into())
}
fn denied() -> AppError {
    AppError::Unauthorized(
        "OAuth authorization invalid, expired or already used; restart sign-in".into(),
    )
}
fn db(error: sqlx::Error) -> AppError {
    let code = error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|v| v.to_string())
        .unwrap_or_default();
    AppError::unavailable("OAuth storage", format!("operation failed ({code})"))
}
pub fn random_token() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}
fn digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}
fn valid_token(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    #[serde(default)]
    pub issuer: String,
    pub enabled: bool,
}
impl Provider {
    fn safe(&self) -> Value {
        json!({"id":self.id,"name":self.name,"kind":self.kind,"client_id":self.client_id,"issuer":self.issuer,"enabled":self.enabled,"has_secret":!self.client_secret.is_empty()})
    }
    fn validate(&mut self, policy: &Policy) -> AppResult<()> {
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || self.name.is_empty()
            || self.name.len() > 128
            || self.client_id.is_empty()
            || self.client_id.len() > 512
            || self.client_secret.len() > 4096
        {
            return Err(invalid("invalid provider fields"));
        }
        match self.kind.as_str() {
            "github" => self.issuer = "https://github.com".into(),
            "google" => self.issuer = "https://accounts.google.com".into(),
            "oidc" => {}
            _ => return Err(invalid("supported protocols: github, google, oidc")),
        }
        policy.validate_endpoint(&self.issuer, &self.issuer)?;
        policy.app_url()?;
        Ok(())
    }
}
#[derive(Clone)]
pub struct OAuthService {
    pool: PgPool,
    pub policy: Policy,
    auth: Arc<AuthService>,
}
#[derive(Serialize, Deserialize)]
struct Flow {
    provider: Provider,
    endpoints: Endpoints,
    verifier: String,
    nonce: String,
    mode: String,
    target: Option<i64>,
    version: Option<i64>,
    return_path: String,
}
pub use blinko_contract::oauth::OAuthStart as Start;
pub struct Exchange {
    pub login: LoginResult,
    pub proof: Option<String>,
    pub return_path: String,
}
impl OAuthService {
    pub fn new(pool: PgPool, auth: Arc<AuthService>, policy: Policy) -> Self {
        Self { pool, auth, policy }
    }
    async fn tx(&self) -> AppResult<Transaction<'_, Postgres>> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        if !crate::maintenance::shared_transaction(&mut tx).await? {
            return Err(crate::maintenance::paused());
        }
        sqlx::query("SELECT pg_advisory_xact_lock(72642626)")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("DELETE FROM oauth_tickets WHERE expires_at<now()")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        Ok(tx)
    }
    async fn provider(&self, id: &str) -> AppResult<Provider> {
        let value: Value = sqlx::query_scalar("SELECT config FROM oauth_providers WHERE id=$1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .ok_or_else(denied)?;
        serde_json::from_value(value).map_err(|_| denied())
    }
    pub async fn providers(&self, admin: bool) -> AppResult<Vec<Value>> {
        let values: Vec<Value> =
            sqlx::query_scalar("SELECT config FROM oauth_providers ORDER BY id")
                .fetch_all(&self.pool)
                .await
                .map_err(db)?;
        let mut out = vec![];
        for v in values {
            let p: Provider = serde_json::from_value(v).map_err(|_| denied())?;
            if admin {
                out.push(p.safe())
            } else if p.enabled {
                out.push(json!({"id":p.id,"name":p.name,"kind":p.kind}));
            }
        }
        Ok(out)
    }
    pub async fn save(&self, id: &str, mut p: Provider) -> AppResult<Value> {
        if p.id != id {
            return Err(invalid("provider ID mismatch"));
        }
        p.validate(&self.policy)?;
        let mut tx = self.tx().await?;
        let old: Option<Value> =
            sqlx::query_scalar("SELECT config FROM oauth_providers WHERE id=$1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        if let Some(old) = old {
            let old: Provider = serde_json::from_value(old).map_err(|_| denied())?;
            if old.kind != p.kind || old.issuer != p.issuer || old.client_id != p.client_id {
                return Err(invalid(
                    "provider identity domain is immutable; use a new provider ID",
                ));
            }
            if p.client_secret.is_empty() {
                p.client_secret = old.client_secret;
            }
        }
        if p.enabled && p.client_secret.is_empty() {
            return Err(invalid("enabled provider requires a client secret"));
        }
        sqlx::query("INSERT INTO oauth_providers(id,config) VALUES($1,$2) ON CONFLICT(id) DO UPDATE SET config=EXCLUDED.config,updated_at=now()") .bind(id).bind(serde_json::to_value(&p).map_err(|_|denied())?).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(p.safe())
    }
    pub async fn test(&self, id: &str) -> AppResult<Value> {
        let p = self.provider(id).await?;
        let e = http::discover(&self.policy, &p).await?;
        if let Some(j) = e.jwks {
            let v = self.policy.request(&j, &p.issuer, None, None).await?;
            if !v["keys"].is_array() {
                return Err(denied());
            }
        }
        Ok(json!({"ok":true,"callback_url":self.policy.callback(id)?}))
    }
    pub fn browser(&self, supplied: Option<&str>) -> String {
        supplied
            .filter(|v| valid_token(v))
            .map(str::to_owned)
            .unwrap_or_else(random_token)
    }
    pub async fn start(
        &self,
        id: &str,
        request: Start,
        actor: Option<i64>,
        browser: &str,
    ) -> AppResult<String> {
        if !valid_token(browser) {
            return Err(denied());
        }
        let path = safe_return_path(&request.return_path)?;
        let p = self.provider(id).await?;
        if !p.enabled {
            return Err(denied());
        }
        if !["login", "link", "confirm"].contains(&request.mode.as_str()) {
            return Err(invalid("unsupported authorization mode"));
        }
        if request.mode == "confirm" && p.kind == "github" {
            return Err(invalid(
                "GitHub cannot confirm recent authentication; use your local password or a linked OIDC provider, or ask an administrator for local-password recovery",
            ));
        }
        let target = if request.mode == "login" {
            None
        } else {
            Some(actor.ok_or_else(denied)?)
        };
        let version = if let Some(id) = target {
            Some(self.auth.profile(id).await?.auth_version)
        } else {
            None
        };
        let endpoints = http::discover(&self.policy, &p).await?;
        let verifier = random_token();
        let nonce = random_token();
        let state = random_token();
        let mut url = url::Url::parse(&endpoints.authorization).map_err(|_| denied())?;
        url.query_pairs_mut().extend_pairs(&[
            ("response_type", "code"),
            ("client_id", p.client_id.as_str()),
            ("redirect_uri", &self.policy.callback(id)?),
            (
                "scope",
                if p.kind == "github" {
                    "read:user"
                } else {
                    "openid profile"
                },
            ),
            ("state", &state),
            (
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            ),
            ("code_challenge_method", "S256"),
        ]);
        if p.kind != "github" {
            url.query_pairs_mut().append_pair("nonce", &nonce);
            if request.mode == "confirm" {
                url.query_pairs_mut()
                    .append_pair("prompt", "login")
                    .append_pair("max_age", "0");
            }
        }
        let flow = Flow {
            provider: p,
            endpoints,
            verifier,
            nonce,
            mode: request.mode,
            target,
            version,
            return_path: path,
        };
        let mut tx = self.tx().await?;
        if flow.mode == "link" {
            consume_proof(
                &mut tx,
                &request.proof,
                browser,
                target.ok_or_else(denied)?,
                version.ok_or_else(denied)?,
            )
            .await?;
        }
        insert_ticket(
            &mut tx,
            &state,
            "flow",
            browser,
            &serde_json::to_value(flow).map_err(|_| denied())?,
            300,
        )
        .await?;
        tx.commit().await.map_err(db)?;
        Ok(url.to_string())
    }
    pub async fn callback(
        &self,
        id: &str,
        state: &str,
        code: Option<&str>,
        browser: &str,
    ) -> AppResult<String> {
        // Consume before contacting the provider: retries/concurrent callbacks cannot repeat redemption.
        let mut tx = self.tx().await?;
        let value = consume_ticket(&mut tx, state, "flow", browser).await?;
        tx.commit().await.map_err(db)?;
        let f: Flow = serde_json::from_value(value).map_err(|_| denied())?;
        if f.provider.id != id {
            return Err(denied());
        }
        let current = self.provider(id).await?;
        if !current.enabled
            || current.issuer != f.provider.issuer
            || current.client_id != f.provider.client_id
        {
            return Err(denied());
        }
        let code = code
            .filter(|c| !c.is_empty() && c.len() <= 4096)
            .ok_or_else(denied)?;
        let subject = http::identity(
            &self.policy,
            &f.provider,
            &f.endpoints,
            code,
            &f.verifier,
            &f.nonce,
            f.mode == "confirm",
        )
        .await?;
        let mut tx = self.tx().await?;
        sqlx::query("LOCK TABLE accounts IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let active: bool = sqlx::query_scalar(
            "SELECT COALESCE((config->>'enabled')::boolean,false) FROM oauth_providers WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !active {
            return Err(denied());
        }
        let linked: Option<i32> = sqlx::query_scalar(
            "SELECT account_id FROM oauth_identities WHERE provider_id=$1 AND subject=$2",
        )
        .bind(id)
        .bind(&subject)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let account = if let Some(target) = f.target {
            let version: Option<i64> =
                sqlx::query_scalar("SELECT \"authVersion\" FROM accounts WHERE id::bigint=$1")
                    .bind(target)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db)?;
            if version != f.version {
                return Err(denied());
            }
            if f.mode == "confirm" {
                if linked.map(i64::from) != Some(target) {
                    return Err(denied());
                }
            } else if linked.is_some_and(|v| i64::from(v) != target) {
                return Err(AppError::Forbidden(
                    "identity belongs to another account".into(),
                ));
            } else if linked.is_none() {
                let already:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM oauth_identities WHERE account_id::bigint=$1 AND provider_id=$2)").bind(target).bind(id).fetch_one(&mut *tx).await.map_err(db)?;
                if already {
                    return Err(invalid("account already has an identity for this provider"));
                }
                sqlx::query("INSERT INTO oauth_identities(provider_id,subject,account_id) VALUES($1,$2,$3::bigint::integer)").bind(id).bind(&subject).bind(target).execute(&mut *tx).await.map_err(db)?;
            }
            target
        } else if let Some(account) = linked {
            i64::from(account)
        } else {
            let has_accounts: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts)")
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
            let policy:Option<Value>=sqlx::query_scalar("SELECT config FROM config WHERE key='isAllowRegister' AND (\"userId\" IS NULL OR \"userId\"=0) ORDER BY id DESC LIMIT 1").fetch_optional(&mut *tx).await.map_err(db)?.flatten();
            require_registration(has_accounts, policy.is_some_and(|v| v["value"] == true))?;
            let name = format!("oauth-{}", uuid::Uuid::new_v4().simple());
            let account:i32=sqlx::query_scalar("INSERT INTO accounts(name,nickname,password,role,\"loginType\") VALUES($1,$1,'!oauth-only','user','oauth') RETURNING id").bind(&name).fetch_one(&mut *tx).await.map_err(db)?;
            sqlx::query(
                "INSERT INTO oauth_identities(provider_id,subject,account_id) VALUES($1,$2,$3)",
            )
            .bind(id)
            .bind(&subject)
            .bind(account)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            i64::from(account)
        };
        let version: i64 =
            sqlx::query_scalar("SELECT \"authVersion\" FROM accounts WHERE id::bigint=$1")
                .bind(account)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        let two_factor:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM config WHERE key='twoFactorEnabled' AND \"userId\"::bigint=$1 AND config::jsonb->'value'='true'::jsonb)").bind(account).fetch_one(&mut *tx).await.map_err(db)?;
        if two_factor {
            return Err(AppError::Forbidden(
                "legacy two-factor account requires a supported challenge".into(),
            ));
        }
        let exchange = random_token();
        insert_ticket(
            &mut tx,
            &exchange,
            "exchange",
            browser,
            &json!({"account":account,"version":version,"provider":id,"return_path":f.return_path,
                "confirmation":if f.mode == "confirm" && f.provider.kind != "github" { Some("oidc_recent") } else { None }}),
            60,
        )
        .await?;
        tx.commit().await.map_err(db)?;
        Ok(exchange)
    }
    pub async fn exchange(&self, code: &str, browser: &str) -> AppResult<Exchange> {
        let mut tx = self.tx().await?;
        let v = consume_ticket(&mut tx, code, "exchange", browser).await?;
        let enabled: bool = sqlx::query_scalar(
            "SELECT COALESCE((config->>'enabled')::boolean,false) FROM oauth_providers WHERE id=$1",
        )
        .bind(v["provider"].as_str().ok_or_else(denied)?)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !enabled {
            return Err(denied());
        }
        tx.commit().await.map_err(db)?;
        let id = v["account"].as_i64().ok_or_else(denied)?;
        let version = v["version"].as_i64().ok_or_else(denied)?;
        let login = self.auth.external_session(id, version).await?;
        // Old tickets and ordinary login/link carry no verified step-up assurance.
        let proof = if v["confirmation"].as_str() == Some("oidc_recent") {
            let proof = random_token();
            let mut tx = self.tx().await?;
            insert_ticket(
                &mut tx,
                &proof,
                "proof",
                browser,
                &json!({"account":id,"version":version,"assurance":"oidc_recent"}),
                300,
            )
            .await?;
            tx.commit().await.map_err(db)?;
            Some(proof)
        } else {
            None
        };
        Ok(Exchange {
            login,
            proof,
            return_path: safe_return_path(v["return_path"].as_str().ok_or_else(denied)?)?,
        })
    }
    pub async fn confirm_password(
        &self,
        id: i64,
        password: &str,
        browser: &str,
    ) -> AppResult<String> {
        let account = self.auth.profile(id).await?;
        if !LegacyPasswordVerifier.verify(password, &account.password_hash) {
            return Err(denied());
        }
        self.auth.external_session(id, account.auth_version).await?;
        let proof = random_token();
        let mut tx = self.tx().await?;
        insert_ticket(
            &mut tx,
            &proof,
            "proof",
            browser,
            &json!({"account":id,"version":account.auth_version,"assurance":"password_recent"}),
            300,
        )
        .await?;
        tx.commit().await.map_err(db)?;
        Ok(proof)
    }
    pub async fn identities(&self, id: i64) -> AppResult<Value> {
        let rows:Vec<(String,String,bool,String)>=sqlx::query_as("SELECT i.provider_id,p.config->>'name',COALESCE((p.config->>'enabled')::boolean,false),p.config->>'kind' FROM oauth_identities i JOIN oauth_providers p ON p.id=i.provider_id WHERE i.account_id::bigint=$1 ORDER BY i.provider_id").bind(id).fetch_all(&self.pool).await.map_err(db)?;
        let account = self.auth.profile(id).await?;
        Ok(
            json!({"has_password":usable_password(&account.password_hash),"identities":rows.into_iter().map(|(provider_id,name,enabled,kind)|json!({"provider_id":provider_id,"name":name,"enabled":enabled,"can_confirm":enabled && kind != "github"})).collect::<Vec<_>>()}),
        )
    }
    pub async fn unlink(
        &self,
        id: i64,
        provider: &str,
        proof: &str,
        browser: &str,
    ) -> AppResult<()> {
        let mut tx = self.tx().await?;
        sqlx::query("LOCK TABLE accounts IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let (hash, version): (String, i64) =
            sqlx::query_as("SELECT password,\"authVersion\" FROM accounts WHERE id::bigint=$1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?
                .ok_or_else(denied)?;
        consume_proof(&mut tx, proof, browser, id, version).await?;
        let remaining:i64=sqlx::query_scalar("SELECT COUNT(*) FROM oauth_identities i JOIN oauth_providers p ON p.id=i.provider_id WHERE i.account_id::bigint=$1 AND i.provider_id<>$2 AND p.config->'enabled'='true'::jsonb").bind(id).bind(provider).fetch_one(&mut *tx).await.map_err(db)?;
        require_remaining_method(usable_password(&hash), remaining)?;
        let n = sqlx::query(
            "DELETE FROM oauth_identities WHERE account_id::bigint=$1 AND provider_id=$2",
        )
        .bind(id)
        .bind(provider)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if n != 1 {
            return Err(invalid("identity not linked"));
        }
        // Removing a login method revokes sessions and any proofs created before it.
        sqlx::query("UPDATE accounts SET \"authVersion\"=\"authVersion\"+1,\"apiToken\"='',\"updatedAt\"=now() WHERE id::bigint=$1").bind(id).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub async fn bootstrap_password(
        &self,
        id: i64,
        proof: &str,
        browser: &str,
        password: &str,
    ) -> AppResult<LoginResult> {
        if password.chars().count() < 8 || password.len() > 1024 {
            return Err(invalid(
                "password must have at least 8 characters and at most 1024 bytes",
            ));
        }
        let hash = LegacyPasswordHasher.hash(password)?;
        let mut tx = self.tx().await?;
        sqlx::query("LOCK TABLE accounts IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let (old, version): (String, i64) =
            sqlx::query_as("SELECT password,\"authVersion\" FROM accounts WHERE id::bigint=$1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?
                .ok_or_else(denied)?;
        if usable_password(&old) {
            return Err(invalid(
                "local password already exists; use the existing password change flow",
            ));
        }
        consume_proof(&mut tx, proof, browser, id, version).await?;
        sqlx::query("UPDATE accounts SET password=$2,\"authVersion\"=\"authVersion\"+1,\"apiToken\"='',\"updatedAt\"=now() WHERE id::bigint=$1").bind(id).bind(hash).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        self.auth.external_session(id, version + 1).await
    }
}
async fn insert_ticket(
    tx: &mut Transaction<'_, Postgres>,
    token: &str,
    kind: &str,
    browser: &str,
    payload: &Value,
    ttl: i32,
) -> AppResult<()> {
    sqlx::query("INSERT INTO oauth_tickets(digest,kind,browser,payload,expires_at) VALUES($1,$2,$3,$4,now()+make_interval(secs=>$5))").bind(digest(token)).bind(kind).bind(digest(browser)).bind(payload).bind(f64::from(ttl)).execute(&mut **tx).await.map_err(db)?;
    Ok(())
}
async fn consume_ticket(
    tx: &mut Transaction<'_, Postgres>,
    token: &str,
    kind: &str,
    browser: &str,
) -> AppResult<Value> {
    if !valid_token(token) || !valid_token(browser) {
        return Err(denied());
    }
    sqlx::query_scalar("DELETE FROM oauth_tickets WHERE digest=$1 AND kind=$2 AND browser=$3 AND expires_at>now() RETURNING payload").bind(digest(token)).bind(kind).bind(digest(browser)).fetch_optional(&mut **tx).await.map_err(db)?.ok_or_else(denied)
}
async fn consume_proof(
    tx: &mut Transaction<'_, Postgres>,
    token: &str,
    browser: &str,
    id: i64,
    version: i64,
) -> AppResult<()> {
    let v = consume_ticket(tx, token, "proof", browser).await?;
    if v["account"] != id
        || v["version"] != version
        || !matches!(
            v["assurance"].as_str(),
            Some("oidc_recent" | "password_recent")
        )
    {
        return Err(denied());
    }
    Ok(())
}
fn usable_password(hash: &str) -> bool {
    let parts: Vec<_> = hash.split(':').collect();
    parts.len() == 3
        && parts[0] == "pbkdf2"
        && hex::decode(parts[1]).is_ok()
        && hex::decode(parts[2]).is_ok_and(|v| v.len() == 64)
}
