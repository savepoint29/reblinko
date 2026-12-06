//! Real RSA fixtures and loopback HTTP assertions; no provider credentials or live hosts.
use blinko_infra::oauth::{
    Provider,
    http::{Endpoints, Policy, allowed_address, identity, verify_id_token},
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
fn signed(c: &Value) -> String {
    let mut h = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    h.kid = Some("test-key".into());
    jsonwebtoken::encode(
        &h,
        c,
        &jsonwebtoken::EncodingKey::from_rsa_der(include_bytes!("fixtures/oauth/rsa-private.der")),
    )
    .unwrap()
}
#[test]
fn real_rsa_signature_claims_algorithm_and_jwks_boundaries() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({"iss":"https://issuer.example","aud":"client","sub":"subject","iat":now,"exp":now+300,"nonce":"nonce"});
    let jwks: Value = serde_json::from_str(include_str!("fixtures/oauth/jwks.json")).unwrap();
    let verify = |c: &Value| {
        verify_id_token(
            &signed(c),
            &jwks,
            "https://issuer.example",
            "client",
            "nonce",
        )
    };
    assert_eq!(verify(&claims).unwrap(), "subject");
    for (key, value) in [
        ("iss", json!("https://other.example")),
        ("iss", json!("https://issuer.example/")),
        (
            "iss",
            json!(["https://issuer.example", "https://other.example"]),
        ),
        ("aud", json!("other")),
        ("azp", json!("other")),
        ("nonce", json!("other")),
        ("exp", json!(now - 60)),
        ("iat", json!(now + 120)),
        ("sub", json!("")),
        ("sub", json!(42)),
        ("aud", json!(["client", "other"])),
        ("exp", json!("99999999999")),
    ] {
        let mut c = claims.clone();
        c[key] = value;
        assert!(verify(&c).is_err(), "reject {key}: {c}");
    }
    let mut multi = claims.clone();
    multi["aud"] = json!(["client", "other"]);
    multi["azp"] = json!("client");
    assert!(verify(&multi).is_ok());
    let mut c = claims.clone();
    c.as_object_mut().unwrap().remove("nonce");
    assert!(verify(&c).is_err());
    let mut token = signed(&claims).into_bytes();
    let n = token.len();
    token[n - 12] = if token[n - 12] == b'A' { b'B' } else { b'A' };
    assert!(
        verify_id_token(
            std::str::from_utf8(&token).unwrap(),
            &jwks,
            "https://issuer.example",
            "client",
            "nonce"
        )
        .is_err()
    );
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(b"not-an-rsa-key"),
    )
    .unwrap();
    assert!(verify_id_token(&token, &jwks, "https://issuer.example", "client", "nonce").is_err());
    let mut duplicate = jwks.clone();
    duplicate["keys"]
        .as_array_mut()
        .unwrap()
        .push(jwks["keys"][0].clone());
    assert!(
        verify_id_token(
            &signed(&claims),
            &duplicate,
            "https://issuer.example",
            "client",
            "nonce"
        )
        .is_err()
    );
}
#[test]
fn address_policy_rejects_metadata_private_dns_and_transition_addresses() {
    for ip in [
        "127.0.0.1",
        "10.0.0.1",
        "192.168.1.2",
        "172.16.0.1",
        "::1",
        "fc00::1",
        "::ffff:127.0.0.1",
    ] {
        let ip = ip.parse().unwrap();
        assert!(!allowed_address(ip, false));
        assert!(allowed_address(ip, true));
    }
    for ip in [
        "169.254.169.254",
        "169.254.170.2",
        "0.0.0.0",
        "100.100.100.200",
        "224.0.0.1",
        "fe80::1",
        "::",
        "2002:7f00:1::",
        "64:ff9b::7f00:1",
        "2001::7f00:1",
        "::127.0.0.1",
    ] {
        let ip = ip.parse().unwrap();
        assert!(!allowed_address(ip, false), "{ip}");
        assert!(!allowed_address(ip, true), "never allowed: {ip}");
    }
    assert!(allowed_address("93.184.216.34".parse().unwrap(), false));
}
#[tokio::test]
async fn loopback_github_profile_pkce_redirect_and_response_bounds() {
    use axum::{
        Json, Router,
        extract::Form,
        response::Redirect,
        routing::{get, post},
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let app = Router::new()
        .route(
            "/token",
            post(
                |Form(f): Form<std::collections::HashMap<String, String>>| async move {
                    assert_eq!(f["code_verifier"], "verifier");
                    assert_eq!(f["client_secret"], "test-secret");
                    Json(json!({"access_token":"github-access","token_type":"bearer"}))
                },
            ),
        )
        .route(
            "/user",
            get(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer github-access");
                Json(json!({"id":123456,"email":"same@example.test","login":"mutable-login-name"}))
            }),
        )
        .route("/redirect", get(|| async { Redirect::temporary("/trap") }))
        .route(
            "/trap",
            get(move || {
                let h = h.clone();
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({}))
                }
            }),
        )
        .route(
            "/big",
            get(|| async { format!("\"{}\"", "x".repeat(262145)) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let policy = Policy {
        public_url: "http://127.0.0.1:3000".into(),
        private_issuers: vec![origin.clone()],
    };
    let provider = Provider {
        id: "github".into(),
        name: "GitHub fixture".into(),
        kind: "github".into(),
        client_id: "test-client".into(),
        client_secret: "test-secret".into(),
        issuer: origin.clone(),
        enabled: true,
    };
    let endpoints = Endpoints {
        authorization: format!("{origin}/authorize"),
        token: format!("{origin}/token"),
        userinfo: Some(format!("{origin}/user")),
        jwks: None,
    };
    assert_eq!(
        identity(
            &policy, &provider, &endpoints, "code", "verifier", "unused", false
        )
        .await
        .unwrap(),
        "123456"
    );
    assert!(
        identity(
            &policy, &provider, &endpoints, "code", "verifier", "unused", true
        )
        .await
        .is_err(),
        "GitHub OAuth cannot establish signed recent-authentication assurance"
    );
    assert!(
        policy
            .request(&format!("{origin}/redirect"), &origin, None, None)
            .await
            .is_err()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(
        policy
            .request(&format!("{origin}/big"), &origin, None, None)
            .await
            .is_err()
    );
    assert!(
        policy
            .request(
                "https://169.254.169.254/latest/meta-data",
                "https://public.example",
                None,
                None
            )
            .await
            .is_err()
    );
    assert!(
        policy
            .request("https://127.0.0.1:1", "https://public.example", None, None)
            .await
            .is_err()
    );
    assert!(
        policy
            .validate_endpoint("https://other.example/token", &origin)
            .is_err()
    );
    handle.abort();
}
