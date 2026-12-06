use async_trait::async_trait;

use crate::{AppResult, domain::account::Account};

#[async_trait]
pub trait SetupRepository: Send + Sync {
    async fn account_count(&self) -> AppResult<i64>;

    async fn create_first_superadmin(
        &self,
        name: &str,
        password_hash: &str,
    ) -> AppResult<Option<Account>>;
}

pub trait PasswordHasher: Send + Sync {
    fn hash(&self, password: &str) -> AppResult<String>;
}
