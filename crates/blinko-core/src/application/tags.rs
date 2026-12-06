use std::{collections::HashSet, sync::Arc};

use crate::{
    AppError, AppResult,
    application::notes::NoteService,
    domain::{note::NotePatch, tag::Tag},
    ports::tags::TagRepository,
};

#[derive(Clone)]
pub struct TagService {
    repository: Arc<dyn TagRepository>,
    notes: Option<Arc<NoteService>>,
}

impl TagService {
    #[must_use]
    pub fn new(repository: Arc<dyn TagRepository>) -> Self {
        Self {
            repository,
            notes: None,
        }
    }

    #[must_use]
    pub fn with_notes(mut self, notes: Arc<NoteService>) -> Self {
        self.notes = Some(notes);
        self
    }

    pub async fn list(&self, account_id: i64) -> AppResult<Vec<Tag>> {
        self.repository.list(account_id).await
    }

    pub async fn full_name(&self, account_id: i64, id: i64) -> AppResult<String> {
        let mut current = self
            .repository
            .find_by_id(id)
            .await?
            .ok_or_else(|| AppError::NotFound("tag not found".to_owned()))?;

        if current.account_id != Some(account_id) {
            return Err(AppError::NotFound("tag not found".to_owned()));
        }

        let mut names = vec![current.name.clone()];
        let mut visited = HashSet::from([current.id]);

        while current.parent != 0 {
            let parent = self
                .repository
                .find_by_id(current.parent)
                .await?
                .ok_or_else(|| AppError::NotFound("tag parent not found".to_owned()))?;

            if parent.account_id != Some(account_id) {
                return Err(AppError::NotFound("tag parent not found".to_owned()));
            }
            if !visited.insert(parent.id) {
                return Err(AppError::Internal("tag parent cycle detected".to_owned()));
            }

            names.push(parent.name.clone());
            current = parent;
        }

        names.reverse();
        Ok(format!("#{}", names.join("/")))
    }

    pub async fn batch_add_to_notes(
        &self,
        account_id: i64,
        note_ids: &[i64],
        tag: &str,
    ) -> AppResult<()> {
        let tag = tag.trim().trim_start_matches('#');
        if tag.is_empty() {
            return Err(AppError::InvalidInput("tag must not be empty".to_owned()));
        }
        let notes = self.notes.as_ref().ok_or_else(|| {
            AppError::Configuration("tag note mutations are not configured".to_owned())
        })?;

        for note_id in note_ids {
            let note = notes.detail(account_id, *note_id).await?;
            notes
                .update(
                    account_id,
                    *note_id,
                    &NotePatch {
                        content: Some(format!("{} #{}", note.content, tag)),
                        ..NotePatch::default()
                    },
                )
                .await?;
        }
        Ok(())
    }

    pub async fn rename_in_notes(
        &self,
        account_id: i64,
        tag_id: i64,
        old_name: &str,
        new_name: &str,
    ) -> AppResult<()> {
        let tag = self
            .repository
            .find_by_id(tag_id)
            .await?
            .ok_or_else(|| AppError::NotFound("tag not found".to_owned()))?;
        if tag.account_id != Some(account_id) {
            return Err(AppError::NotFound("tag not found".to_owned()));
        }

        let notes = self.notes.as_ref().ok_or_else(|| {
            AppError::Configuration("tag note mutations are not configured".to_owned())
        })?;
        let note_ids = self.repository.note_ids_for_tag(account_id, tag_id).await?;
        let old_marker = format!("#{}", old_name);
        let new_marker = format!("#{}", new_name);

        for note_id in note_ids {
            let note = notes.detail(account_id, note_id).await?;
            let content = note.content.replace(&old_marker, &new_marker);
            if content != note.content {
                notes
                    .update(
                        account_id,
                        note_id,
                        &NotePatch {
                            content: Some(content),
                            ..NotePatch::default()
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn delete_only_tag(&self, account_id: i64, tag_id: i64) -> AppResult<()> {
        self.repository.delete_only_tag(account_id, tag_id).await
    }

    pub async fn delete_tag_with_notes(&self, account_id: i64, tag_id: i64) -> AppResult<()> {
        let notes = self.notes.as_ref().ok_or_else(|| {
            AppError::Configuration("tag note mutations are not configured".to_owned())
        })?;
        let note_ids = self.repository.note_ids_for_tag(account_id, tag_id).await?;

        for note_id in note_ids {
            notes.trash(account_id, note_id).await?;
        }

        self.repository.delete_only_tag(account_id, tag_id).await
    }

    pub async fn update_icon(&self, account_id: i64, id: i64, icon: &str) -> AppResult<Tag> {
        self.repository.update_icon(account_id, id, icon).await
    }

    pub async fn update_order(&self, account_id: i64, id: i64, sort_order: i32) -> AppResult<Tag> {
        self.repository
            .update_order(account_id, id, sort_order)
            .await
    }
}
