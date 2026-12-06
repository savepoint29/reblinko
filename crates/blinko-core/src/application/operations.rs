use crate::{
    ActorContext, AppError, AppResult,
    domain::operations::{
        ExportSelection, ImportPreview, Operation, PortableBatch, TransferNote,
        validate_portable_batch,
    },
    ports::operations::OperationsRepository,
};
use std::sync::Arc;
use uuid::Uuid;
#[derive(Clone)]
pub struct OperationsService {
    repository: Arc<dyn OperationsRepository>,
}
impl OperationsService {
    pub fn new(repository: Arc<dyn OperationsRepository>) -> Self {
        Self { repository }
    }
    pub async fn import(
        &self,
        actor: &ActorContext,
        notes: &[TransferNote],
    ) -> AppResult<Operation> {
        if notes.is_empty() || notes.len() > 1000 {
            return Err(AppError::InvalidInput(
                "import requires 1..1000 notes".into(),
            ));
        }
        let mut bytes = 0;
        for n in notes {
            bytes += n.content.len() + n.metadata.as_ref().map_or(0, |m| m.to_string().len());
            if n.content.len() > 1048576 || ![-1, 0, 1, 2].contains(&n.note_type) {
                return Err(AppError::InvalidInput("invalid imported note".into()));
            }
        }
        if bytes > 8 * 1024 * 1024 {
            return Err(AppError::InvalidInput("import exceeds 8 MiB".into()));
        }
        self.repository
            .create(actor.account_id, "import.notes", Some(notes))
            .await
    }
    pub async fn preflight(
        &self,
        actor: &ActorContext,
        batch: &PortableBatch,
    ) -> AppResult<ImportPreview> {
        validate_portable_batch(batch)?;
        self.repository.preflight(actor.account_id, batch).await
    }
    pub async fn submit_preview(&self, actor: &ActorContext, id: Uuid) -> AppResult<Operation> {
        self.repository.submit_preview(actor.account_id, id).await
    }
    pub async fn export_selection(
        &self,
        actor: &ActorContext,
        selection: &ExportSelection,
    ) -> AppResult<Operation> {
        if !["json", "markdown", "zip"].contains(&selection.format.as_str())
            || (selection.format == "markdown"
                && selection.note_ids.as_ref().is_none_or(|ids| ids.len() != 1))
            || selection
                .note_ids
                .as_ref()
                .is_some_and(|ids| ids.is_empty() || ids.len() > 1000)
        {
            return Err(AppError::InvalidInput(
                "invalid export format or selection".into(),
            ));
        }
        self.repository
            .export_selection(actor.account_id, selection)
            .await
    }
    pub async fn export(&self, actor: &ActorContext) -> AppResult<Operation> {
        self.repository
            .create(actor.account_id, "export.notes", None)
            .await
    }
    pub async fn backup(&self, actor: &ActorContext) -> AppResult<Operation> {
        admin(actor)?;
        self.repository
            .create(actor.account_id, "backup.create", None)
            .await
    }
    pub async fn list(&self, actor: &ActorContext) -> AppResult<Vec<Operation>> {
        let mut rows = self.repository.list(actor.account_id).await?;
        if actor.role != "superadmin" {
            rows.retain(|r| r.kind != "backup.create")
        }
        Ok(rows)
    }
    pub async fn find(&self, actor: &ActorContext, id: Uuid) -> AppResult<Operation> {
        let op = self
            .repository
            .find(actor.account_id, id)
            .await?
            .ok_or_else(|| AppError::NotFound("operation not found".into()))?;
        if op.kind == "backup.create" {
            admin(actor)?
        }
        Ok(op)
    }
    pub async fn cancel(&self, actor: &ActorContext, id: Uuid) -> AppResult<()> {
        let op = self.find(actor, id).await?;
        if !["pending", "running"].contains(&op.state.as_str()) {
            return Err(AppError::InvalidInput(
                "operation is no longer active".into(),
            ));
        }
        if op.kind == "backup.create" {
            return Err(AppError::InvalidInput(
                "backup cancellation is unavailable after its maintenance window starts".into(),
            ));
        }
        self.repository.cancel(actor.account_id, id).await
    }
}
fn admin(actor: &ActorContext) -> AppResult<()> {
    if actor.role != "superadmin" {
        Err(AppError::Forbidden("superadmin required".into()))
    } else {
        Ok(())
    }
}
