use crate::{AppError, AppResult, RequestContext};
use async_trait::async_trait;
use serde_json::{Map, Value};
use std::sync::Arc;

pub const PUBLIC_KEYS: &[&str] = &[
    "language",
    "theme",
    "themeColor",
    "themeForegroundColor",
    "fontStyle",
    "customTitle",
    "signinFooterEnabled",
    "signinFooterText",
    "isCloseBackgroundAnimation",
    "customBackgroundUrl",
    "maxHomePageWidth",
    "hidePcEditor",
];
pub const PREFERENCE_KEYS: &[&str] = &[
    "language",
    "theme",
    "themeColor",
    "themeForegroundColor",
    "fontStyle",
    "textFoldLength",
    "smallDeviceCardColumns",
    "mediumDeviceCardColumns",
    "largeDeviceCardColumns",
    "timeFormat",
    "isHiddenMobileBar",
    "isHideCommentInCard",
    "isOrderByCreateTime",
    "toolbarVisibility",
    "isCloseDailyReview",
    "maxHomePageWidth",
    "hidePcEditor",
    "defaultHomePage",
];
pub const ADMIN_KEYS: &[&str] = &[
    "isAllowRegister",
    "customTitle",
    "signinFooterEnabled",
    "signinFooterText",
    "isCloseBackgroundAnimation",
    "customBackgroundUrl",
    "isAutoArchived",
    "autoArchivedDays",
];
#[must_use]
pub fn is_public_key(key: &str) -> bool {
    PUBLIC_KEYS.contains(&key)
}
pub fn validate_config_write(ctx: &RequestContext, key: &str, value: &Value) -> AppResult<()> {
    let actor = ctx
        .actor
        .as_ref()
        .ok_or_else(|| AppError::Unauthorized("authentication required".into()))?;
    if !PREFERENCE_KEYS.contains(&key) && !(actor.role == "superadmin" && ADMIN_KEYS.contains(&key))
    {
        return Err(AppError::Forbidden(
            "configuration key is unavailable or administrator-only".into(),
        ));
    }
    if value.is_null() || value.to_string().len() > 8192 {
        return Err(AppError::InvalidInput("invalid configuration value".into()));
    }
    let valid = match key {
        "language" => value.as_str().is_some_and(|v| v.len() <= 16),
        "theme" => value
            .as_str()
            .is_some_and(|v| ["light", "dark", "system"].contains(&v)),
        "defaultHomePage" => value
            .as_str()
            .is_some_and(|v| ["blinko", "notes", "todo", "all"].contains(&v)),
        "customBackgroundUrl" => value
            .as_str()
            .is_some_and(|v| v.is_empty() || v.starts_with("https://")),
        "textFoldLength"
        | "smallDeviceCardColumns"
        | "mediumDeviceCardColumns"
        | "largeDeviceCardColumns"
        | "autoArchivedDays" => value.as_i64().is_some_and(|v| (1..=10000).contains(&v)),
        "maxHomePageWidth" => value.as_i64().is_some_and(|v| (0..=10000).contains(&v)),
        "toolbarVisibility" => value.as_str().is_some_and(|v| {
            [
                "always-show-toolbar",
                "hide-toolbar-on-mobile",
                "always-hide-toolbar",
            ]
            .contains(&v)
        }),
        k if k.starts_with("is") || k.starts_with("hide") || k == "signinFooterEnabled" => {
            value.is_boolean()
        }
        _ => value.as_str().is_some(),
    };
    if !valid {
        return Err(AppError::InvalidInput("invalid configuration value".into()));
    }
    Ok(())
}
#[async_trait]
pub trait ConfigurationRepository: Send + Sync {
    async fn list_safe(&self, account_id: Option<i64>) -> AppResult<Map<String, Value>>;
    async fn registration_allowed(&self) -> AppResult<bool>;
    async fn save(&self, owner: Option<i64>, key: &str, value: Value) -> AppResult<()>;
}
#[derive(Clone)]
pub struct ConfigurationService {
    repository: Arc<dyn ConfigurationRepository>,
}
impl ConfigurationService {
    #[must_use]
    pub fn new(repository: Arc<dyn ConfigurationRepository>) -> Self {
        Self { repository }
    }
    pub async fn list(&self, ctx: &RequestContext) -> AppResult<Map<String, Value>> {
        self.repository
            .list_safe(ctx.actor.as_ref().map(|a| a.account_id))
            .await
    }
    pub async fn registration_allowed(&self) -> AppResult<bool> {
        self.repository.registration_allowed().await
    }
    pub async fn update(
        &self,
        ctx: &RequestContext,
        key: &str,
        value: Value,
    ) -> AppResult<Map<String, Value>> {
        validate_config_write(ctx, key, &value)?;
        let owner = if PREFERENCE_KEYS.contains(&key) {
            ctx.actor.as_ref().map(|a| a.account_id)
        } else {
            None
        };
        self.repository.save(owner, key, value).await?;
        self.list(ctx).await
    }
}
