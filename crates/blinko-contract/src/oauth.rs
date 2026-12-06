//! Native browser OAuth request contracts. Secret-bearing DTOs deliberately omit Debug.
use serde::{Deserialize, Serialize};
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthCode {
    pub code: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthProof {
    pub proof: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthPasswordConfirmation {
    pub password: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthPasswordBootstrap {
    pub proof: String,
    pub password: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthStart {
    #[serde(default = "login")]
    pub mode: String,
    #[serde(default = "home")]
    pub return_path: String,
    #[serde(default)]
    pub proof: String,
}
fn login() -> String {
    "login".into()
}
fn home() -> String {
    "/".into()
}
