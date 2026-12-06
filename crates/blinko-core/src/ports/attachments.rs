use async_trait::async_trait;

use crate::{
    AppResult,
    domain::attachment::{Attachment, AttachmentAccess, AttachmentLocationUpdate, NewAttachment},
};

#[async_trait]
pub trait AttachmentRepository: Send + Sync {
    async fn create_owned(
        &self,
        account_id: i64,
        attachment: &NewAttachment,
    ) -> AppResult<Option<Attachment>>;

    async fn create_pending_owned(
        &self,
        account_id: i64,
        attachment: &NewAttachment,
    ) -> AppResult<Option<i64>>;

    async fn mark_ready_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        size: u64,
    ) -> AppResult<Option<Attachment>>;

    async fn mark_failed_and_enqueue_cleanup(
        &self,
        account_id: i64,
        attachment_id: i64,
        reason: &str,
    ) -> AppResult<bool>;

    async fn find_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
    ) -> AppResult<Option<Attachment>>;

    async fn find_readable(
        &self,
        account_id: i64,
        attachment_id: i64,
    ) -> AppResult<Option<Attachment>> {
        self.find_owned(account_id, attachment_id).await
    }

    async fn find_owned_by_path(
        &self,
        account_id: i64,
        path: &str,
    ) -> AppResult<Option<Attachment>>;

    async fn find_readable_by_path(
        &self,
        account_id: i64,
        path: &str,
    ) -> AppResult<Option<Attachment>> {
        self.find_owned_by_path(account_id, path).await
    }
    async fn find_access_by_path(&self, path: &str) -> AppResult<Option<AttachmentAccess>>;

    async fn path_has_any_record(&self, path: &str) -> AppResult<bool>;

    async fn list_for_note(&self, account_id: i64, note_id: i64) -> AppResult<Vec<Attachment>>;

    async fn list_browser_owned(&self, account_id: i64) -> AppResult<Vec<Attachment>>;

    async fn list_prefix_owned(
        &self,
        account_id: i64,
        prefix_path: &str,
    ) -> AppResult<Vec<Attachment>>;

    async fn find_many_owned(
        &self,
        account_id: i64,
        attachment_ids: &[i64],
    ) -> AppResult<Vec<Attachment>>;

    async fn attach_paths_to_note(
        &self,
        account_id: i64,
        note_id: i64,
        paths: &[String],
    ) -> AppResult<Vec<Attachment>>;

    /// Persist and recover a storage relocation before publishing its catalog location.
    async fn relocate_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        update: &AttachmentLocationUpdate,
        storage: &dyn super::storage::ObjectStorage,
    ) -> AppResult<Option<Attachment>>;

    async fn update_location_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        update: &AttachmentLocationUpdate,
    ) -> AppResult<Option<Attachment>>;

    async fn request_delete_owned(
        &self,
        account_id: i64,
        attachment_id: i64,
        reason: &str,
    ) -> AppResult<Option<Attachment>>;

    async fn request_delete_many_owned(
        &self,
        account_id: i64,
        attachment_ids: &[i64],
        reason: &str,
    ) -> AppResult<u64>;
}
