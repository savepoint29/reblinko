use std::sync::Arc;

use crate::{
    AppError, AppResult,
    domain::note::{NewNote, Note, NoteListQuery, NotePatch, NoteRelations},
    ports::notes::NoteRepository,
};

#[derive(Clone)]
pub struct NoteService {
    notes: Arc<dyn NoteRepository>,
}

impl NoteService {
    #[must_use]
    pub fn new(notes: Arc<dyn NoteRepository>) -> Self {
        Self { notes }
    }

    pub async fn list(&self, account_id: i64, query: &NoteListQuery) -> AppResult<Vec<Note>> {
        self.notes.list_owned(account_id, query).await
    }

    pub async fn detail(&self, account_id: i64, note_id: i64) -> AppResult<Note> {
        self.notes
            .find_owned(account_id, note_id)
            .await?
            .ok_or_else(|| AppError::NotFound("note not found".to_owned()))
    }

    pub async fn create(&self, account_id: i64, note: &NewNote) -> AppResult<Note> {
        self.create_with_relations(account_id, note, &NoteRelations::default())
            .await
    }
    pub async fn create_with_relations(
        &self,
        account_id: i64,
        note: &NewNote,
        relations: &NoteRelations,
    ) -> AppResult<Note> {
        validate_relations(relations)?;
        crate::domain::note::validate_note_dates(note.created_at_millis, note.updated_at_millis)?;
        self.notes
            .create_with_relations(account_id, note, relations)
            .await
    }
    pub async fn update(
        &self,
        account_id: i64,
        note_id: i64,
        patch: &NotePatch,
    ) -> AppResult<Note> {
        self.update_with_relations(account_id, note_id, patch, &NoteRelations::default())
            .await
    }
    pub async fn update_with_relations(
        &self,
        account_id: i64,
        note_id: i64,
        patch: &NotePatch,
        relations: &NoteRelations,
    ) -> AppResult<Note> {
        validate_relations(relations)?;
        crate::domain::note::validate_note_dates(patch.created_at_millis, patch.updated_at_millis)?;
        self.notes
            .update_with_relations(account_id, note_id, patch, relations)
            .await?
            .ok_or_else(|| AppError::NotFound("note not found".into()))
    }

    pub async fn trash(&self, account_id: i64, note_id: i64) -> AppResult<Note> {
        self.update(
            account_id,
            note_id,
            &NotePatch {
                is_recycle: Some(true),
                ..NotePatch::default()
            },
        )
        .await
    }

    pub async fn trash_many(&self, account_id: i64, ids: &[i64]) -> AppResult<usize> {
        if ids.is_empty()
            || ids.len() > 50
            || ids.iter().any(|id| *id <= 0 || *id > i64::from(i32::MAX))
        {
            return Err(AppError::InvalidInput(
                "ids must contain 1..50 positive note IDs".to_owned(),
            ));
        }
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        self.notes.trash_many_owned(account_id, &ids).await
    }

    pub async fn update_many(
        &self,
        account: i64,
        updates: &[(i64, NotePatch)],
        append_tag: Option<&str>,
    ) -> AppResult<usize> {
        validate_batch_ids(&updates.iter().map(|(id, _)| *id).collect::<Vec<_>>())?;
        if append_tag.is_some_and(|t| {
            t.trim().is_empty() || t.len() > 256 || t.chars().any(char::is_whitespace)
        }) {
            return Err(AppError::InvalidInput("invalid tag".into()));
        }
        let mut updates = updates.to_vec();
        updates.sort_by_key(|(id, _)| *id);
        self.notes
            .update_many_owned(account, &updates, append_tag)
            .await
    }
    pub async fn delete_many(&self, account: i64, ids: &[i64]) -> AppResult<usize> {
        validate_batch_ids(ids)?;
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        self.notes.delete_many_owned(account, &ids, false).await
    }
    pub async fn clear_recycle_bin(&self, account: i64) -> AppResult<usize> {
        self.notes.delete_many_owned(account, &[], true).await
    }
    pub async fn delete(&self, account_id: i64, note_id: i64) -> AppResult<()> {
        if self.notes.delete_owned(account_id, note_id).await? {
            Ok(())
        } else {
            Err(AppError::NotFound("note not found".to_owned()))
        }
    }
}

fn validate_relations(relations: &NoteRelations) -> AppResult<()> {
    if relations.references.as_ref().is_some_and(|ids| {
        ids.len() > 100 || ids.iter().any(|id| *id <= 0 || *id > i64::from(i32::MAX))
    }) || relations.attachment_paths.len() > 100
        || relations
            .attachment_paths
            .iter()
            .any(|p| p.is_empty() || p.len() > 8192)
    {
        return Err(AppError::InvalidInput(
            "invalid or excessive note relations".into(),
        ));
    }
    Ok(())
}

fn validate_batch_ids(ids: &[i64]) -> AppResult<()> {
    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
    if ids.is_empty()
        || ids.len() > 100
        || ids.len() != unique.len()
        || ids.iter().any(|i| *i <= 0 || *i > i64::from(i32::MAX))
    {
        return Err(AppError::InvalidInput(
            "select 1–100 distinct positive note IDs".into(),
        ));
    }
    Ok(())
}
