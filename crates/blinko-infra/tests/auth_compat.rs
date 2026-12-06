use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use blinko_core::{
    domain::account::Account,
    ports::auth::{PasswordVerifier, TokenService},
};
use blinko_infra::auth::{LegacyJwtTokenService, LegacyPasswordVerifier};

const PASSWORD: &str = "blinko-rust-p0";
const ENCODED: &str = "pbkdf2:00112233445566778899aabbccddeeff:88a81166e02b4a9bb3c1b0c9b79a0a54451137629aad9356f4ce96660d1d4aa5713aa2edf657ca99267c91be9345949f6aa35176c50e50d74ca28909b5b1cd2c";

fn account() -> Account {
    Account {
        id: 42,
        auth_version: 0,
        name: "demo".to_owned(),
        nickname: "Demo".to_owned(),
        password_hash: ENCODED.to_owned(),
        image: String::new(),
        api_token: String::new(),
        role: "user".to_owned(),
        login_type: String::new(),
    }
}

#[test]
fn verifies_frozen_pbkdf2_vector() {
    let verifier = LegacyPasswordVerifier;

    assert!(verifier.verify(PASSWORD, ENCODED));
    assert!(!verifier.verify("wrong", ENCODED));
    assert!(!verifier.verify(PASSWORD, "not-a-legacy-hash"));
}

#[test]
fn session_and_api_tokens_preserve_legacy_subject_shapes() {
    let tokens = LegacyJwtTokenService::new("p2-test-secret");
    let account = account();

    let session = tokens
        .issue_session(&account, false)
        .expect("session token");
    let api = tokens.issue_api_token(&account, None).expect("api token");

    let session_payload = decode_payload(&session);
    let api_payload = decode_payload(&api);

    assert!(session_payload["sub"].is_number());
    assert!(api_payload["sub"].is_string());
    assert_eq!(session_payload["twoFactorVerified"], false);
    assert!(api_payload.get("permissions").is_none());

    let session_verified = tokens.verify(&session).expect("verify session");
    let api_verified = tokens.verify(&api).expect("verify api");

    assert_eq!(session_verified.account_id, account.id);
    assert_eq!(api_verified.account_id, account.id);
}

fn decode_payload(token: &str) -> serde_json::Value {
    let payload = token.split('.').nth(1).expect("JWT payload");
    let bytes = URL_SAFE_NO_PAD.decode(payload).expect("base64url payload");
    serde_json::from_slice(&bytes).expect("JSON payload")
}
