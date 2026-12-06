use crate::{
    AppResult,
    domain::operations::{ExportSelection, ImportPreview, Operation, PortableBatch, TransferNote},
};
use async_trait::async_trait;
use uuid::Uuid;
#[async_trait]
pub trait OperationsRepository: Send + Sync {
    async fn create(
        &self,
        owner: i64,
        kind: &str,
        notes: Option<&[TransferNote]>,
    ) -> AppResult<Operation>;
    async fn preflight(&self, _owner: i64, _batch: &PortableBatch) -> AppResult<ImportPreview> {
        Err(crate::AppError::InvalidInput(
            "portable transfers unavailable".into(),
        ))
    }
    async fn submit_preview(&self, _owner: i64, _id: Uuid) -> AppResult<Operation> {
        Err(crate::AppError::InvalidInput(
            "portable transfers unavailable".into(),
        ))
    }
    async fn export_selection(
        &self,
        _owner: i64,
        _selection: &ExportSelection,
    ) -> AppResult<Operation> {
        Err(crate::AppError::InvalidInput(
            "portable transfers unavailable".into(),
        ))
    }
    async fn list(&self, owner: i64) -> AppResult<Vec<Operation>>;
    async fn find(&self, owner: i64, id: Uuid) -> AppResult<Option<Operation>>;
    async fn cancel(&self, owner: i64, id: Uuid) -> AppResult<()>;
}
