use async_trait::async_trait;

use crate::{AppResult, domain::account::Account};

#[async_trait]
pub trait AccountRepository: Send + Sync {
    async fn find_by_name(&self, name: &str) -> AppResult<Option<Account>>;
    async fn find_by_id(&self, id: i64) -> AppResult<Option<Account>>;
    async fn requires_two_factor(&self, _id: i64) -> AppResult<bool> {
        Ok(false)
    }

    async fn update_api_token(&self, id: i64, token: &str) -> AppResult<()>;
}

pub trait PasswordVerifier: Send + Sync {
    fn verify(&self, password: &str, encoded_hash: &str) -> bool;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedToken {
    pub account_id: i64,
    pub auth_version: Option<i64>,
    pub name: String,
    pub role: String,
    pub permissions: Option<Vec<String>>,
    pub two_factor_verified: Option<bool>,
}

pub trait TokenService: Send + Sync {
    fn issue_session(&self, account: &Account, two_factor_verified: bool) -> AppResult<String>;

    fn issue_api_token(
        &self,
        account: &Account,
        permissions: Option<&[String]>,
    ) -> AppResult<String>;

    fn verify(&self, token: &str) -> AppResult<VerifiedToken>;
}
