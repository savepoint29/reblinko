use std::sync::Arc;

use crate::{
    AppResult, domain::reference::NoteReferenceRelations, ports::references::ReferenceRepository,
};

#[derive(Clone)]
pub struct ReferenceService {
    repository: Arc<dyn ReferenceRepository>,
}

impl ReferenceService {
    #[must_use]
    pub fn new(repository: Arc<dyn ReferenceRepository>) -> Self {
        Self { repository }
    }

    pub async fn sync(
        &self,
        account_id: i64,
        from_note_id: i64,
        to_note_ids: &[i64],
    ) -> AppResult<()> {
        self.repository
            .sync_owned(account_id, from_note_id, to_note_ids)
            .await
    }

    pub async fn relations(
        &self,
        account_id: i64,
        note_id: i64,
    ) -> AppResult<NoteReferenceRelations> {
        self.repository.relations_owned(account_id, note_id).await
    }
}
