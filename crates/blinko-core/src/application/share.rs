use std::sync::Arc;

use crate::{
    AppError, AppResult,
    domain::{
        note::Note,
        share::{PublicShareDetail, PublicShareListQuery, PublicSharedNote, ShareNoteRequest},
    },
    ports::share::ShareRepository,
};

#[derive(Clone)]
pub struct ShareService {
    repository: Arc<dyn ShareRepository>,
}

impl ShareService {
    #[must_use]
    pub fn new(repository: Arc<dyn ShareRepository>) -> Self {
        Self { repository }
    }

    pub async fn public_session_detail(
        &self,
        key: &str,
        ticket: &str,
    ) -> AppResult<PublicShareDetail> {
        self.repository.public_session_detail(key, ticket).await
    }
    pub async fn public_admit(
        &self,
        key: &str,
        password: Option<&str>,
        ticket: Option<&str>,
    ) -> AppResult<String> {
        self.repository.public_admit(key, password, ticket).await
    }
    pub async fn public_session_access(
        &self,
        key: &str,
        ticket: &str,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        self.repository
            .public_session_access(key, ticket, resource)
            .await
    }
    pub async fn public_session_comment(
        &self,
        key: &str,
        ticket: &str,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        if content.trim().is_empty()
            || content.len() > 1_000_000
            || name.trim().is_empty()
            || name.len() > 100
        {
            return Err(AppError::InvalidInput(
                "Guest name and comment required".into(),
            ));
        }
        self.repository
            .public_session_comment(key, ticket, content, name, parent)
            .await
    }
    pub async fn public_access(
        &self,
        key: &str,
        password: Option<&str>,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        self.repository.public_access(key, password, resource).await
    }
    pub async fn public_guest_comment(
        &self,
        key: &str,
        password: Option<&str>,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        if content.trim().is_empty()
            || content.len() > 1_000_000
            || name.trim().is_empty()
            || name.len() > 100
        {
            return Err(AppError::InvalidInput(
                "Guest name and comment are required (name <=100 bytes, comment <=1 MB)".into(),
            ));
        }
        self.repository
            .public_guest_comment(key, password, content, name, parent)
            .await
    }
    pub async fn share_note(
        &self,
        account_id: i64,
        note_id: i64,
        request: &ShareNoteRequest,
    ) -> AppResult<Note> {
        self.repository
            .share_owned(account_id, note_id, request)
            .await?
            .ok_or_else(|| AppError::NotFound("Note not found".to_owned()))
    }

    pub async fn public_list(
        &self,
        query: &PublicShareListQuery,
    ) -> AppResult<Vec<PublicSharedNote>> {
        self.repository.public_list(query).await
    }

    pub async fn public_detail(
        &self,
        share_encrypted_url: &str,
        password: Option<&str>,
    ) -> AppResult<PublicShareDetail> {
        self.repository
            .public_detail(share_encrypted_url, password)
            .await
    }
}
