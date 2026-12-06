use std::sync::Arc;

use crate::{
    AppError, AppResult,
    domain::account::Account,
    ports::auth::{AccountRepository, PasswordVerifier, TokenService},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoginResult {
    pub account: Account,
    pub token: String,
}

#[derive(Clone)]
pub struct AuthService {
    accounts: Arc<dyn AccountRepository>,
    passwords: Arc<dyn PasswordVerifier>,
    tokens: Arc<dyn TokenService>,
}

impl AuthService {
    #[must_use]
    pub fn new(
        accounts: Arc<dyn AccountRepository>,
        passwords: Arc<dyn PasswordVerifier>,
        tokens: Arc<dyn TokenService>,
    ) -> Self {
        Self {
            accounts,
            passwords,
            tokens,
        }
    }

    /// Verifies username and password as the first authentication factor and reports
    /// whether the account requires a second-factor TOTP challenge before session issuance.
    pub async fn verify_first_factor(
        &self,
        name: &str,
        password: &str,
    ) -> AppResult<(Account, bool)> {
        let account = self
            .accounts
            .find_by_name(name)
            .await?
            .ok_or_else(|| AppError::Unauthorized("invalid credentials".to_owned()))?;

        if !self.passwords.verify(password, &account.password_hash) {
            return Err(AppError::Unauthorized("invalid credentials".to_owned()));
        }

        let requires_two_factor = self.accounts.requires_two_factor(account.id).await?;
        Ok((account, requires_two_factor))
    }

    /// Verifies a raw password against an already-loaded account's stored password hash.
    #[must_use]
    pub fn verify_account_password(&self, account: &Account, password: &str) -> bool {
        self.passwords.verify(password, &account.password_hash)
    }

    /// Issues a session token after a server-side second-factor TOTP proof.
    pub fn issue_verified_session(&self, account: &Account) -> AppResult<LoginResult> {
        let token = self.tokens.issue_session(account, true)?;
        Ok(LoginResult {
            account: account.clone(),
            token,
        })
    }

    /// Issues a normal (non-2FA) session token for an already-authenticated account
    /// (e.g. immediately after disabling 2FA and bumping `auth_version`).
    pub fn issue_session_for_account(&self, account: &Account) -> AppResult<LoginResult> {
        let token = self.tokens.issue_session(account, false)?;
        Ok(LoginResult {
            account: account.clone(),
            token,
        })
    }

    pub async fn login_session(&self, name: &str, password: &str) -> AppResult<LoginResult> {
        let account = self.verify_credentials(name, password).await?;
        let token = self.tokens.issue_session(&account, false)?;

        Ok(LoginResult { account, token })
    }

    /// Called only after a server-side external identity proof. Rechecks revocation
    /// and the same legacy 2FA restriction as password/session authentication.
    pub async fn external_session(&self, id: i64, expected_version: i64) -> AppResult<LoginResult> {
        let account = self.profile(id).await?;
        self.reject_unsupported_two_factor(id).await?;
        if account.auth_version != expected_version {
            return Err(AppError::Unauthorized(
                "credentials changed; restart authorization".into(),
            ));
        }
        let token = self.tokens.issue_session(&account, false)?;
        Ok(LoginResult { account, token })
    }

    pub async fn login_api_token(&self, name: &str, password: &str) -> AppResult<LoginResult> {
        let mut account = self.verify_credentials(name, password).await?;
        let token = self.tokens.issue_api_token(&account, None)?;
        self.accounts.update_api_token(account.id, &token).await?;
        account.api_token.clone_from(&token);

        Ok(LoginResult { account, token })
    }

    /// Private owner operation; callers must obtain the ID from verified context.
    pub async fn rotate_api_token(&self, account_id: i64) -> AppResult<String> {
        self.reject_unsupported_two_factor(account_id).await?;
        let account = self.profile(account_id).await?;
        let token = self.tokens.issue_api_token(&account, None)?;
        self.accounts.update_api_token(account_id, &token).await?;
        Ok(token)
    }

    pub async fn issue_mcp_token(&self, account_id: i64) -> AppResult<String> {
        self.reject_unsupported_two_factor(account_id).await?;
        let account = self.profile(account_id).await?;
        self.tokens.issue_api_token(
            &account,
            Some(&["notes.list".into(), "notes.upsert".into()]),
        )
    }

    pub async fn authenticate_token(&self, token: &str) -> AppResult<Account> {
        let (account, permissions) = self.authenticate_token_with_permissions(token).await?;
        // Legacy consumers have no operation-specific scope guard. Never silently
        // drop verified restrictions; scoped consumers must use the explicit API.
        if permissions.is_some() {
            return Err(AppError::Forbidden(
                "scoped tokens require an operation-specific permission guard".to_owned(),
            ));
        }
        Ok(account)
    }

    pub async fn authenticate_token_with_permissions(
        &self,
        token: &str,
    ) -> AppResult<(Account, Option<Vec<String>>)> {
        let claims = self.tokens.verify(token)?;
        let account = self
            .accounts
            .find_by_id(claims.account_id)
            .await?
            .ok_or_else(|| AppError::Unauthorized("account no longer exists".to_owned()))?;
        if self.accounts.requires_two_factor(account.id).await?
            && claims.two_factor_verified != Some(true)
        {
            return Err(AppError::Forbidden(
                "two-factor authentication required; complete the two-factor challenge".into(),
            ));
        }
        if claims.auth_version.unwrap_or(0) != account.auth_version {
            return Err(AppError::Unauthorized(
                "credentials changed; sign in again".into(),
            ));
        }
        if claims.two_factor_verified.is_none()
            && claims.permissions.is_none()
            && account.api_token != token
        {
            return Err(AppError::Unauthorized("API token revoked".into()));
        }
        Ok((account, claims.permissions))
    }

    pub async fn profile(&self, account_id: i64) -> AppResult<Account> {
        self.accounts
            .find_by_id(account_id)
            .await?
            .ok_or_else(|| AppError::NotFound("account not found".to_owned()))
    }

    async fn verify_credentials(&self, name: &str, password: &str) -> AppResult<Account> {
        let (account, requires_two_factor) = self.verify_first_factor(name, password).await?;
        if requires_two_factor {
            return Err(AppError::Forbidden(
                "two-factor account requires a challenge; password-only access is disabled".into(),
            ));
        }
        Ok(account)
    }

    async fn reject_unsupported_two_factor(&self, id: i64) -> AppResult<()> {
        if self.accounts.requires_two_factor(id).await? {
            return Err(AppError::Forbidden(
                "two-factor account requires a challenge; password-only access is disabled".into(),
            ));
        }
        Ok(())
    }
}
