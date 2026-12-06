use blinko_contract::api::{AuthUser, LoginRequest, LoginResponse, ProfileResponse};
use blinko_core::AppError;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyLoginRequest {
    pub username: String,
    pub password: String,
}

impl From<LegacyLoginRequest> for LoginRequest {
    fn from(value: LegacyLoginRequest) -> Self {
        Self {
            name: value.username,
            password: value.password,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyAuthUser {
    pub id: i64,
    pub name: String,
    pub role: String,
    pub nickname: String,
    pub image: String,
}

impl From<AuthUser> for LegacyAuthUser {
    fn from(value: AuthUser) -> Self {
        Self {
            id: value.id,
            name: value.name,
            role: value.role,
            nickname: value.nickname,
            image: value.image,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyLoginResponse {
    pub user: LegacyAuthUser,
    pub token: String,
}

impl From<LoginResponse> for LegacyLoginResponse {
    fn from(value: LoginResponse) -> Self {
        Self {
            user: value.user.into(),
            token: value.token,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyProfileResponse {
    pub user: LegacyAuthUser,
}

impl From<ProfileResponse> for LegacyProfileResponse {
    fn from(value: ProfileResponse) -> Self {
        Self {
            user: value.user.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyLogoutResponse {
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyHttpError {
    pub status: u16,
    pub error: String,
}

#[must_use]
pub fn legacy_logout_response() -> LegacyLogoutResponse {
    LegacyLogoutResponse {
        message: "Logout successful".to_owned(),
    }
}

#[must_use]
pub fn legacy_login_error(error: &AppError) -> LegacyHttpError {
    match error {
        AppError::Unauthorized(_) => LegacyHttpError {
            status: 401,
            // Native auth intentionally does not disclose whether the user or password was wrong.
            error: "Authentication failed".to_owned(),
        },
        _ => LegacyHttpError {
            status: 500,
            error: "Internal server error".to_owned(),
        },
    }
}

#[must_use]
pub fn legacy_profile_missing_token_error() -> LegacyHttpError {
    LegacyHttpError {
        status: 401,
        error: "Not authenticated".to_owned(),
    }
}

#[must_use]
pub fn legacy_profile_error(error: &AppError) -> LegacyHttpError {
    match error {
        AppError::Unauthorized(_) => LegacyHttpError {
            status: 401,
            error: "Invalid token".to_owned(),
        },
        AppError::NotFound(_) => LegacyHttpError {
            status: 404,
            error: "User not found".to_owned(),
        },
        _ => LegacyHttpError {
            status: 401,
            error: "Authentication failed".to_owned(),
        },
    }
}

/// Returns legacy token candidates in the order Blinko 1.8.8 tries them:
/// Authorization header first, then the `token` query parameter.
///
/// The upstream helper uses JavaScript `replace("Bearer ", "")` rather than
/// requiring the prefix, so this adapter mirrors that behavior.
#[must_use]
pub fn legacy_token_candidates(
    authorization: Option<&str>,
    query_token: Option<&str>,
) -> Vec<String> {
    let mut candidates = Vec::with_capacity(2);

    if let Some(value) = authorization.filter(|value| !value.is_empty()) {
        candidates.push(value.replacen("Bearer ", "", 1));
    }
    if let Some(value) = query_token.filter(|value| !value.is_empty()) {
        candidates.push(value.to_owned());
    }

    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_renames_username_to_native_name() {
        let native: LoginRequest = LegacyLoginRequest {
            username: "demo".to_owned(),
            password: "secret".to_owned(),
        }
        .into();

        assert_eq!(native.name, "demo");
        assert_eq!(native.password, "secret");
    }

    #[test]
    fn token_candidates_preserve_legacy_precedence() {
        assert_eq!(
            legacy_token_candidates(Some("Bearer header-token"), Some("query-token")),
            vec!["header-token".to_owned(), "query-token".to_owned()]
        );
    }

    #[test]
    fn profile_errors_keep_legacy_http_shape() {
        assert_eq!(
            legacy_profile_missing_token_error(),
            LegacyHttpError {
                status: 401,
                error: "Not authenticated".to_owned(),
            }
        );
        assert_eq!(
            legacy_profile_error(&AppError::Unauthorized("bad token".to_owned())),
            LegacyHttpError {
                status: 401,
                error: "Invalid token".to_owned(),
            }
        );
    }
}
