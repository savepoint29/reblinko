//! Direct, DNS-pinned, bounded requests. Proxy environment variables are intentionally
//! ignored: a proxy resolving the name would invalidate the DNS address check.
use super::{Provider, denied, invalid};
use blinko_core::{AppError, AppResult};

use reqwest::{
    Client, Method,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use url::Url;

#[derive(Clone, Default)]
pub struct Policy {
    pub public_url: String,
    pub private_issuers: Vec<String>,
}
impl Policy {
    pub fn from_env() -> Self {
        Self {
            public_url: std::env::var("BLINKO_PUBLIC_URL")
                .unwrap_or_default()
                .trim_end_matches('/')
                .into(),
            private_issuers: std::env::var("BLINKO_OAUTH_PRIVATE_ISSUERS")
                .unwrap_or_default()
                .split(',')
                .filter(|v| !v.trim().is_empty())
                .map(|v| v.trim().into())
                .collect(),
        }
    }
    pub fn app_url(&self) -> AppResult<Url> {
        let u = clean_url(&self.public_url)?;
        if u.path() != "/"
            || (u.scheme() != "https" && !(u.scheme() == "http" && loopback_host(&u)))
        {
            return Err(invalid(
                "BLINKO_PUBLIC_URL must be a trusted HTTPS origin (HTTP loopback for development)",
            ));
        }
        Ok(u)
    }
    pub fn callback(&self, id: &str) -> AppResult<String> {
        Ok(self
            .app_url()?
            .join(&format!("api/v2/oauth/{id}/callback"))
            .map_err(|_| denied())?
            .to_string())
    }
    pub fn secure_cookie(&self) -> bool {
        self.public_url.starts_with("https://")
    }
    pub fn validate_endpoint(&self, value: &str, issuer: &str) -> AppResult<Url> {
        let u = clean_url(value)?;
        let private = self.private_issuers.contains(&issuer.to_string());
        if u.scheme() != "https" && !(private && u.scheme() == "http" && loopback_host(&u)) {
            return Err(invalid("OAuth endpoints require HTTPS"));
        }
        // An allowlisted issuer grants private access only to its own origin.
        if private && clean_url(issuer)?.origin() != u.origin() {
            return Err(invalid("private issuer endpoints must share its origin"));
        }
        Ok(u)
    }
    pub async fn request(
        &self,
        url: &str,
        issuer: &str,
        form: Option<&[(&str, &str)]>,
        bearer: Option<&str>,
    ) -> AppResult<Value> {
        let u = self.validate_endpoint(url, issuer)?;
        let host = u.host_str().ok_or_else(denied)?.trim_matches(['[', ']']);
        let port = u.port_or_known_default().ok_or_else(denied)?;
        let addresses: Vec<SocketAddr> = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| remote())?
        .map_err(|_| remote())?
        .collect();
        let private = self.private_issuers.contains(&issuer.to_owned());
        if addresses.is_empty() || addresses.iter().any(|a| !allowed_address(a.ip(), private)) {
            return Err(invalid("OAuth destination is not permitted"));
        }
        let mut headers = HeaderMap::new();
        headers.insert("accept", HeaderValue::from_static("application/json"));
        headers.insert("user-agent", HeaderValue::from_static("blinko-rust-oauth"));
        if let Some(token) = bearer {
            let mut h = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| denied())?;
            h.set_sensitive(true);
            headers.insert(AUTHORIZATION, h);
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .resolve_to_addrs(host, &addresses)
            .default_headers(headers)
            .build()
            .map_err(|_| remote())?;
        let mut req = client.request(
            if form.is_some() {
                Method::POST
            } else {
                Method::GET
            },
            u,
        );
        if let Some(f) = form {
            req = req.form(f);
        }
        let mut response = req.send().await.map_err(|_| remote())?;
        if !response.status().is_success() {
            return Err(remote());
        }
        if response.content_length().is_some_and(|n| n > 262144) {
            return Err(remote());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| remote())? {
            if bytes.len() + chunk.len() > 262144 {
                return Err(remote());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| remote())
    }
}
fn remote() -> AppError {
    AppError::unavailable(
        "OAuth provider",
        "provider request or response validation failed",
    )
}
fn clean_url(v: &str) -> AppResult<Url> {
    let u = Url::parse(v).map_err(|_| invalid("invalid OAuth URL"))?;
    if v.len() > 2048
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(invalid("invalid OAuth URL"));
    }
    Ok(u)
}
fn loopback_host(u: &Url) -> bool {
    u.host_str().is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|a| a.is_loopback())
    })
}
pub fn allowed_address(ip: IpAddr, private: bool) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            if v.is_unspecified()
                || v.is_link_local()
                || v.is_multicast()
                || v.is_broadcast()
                || o[0] == 0
                || o[0] >= 224
                || o[0] == 169
                || o[0] == 100 && (64..=127).contains(&o[1])
                || o[0] == 198 && (18..=19).contains(&o[1])
                || o[0] == 192 && o[1] == 0 && o[2] == 0
                || v.is_documentation()
            {
                return false;
            }
            private || !(v.is_private() || v.is_loopback())
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return allowed_address(IpAddr::V4(v4), private);
            }
            if v.is_loopback() || v.is_unique_local() {
                return private;
            }
            let s = v.segments();
            // Global unicast only. Never allow transition/tunnel, documentation,
            // IPv4-compatible, metadata/link-local or multicast destinations.
            s[0] & 0xe000 == 0x2000
                && s[0] != 0x2002
                && s[0] != 0x3fff
                && !(s[0] == 0x2001
                    && (s[1] == 0
                        || s[1] == 0xdb8
                        || s[1] & 0xfff0 == 0x10
                        || s[1] & 0xfff0 == 0x20))
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Endpoints {
    pub authorization: String,
    pub token: String,
    pub jwks: Option<String>,
    pub userinfo: Option<String>,
}
pub async fn discover(policy: &Policy, p: &Provider) -> AppResult<Endpoints> {
    if p.kind == "github" {
        return Ok(Endpoints {
            authorization: "https://github.com/login/oauth/authorize".into(),
            token: "https://github.com/login/oauth/access_token".into(),
            jwks: None,
            userinfo: Some("https://api.github.com/user".into()),
        });
    }
    let v = policy
        .request(
            &format!(
                "{}/.well-known/openid-configuration",
                p.issuer.trim_end_matches('/')
            ),
            &p.issuer,
            None,
            None,
        )
        .await?;
    if v["issuer"] != p.issuer {
        return Err(denied());
    }
    let field = |k: &str| -> AppResult<String> {
        let value = v[k].as_str().ok_or_else(denied)?;
        policy.validate_endpoint(value, &p.issuer)?;
        Ok(value.into())
    };
    Ok(Endpoints {
        authorization: field("authorization_endpoint")?,
        token: field("token_endpoint")?,
        jwks: Some(field("jwks_uri")?),
        userinfo: v
            .get("userinfo_endpoint")
            .map(|_| field("userinfo_endpoint"))
            .transpose()?,
    })
}
pub async fn identity(
    policy: &Policy,
    p: &Provider,
    e: &Endpoints,
    code: &str,
    verifier: &str,
    nonce: &str,
    require_recent_auth: bool,
) -> AppResult<String> {
    if require_recent_auth && p.kind == "github" {
        return Err(denied());
    }
    let callback = policy.callback(&p.id)?;
    let v = policy
        .request(
            &e.token,
            &p.issuer,
            Some(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &callback),
                ("client_id", &p.client_id),
                ("client_secret", &p.client_secret),
                ("code_verifier", verifier),
            ]),
            None,
        )
        .await?;
    let access = v["access_token"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 16384)
        .ok_or_else(denied)?;
    if !v["token_type"]
        .as_str()
        .is_some_and(|v| v.eq_ignore_ascii_case("bearer"))
    {
        return Err(denied());
    }
    if p.kind == "github" {
        let user = policy
            .request(
                e.userinfo.as_deref().ok_or_else(denied)?,
                &p.issuer,
                None,
                Some(access),
            )
            .await?;
        return user["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .map(|id| id.to_string())
            .ok_or_else(denied);
    }
    let jwks = policy
        .request(e.jwks.as_deref().ok_or_else(denied)?, &p.issuer, None, None)
        .await?;
    let sub = verified_subject(
        v["id_token"].as_str().ok_or_else(denied)?,
        &jwks,
        &p.issuer,
        &p.client_id,
        nonce,
        require_recent_auth,
    )?;
    if let Some(userinfo) = &e.userinfo {
        let user = policy
            .request(userinfo, &p.issuer, None, Some(access))
            .await?;
        if user["sub"] != sub {
            return Err(denied());
        }
    }
    Ok(sub)
}
pub fn verify_id_token(
    token: &str,
    jwks: &Value,
    issuer: &str,
    client: &str,
    nonce: &str,
) -> AppResult<String> {
    verified_subject(token, jwks, issuer, client, nonce, false)
}
fn verified_subject(
    token: &str,
    jwks: &Value,
    issuer: &str,
    client: &str,
    nonce: &str,
    require_recent_auth: bool,
) -> AppResult<String> {
    use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
    if token.len() > 32768 {
        return Err(denied());
    }
    let header = decode_header(token).map_err(|_| denied())?;
    if header.alg != Algorithm::RS256 {
        return Err(denied());
    }
    let kid = header
        .kid
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(denied)?;
    let keys = jwks["keys"]
        .as_array()
        .filter(|v| v.len() <= 32)
        .ok_or_else(denied)?;
    let matching: Vec<_> = keys.iter().filter(|k| k["kid"] == kid).collect();
    if matching.len() != 1 {
        return Err(denied());
    }
    let k = matching[0];
    if k["kty"] != "RSA"
        || k.get("alg").is_some_and(|a| a != "RS256")
        || k.get("use").is_some_and(|u| u != "sig")
        || k.get("key_ops").is_some_and(|v| {
            !v.as_array()
                .is_some_and(|a| a.iter().any(|s| s == "verify"))
        })
    {
        return Err(denied());
    }
    let key = DecodingKey::from_rsa_components(
        k["n"].as_str().ok_or_else(denied)?,
        k["e"].as_str().ok_or_else(denied)?,
    )
    .map_err(|_| denied())?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[client]);
    validation.set_required_spec_claims(&["exp", "iat", "iss", "aud", "sub"]);
    validation.leeway = 30;
    validation.validate_nbf = true;
    let c = decode::<Value>(token, &key, &validation)
        .map_err(|_| denied())?
        .claims;
    // The JWT library also accepts issuer arrays; OIDC requires this exact string.
    if c["iss"].as_str() != Some(issuer) {
        return Err(denied());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| denied())?
        .as_secs();
    if require_recent_auth {
        let auth_time = c["auth_time"].as_u64().ok_or_else(denied)?;
        if auth_time > now + 30 || now.saturating_sub(auth_time) > 300 {
            return Err(denied());
        }
    }
    let iat = c["iat"].as_u64().ok_or_else(denied)?;
    let exp = c["exp"].as_u64().ok_or_else(denied)?;
    if c["nonce"] != nonce
        || iat > now + 30
        || exp <= iat
        || now.saturating_sub(iat) > 600
        || c.get("azp").is_some_and(|a| a != client)
        || c["aud"].as_array().is_some_and(|a| a.len() > 1) && c["azp"] != client
    {
        return Err(denied());
    }
    c["sub"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 255 && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(denied)
}
