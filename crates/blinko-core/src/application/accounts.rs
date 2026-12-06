use crate::{
    AppError, AppResult, RequestContext,
    domain::account::Account,
    ports::{auth::PasswordVerifier, setup::PasswordHasher},
};
use async_trait::async_trait;
use std::sync::Arc;

pub fn authorize_account(ctx: &RequestContext, target: i64, admin_only: bool) -> AppResult<()> {
    let a = ctx
        .actor
        .as_ref()
        .ok_or_else(|| AppError::Unauthorized("authentication required".into()))?;
    if a.role != "superadmin" && (admin_only || a.account_id != target) {
        return Err(AppError::Forbidden(
            "account ownership or administrator permission required".into(),
        ));
    }
    Ok(())
}
#[async_trait]
pub trait AccountDirectory: Send + Sync {
    async fn list(&self) -> AppResult<Vec<Account>>;
    async fn get(&self, id: i64) -> AppResult<Option<Account>>;
    async fn register(&self, name: &str, password_hash: &str, admin: bool) -> AppResult<Account>;
    async fn update_profile(&self, id: i64, nickname: &str, image: &str) -> AppResult<()>;
    async fn update_password(&self, id: i64, expected_hash: &str, hash: &str) -> AppResult<()>;
    async fn delete(&self, id: i64) -> AppResult<()>;
}
#[derive(Clone)]
pub struct AccountService {
    directory: Arc<dyn AccountDirectory>,
    hasher: Arc<dyn PasswordHasher>,
    verifier: Arc<dyn PasswordVerifier>,
}
impl AccountService {
    #[must_use]
    pub fn new(
        directory: Arc<dyn AccountDirectory>,
        hasher: Arc<dyn PasswordHasher>,
        verifier: Arc<dyn PasswordVerifier>,
    ) -> Self {
        Self {
            directory,
            hasher,
            verifier,
        }
    }
    pub async fn public_directory(&self, ctx: &RequestContext) -> AppResult<Vec<Account>> {
        let id = ctx
            .actor
            .as_ref()
            .ok_or_else(|| AppError::Unauthorized("authentication required".into()))?
            .account_id;
        authorize_account(ctx, id, false)?;
        self.directory.list().await
    }
    pub async fn list(&self, ctx: &RequestContext) -> AppResult<Vec<Account>> {
        authorize_account(ctx, 0, true)?;
        self.directory.list().await
    }
    pub async fn detail(&self, ctx: &RequestContext, id: i64) -> AppResult<Account> {
        authorize_account(ctx, id, false)?;
        self.directory
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound("account not found".into()))
    }
    pub async fn register(&self, name: &str, password: &str) -> AppResult<Account> {
        Self::validate_credentials(name, password)?;
        self.directory
            .register(name, &self.hasher.hash(password)?, false)
            .await
    }
    pub async fn create_user(
        &self,
        ctx: &RequestContext,
        name: &str,
        password: &str,
    ) -> AppResult<Account> {
        authorize_account(ctx, 0, true)?;
        Self::validate_credentials(name, password)?;
        self.directory
            .register(name, &self.hasher.hash(password)?, true)
            .await
    }
    pub async fn update_profile(
        &self,
        ctx: &RequestContext,
        id: i64,
        nickname: &str,
        image: &str,
    ) -> AppResult<Account> {
        authorize_account(ctx, id, false)?;
        if nickname.chars().count() > 128
            || image.len() > 2048
            || !(image.is_empty() || image.starts_with("/api/") || image.starts_with("https://"))
        {
            return Err(AppError::InvalidInput("invalid profile".into()));
        }
        self.directory.update_profile(id, nickname, image).await?;
        self.detail(ctx, id).await
    }
    pub async fn update_password(
        &self,
        ctx: &RequestContext,
        id: i64,
        old: &str,
        new: &str,
    ) -> AppResult<()> {
        let a = self.detail(ctx, id).await?;
        Self::validate_credentials(&a.name, new)?;
        if !self.verifier.verify(old, &a.password_hash) {
            return Err(AppError::Unauthorized("invalid current password".into()));
        }
        self.directory
            .update_password(id, &a.password_hash, &self.hasher.hash(new)?)
            .await
    }
    pub async fn reset_password(&self, ctx: &RequestContext, id: i64, new: &str) -> AppResult<()> {
        authorize_account(ctx, id, true)?;
        let account = self.detail(ctx, id).await?;
        Self::validate_credentials(&account.name, new)?;
        self.directory
            .update_password(id, &account.password_hash, &self.hasher.hash(new)?)
            .await
    }
    pub async fn delete(&self, ctx: &RequestContext, id: i64) -> AppResult<()> {
        authorize_account(ctx, id, true)?;
        if ctx.actor.as_ref().is_some_and(|a| a.account_id == id) {
            return Err(AppError::InvalidInput(
                "cannot delete current administrator".into(),
            ));
        }
        self.directory.delete(id).await
    }
    fn validate_credentials(name: &str, password: &str) -> AppResult<()> {
        if name.trim().is_empty()
            || name.trim() != name
            || name.chars().count() > 128
            || password.chars().count() < 8
            || password.len() > 1024
        {
            return Err(AppError::InvalidInput(
                "username must be 1–128 characters; password must be 8–1024 bytes".into(),
            ));
        }
        Ok(())
    }
}
