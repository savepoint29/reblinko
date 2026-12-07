//! Native `/api/v2/plugins/*` HTTP routes for scoped per-account plugin documents (ADR 0035).

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query},
    http::StatusCode,
    routing::{delete, get},
};
use blinko_contract::api::{
    PluginDocumentListResponse, PluginDocumentResponse, PluginDocumentSummaryResponse,
    UpsertPluginDocumentRequest,
};
use blinko_core::{
    application::plugins::{PluginDocumentRepository, PluginService},
    domain::plugin::PluginDocument,
};
use blinko_infra::plugins::{PostgresPluginDocumentRepository, SqlitePluginDocumentRepository};
use serde::Deserialize;

use crate::{ApiError, AppState, AuthenticatedContext, database_handle::DatabaseHandle};

pub(crate) fn router(database: DatabaseHandle) -> Router<AppState> {
    let repo: Arc<dyn PluginDocumentRepository> = match database {
        DatabaseHandle::Postgres(pool) => Arc::new(PostgresPluginDocumentRepository::new(pool)),
        DatabaseHandle::Sqlite(pool) => Arc::new(SqlitePluginDocumentRepository::new(pool)),
    };
    let service = Arc::new(PluginService::new(repo));

    Router::new()
        .route("/api/v2/plugins/documents", get(list_documents))
        .route(
            "/api/v2/plugins/{plugin_id}/documents",
            delete(delete_plugin_documents),
        )
        .route(
            "/api/v2/plugins/{plugin_id}/documents/{doc_key}",
            get(get_document)
                .put(upsert_document)
                .delete(delete_document),
        )
        .layer(Extension(service))
}

#[derive(Deserialize)]
struct ListPluginDocumentsQuery {
    plugin_id: Option<String>,
}

fn to_response(doc: PluginDocument) -> PluginDocumentResponse {
    PluginDocumentResponse {
        plugin_id: doc.plugin_id,
        doc_key: doc.doc_key,
        content: doc.content,
        updated_at_millis: doc.updated_at_millis,
    }
}

async fn list_documents(
    AuthenticatedContext(context): AuthenticatedContext,
    Extension(service): Extension<Arc<PluginService>>,
    Query(query): Query<ListPluginDocumentsQuery>,
) -> Result<Json<PluginDocumentListResponse>, ApiError> {
    let items = service
        .list(&context, query.plugin_id.as_deref())
        .await?
        .into_iter()
        .map(|summary| PluginDocumentSummaryResponse {
            plugin_id: summary.plugin_id,
            doc_key: summary.doc_key,
            updated_at_millis: summary.updated_at_millis,
        })
        .collect();
    Ok(Json(PluginDocumentListResponse { items }))
}

async fn get_document(
    AuthenticatedContext(context): AuthenticatedContext,
    Extension(service): Extension<Arc<PluginService>>,
    Path((plugin_id, doc_key)): Path<(String, String)>,
) -> Result<Json<PluginDocumentResponse>, ApiError> {
    let doc = service.get(&context, &plugin_id, &doc_key).await?;
    Ok(Json(to_response(doc)))
}

async fn upsert_document(
    AuthenticatedContext(context): AuthenticatedContext,
    Extension(service): Extension<Arc<PluginService>>,
    Path((plugin_id, doc_key)): Path<(String, String)>,
    Json(request): Json<UpsertPluginDocumentRequest>,
) -> Result<Json<PluginDocumentResponse>, ApiError> {
    let doc = service
        .upsert(&context, &plugin_id, &doc_key, &request.content)
        .await?;
    Ok(Json(to_response(doc)))
}

async fn delete_document(
    AuthenticatedContext(context): AuthenticatedContext,
    Extension(service): Extension<Arc<PluginService>>,
    Path((plugin_id, doc_key)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    service.delete(&context, &plugin_id, &doc_key).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_plugin_documents(
    AuthenticatedContext(context): AuthenticatedContext,
    Extension(service): Extension<Arc<PluginService>>,
    Path(plugin_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    service.delete_plugin(&context, &plugin_id).await?;
    Ok(StatusCode::NO_CONTENT)
}
