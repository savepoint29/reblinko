use async_trait::async_trait;

use crate::{
    AppResult,
    domain::note::{NewNote, Note, NoteListQuery, NotePatch, NoteRelations},
};

#[async_trait]
pub trait NoteRepository: Send + Sync {
    async fn list_owned(&self, account_id: i64, query: &NoteListQuery) -> AppResult<Vec<Note>>;

    async fn find_owned(&self, account_id: i64, note_id: i64) -> AppResult<Option<Note>>;

    /// One transaction must include note/history/tags/relations/outbox changes.
    async fn create_with_relations(
        &self,
        account_id: i64,
        note: &NewNote,
        relations: &NoteRelations,
    ) -> AppResult<Note>;
    async fn update_with_relations(
        &self,
        account_id: i64,
        note_id: i64,
        patch: &NotePatch,
        relations: &NoteRelations,
    ) -> AppResult<Option<Note>>;
    async fn create_owned(&self, account_id: i64, note: &NewNote) -> AppResult<Note> {
        self.create_with_relations(account_id, note, &NoteRelations::default())
            .await
    }

    async fn update_owned(
        &self,
        account_id: i64,
        note_id: i64,
        patch: &NotePatch,
    ) -> AppResult<Option<Note>> {
        self.update_with_relations(account_id, note_id, patch, &NoteRelations::default())
            .await
    }

    /// Atomically recycle all owned notes, or fail without changing any note.
    async fn trash_many_owned(&self, _account_id: i64, _ids: &[i64]) -> AppResult<usize> {
        Err(crate::AppError::unavailable(
            "notes",
            "atomic bulk recycle is unsupported",
        ))
    }

    async fn update_many_owned(
        &self,
        _account_id: i64,
        _updates: &[(i64, NotePatch)],
        _append_tag: Option<&str>,
    ) -> AppResult<usize> {
        Err(crate::AppError::unavailable(
            "notes",
            "atomic bulk update unsupported",
        ))
    }
    async fn delete_many_owned(
        &self,
        _account_id: i64,
        _ids: &[i64],
        _recycled_only: bool,
    ) -> AppResult<usize> {
        Err(crate::AppError::unavailable(
            "notes",
            "atomic bulk delete unsupported",
        ))
    }
    async fn delete_owned(&self, account_id: i64, note_id: i64) -> AppResult<bool>;
}

#[async_trait]
pub trait NoteTagIndexer: Send + Sync {
    async fn sync_note_tags(&self, account_id: i64, note_id: i64, content: &str) -> AppResult<()>;
}
