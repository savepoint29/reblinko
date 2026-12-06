use async_trait::async_trait;

use crate::{
    AppResult,
    domain::{
        note::Note,
        share::{PublicShareDetail, PublicShareListQuery, PublicSharedNote, ShareNoteRequest},
    },
};

#[async_trait]
pub trait ShareRepository: Send + Sync {
    async fn public_session_detail(&self, key: &str, ticket: &str) -> AppResult<PublicShareDetail> {
        let _ = (key, ticket);
        Err(crate::AppError::NotFound("Share unavailable".into()))
    }
    async fn public_admit(
        &self,
        key: &str,
        password: Option<&str>,
        ticket: Option<&str>,
    ) -> AppResult<String> {
        let _ = (key, password, ticket);
        Err(crate::AppError::NotFound(
            "Share session unsupported".into(),
        ))
    }
    async fn public_session_access(
        &self,
        key: &str,
        ticket: &str,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        let _ = (key, ticket, resource);
        Err(crate::AppError::NotFound(
            "Share session unsupported".into(),
        ))
    }
    async fn public_session_comment(
        &self,
        key: &str,
        ticket: &str,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        let _ = (key, ticket, content, name, parent);
        Err(crate::AppError::NotFound(
            "Share session unsupported".into(),
        ))
    }
    /// Validate a live share without consuming another page view. Resource IDs
    /// are checked against that note; owner is authorization context, never actor.
    async fn public_access(
        &self,
        key: &str,
        password: Option<&str>,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        let _ = (key, password, resource);
        Err(crate::AppError::Forbidden(
            "Public access unsupported".into(),
        ))
    }
    async fn public_guest_comment(
        &self,
        key: &str,
        password: Option<&str>,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        let _ = (key, password, content, name, parent);
        Err(crate::AppError::Forbidden(
            "Public comments unsupported".into(),
        ))
    }
    async fn share_owned(
        &self,
        account_id: i64,
        note_id: i64,
        request: &ShareNoteRequest,
    ) -> AppResult<Option<Note>>;

    async fn public_list(&self, query: &PublicShareListQuery) -> AppResult<Vec<PublicSharedNote>>;

    async fn public_detail(
        &self,
        share_encrypted_url: &str,
        password: Option<&str>,
    ) -> AppResult<PublicShareDetail>;
}
