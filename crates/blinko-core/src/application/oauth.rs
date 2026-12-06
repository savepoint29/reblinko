//! Provider-independent rules. External identity never implies an email/name merge.
use crate::{AppError, AppResult};

pub fn safe_return_path(path: &str) -> AppResult<String> {
    // Small allowlist avoids scheme-relative, encoded and router redirect surprises.
    if ["/", "/settings", "/all", "/resources", "/review"].contains(&path) {
        Ok(path.into())
    } else {
        Err(AppError::InvalidInput(
            "unsupported OAuth return path".into(),
        ))
    }
}

pub fn require_remaining_method(local: bool, enabled_identities: i64) -> AppResult<()> {
    if !local && enabled_identities == 0 {
        return Err(AppError::Forbidden(
            "cannot remove the final usable login method".into(),
        ));
    }
    Ok(())
}

pub fn require_registration(has_accounts: bool, enabled: bool) -> AppResult<()> {
    if !has_accounts || !enabled {
        return Err(AppError::Forbidden(
            "registration is disabled; first administrator uses setup".into(),
        ));
    }
    Ok(())
}
