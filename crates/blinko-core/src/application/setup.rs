use std::sync::Arc;

use crate::{
    AppError, AppResult,
    domain::account::Account,
    ports::setup::{PasswordHasher, SetupRepository},
};

#[derive(Clone)]
pub struct SetupService {
    repository: Arc<dyn SetupRepository>,
    passwords: Arc<dyn PasswordHasher>,
}

impl SetupService {
    #[must_use]
    pub fn new(repository: Arc<dyn SetupRepository>, passwords: Arc<dyn PasswordHasher>) -> Self {
        Self {
            repository,
            passwords,
        }
    }

    pub async fn needs_setup(&self) -> AppResult<bool> {
        Ok(self.repository.account_count().await? == 0)
    }

    pub async fn initialize_first_admin(&self, name: &str, password: &str) -> AppResult<Account> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::InvalidInput(
                "admin name must not be empty".to_owned(),
            ));
        }
        if name.chars().count() > 128 {
            return Err(AppError::InvalidInput(
                "admin name must be at most 128 characters".to_owned(),
            ));
        }
        if password.chars().count() < 8 {
            return Err(AppError::InvalidInput(
                "admin password must be at least 8 characters".to_owned(),
            ));
        }

        let password_hash = self.passwords.hash(password)?;
        self.repository
            .create_first_superadmin(name, &password_hash)
            .await?
            .ok_or_else(|| AppError::Forbidden("setup already completed".to_owned()))
    }
}
