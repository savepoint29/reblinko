use async_trait::async_trait;

use crate::{AppResult, domain::reference::NoteReferenceRelations};

#[async_trait]
pub trait ReferenceRepository: Send + Sync {
    async fn sync_owned(
        &self,
        account_id: i64,
        from_note_id: i64,
        to_note_ids: &[i64],
    ) -> AppResult<()>;

    async fn relations_owned(
        &self,
        account_id: i64,
        note_id: i64,
    ) -> AppResult<NoteReferenceRelations>;
}
