use blinko_core::RequestContext;
use blinko_core::application::configuration::{is_public_key, validate_config_write};

#[test]
fn bootstrap_never_exposes_secrets_and_config_writes_are_scoped() {
    for key in [
        "JWT_SECRET",
        "twoFactorSecret",
        "twoFactorLastStep",
        "s3AccessKeySecret",
        "p6.ai.provider.v1",
        "oauth2Providers",
    ] {
        assert!(!is_public_key(key));
    }
    assert!(is_public_key("language"));
    let user = RequestContext::authenticated(uuid::Uuid::nil(), 1, "user");
    assert!(
        validate_config_write(
            &user,
            "toolbarVisibility",
            &serde_json::json!("hide-toolbar-on-mobile")
        )
        .is_ok()
    );
    assert!(validate_config_write(&user, "maxHomePageWidth", &serde_json::json!(0)).is_ok());
    assert!(validate_config_write(&user, "toolbarVisibility", &serde_json::json!({})).is_err());
    let mut ctx = RequestContext::anonymous(uuid::Uuid::nil());
    assert!(validate_config_write(&ctx, "language", &serde_json::json!("zh")).is_err());
    ctx = RequestContext::authenticated(uuid::Uuid::nil(), 1, "user");
    assert!(validate_config_write(&ctx, "language", &serde_json::json!("zh")).is_ok());
    assert!(validate_config_write(&ctx, "isAllowRegister", &serde_json::json!(true)).is_err());
    assert!(validate_config_write(&ctx, "twoFactorEnabled", &serde_json::json!(false)).is_err());
    assert!(validate_config_write(&ctx, "twoFactorLastStep", &serde_json::json!(0)).is_err());
}
