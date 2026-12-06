use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blinko_compat::{
    legacy_api::{
        LegacyApiError, LegacyNoteListInput, LegacyNoteUpsert, LegacyNoteUpsertInput,
        legacy_note_upsert_error,
    },
    legacy_auth::{
        LegacyHttpError, LegacyLoginRequest, LegacyLoginResponse, LegacyLogoutResponse,
        LegacyProfileResponse, legacy_login_error, legacy_logout_response, legacy_profile_error,
        legacy_profile_missing_token_error, legacy_token_candidates,
    },
    legacy_comments::{
        LegacyCommentCreateInput, LegacyCommentDeleteInput, LegacyCommentListInput,
        LegacyCommentUpdateInput,
    },
    legacy_share::{
        LegacyPublicShareDetailInput, LegacyPublicShareListInput, LegacyShareNoteInput,
    },
    legacy_storage::{
        LEGACY_STREAM_THRESHOLD_BYTES, LegacyAttachmentListInput, LegacyCreateFolderInput,
        LegacyDeleteAttachmentInput, LegacyDeleteManyAttachmentsInput, LegacyFileDeleteInput,
        LegacyMoveAttachmentInput, LegacyRenameAttachmentInput, LegacyStoragePath,
        local_path_from_capture, parse_api_path,
    },
    legacy_tags::{
        LegacyTagBatchUpdateInput, LegacyTagIconInput, LegacyTagIdInput, LegacyTagOrderInput,
        LegacyTagRenameInput,
    },
};
use blinko_contract::api::{AuthUser, LoginRequest, LoginResponse, ProfileResponse};
use blinko_core::{
    AppError,
    application::auth::LoginResult,
    domain::{
        attachment::{AttachmentBrowserItem, AttachmentBrowserQuery, AttachmentUpload},
        note::{Note, NoteTimeOrder},
        share::{
            PublicShareDetail, PublicShareDetailError, PublicSharedNote, ShareAttachment,
            ShareTagRelation,
        },
        tag::Tag,
    },
    ports::storage::{StorageRange, StorageStream},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::AppState;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/login", post(login))
        .route("/api/auth/profile", get(profile))
        .route("/api/auth/logout", post(logout))
        .route(
            "/api/file/upload",
            post(legacy_file_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/file/delete", post(legacy_file_delete))
        .route("/api/file/{*path}", get(legacy_file_get))
        .route("/api/trpc/{*procedures}", post(trpc))
        .route("/v1/note/list", post(http_note_list))
        .route("/v1/note/share", post(http_note_share))
        .route("/v1/note/public-list", post(http_public_note_list))
        .route("/v1/note/public-detail", post(http_public_note_detail))
        .route("/v1/tags/list", get(http_tags_list))
        .route("/v1/tags/batch-update", post(http_tags_batch_update))
        .route("/v1/tags/update-name", post(http_tags_update_name))
        .route("/v1/tags/update-icon", post(http_tags_update_icon))
        .route("/v1/tags/delete-only-tag", post(http_tags_delete_only))
        .route(
            "/v1/tags/delete-tag-with-notes",
            post(http_tags_delete_with_notes),
        )
        .route("/v1/comment/create", post(http_comment_create))
        .route("/v1/comment/list", post(http_comment_list))
        .route("/v1/comment/delete", post(http_comment_delete))
        .route("/v1/comment/update", post(http_comment_update))
}

async fn login(State(state): State<AppState>, Json(request): Json<LegacyLoginRequest>) -> Response {
    let native: LoginRequest = request.into();
    match state
        .auth
        .verify_first_factor(&native.name, &native.password)
        .await
    {
        Ok((account, true)) => {
            let handle = state.database.handle();
            match crate::two_factor::create_challenge(&handle, account.id, account.auth_version)
                .await
            {
                Ok(challenge) => Json(json!({
                    "requiresTwoFactor": true,
                    "userId": account.id,
                    "challenge": challenge.challenge,
                    "expiresAtMillis": challenge.expires_at_millis
                }))
                .into_response(),
                Err(error) => legacy_http_error(legacy_login_error(&error)),
            }
        }
        Ok((account, false)) => match state.auth.issue_session_for_account(&account) {
            Ok(result) => {
                let response: LegacyLoginResponse = native_login_response(result).into();
                Json(response).into_response()
            }
            Err(error) => legacy_http_error(legacy_login_error(&error)),
        },
        Err(error) => legacy_http_error(legacy_login_error(&error)),
    }
}

async fn profile(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());

    // The direct 1.8.8 profile route only accepted Bearer auth. Keep query-token
    // disabled here; query-token belongs to legacy tRPC context creation.
    if authorization.is_none() {
        return legacy_http_error(legacy_profile_missing_token_error());
    }

    let Some(token) = legacy_token_candidates(authorization, None)
        .into_iter()
        .next()
    else {
        return legacy_http_error(legacy_profile_missing_token_error());
    };

    match state.auth.authenticate_token(&token).await {
        Ok(account) => {
            let native = ProfileResponse {
                user: auth_user(account),
            };
            let response: LegacyProfileResponse = native.into();
            Json(response).into_response()
        }
        Err(error) => legacy_http_error(legacy_profile_error(&error)),
    }
}

async fn logout() -> Json<LegacyLogoutResponse> {
    Json(legacy_logout_response())
}

#[derive(Debug, Default, Deserialize)]
struct TrpcQuery {
    batch: Option<String>,
    token: Option<String>,
}

async fn trpc(
    State(state): State<AppState>,
    Path(procedures): Path<String>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(body): Json<Value>,
) -> Response {
    let paths: Vec<&str> = procedures
        .split(',')
        .filter(|path| !path.is_empty())
        .collect();
    if paths.is_empty() {
        return trpc_http_error(
            StatusCode::NOT_FOUND,
            trpc_error("", "NOT_FOUND", 404, -32004, "No procedure found"),
            false,
        );
    }

    let is_batch = query.batch.as_deref() == Some("1") || paths.len() > 1;
    let inputs = match parse_inputs(&body, paths.len(), is_batch) {
        Ok(inputs) => inputs,
        Err(message) => {
            return trpc_http_error(
                StatusCode::BAD_REQUEST,
                trpc_error(paths[0], "BAD_REQUEST", 400, -32600, &message),
                is_batch,
            );
        }
    };

    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let all_public = paths.iter().all(|path| {
        matches!(
            *path,
            "comments.create" | "comments.list" | "notes.publicList" | "notes.publicDetail"
        )
    });
    let account_id = match authenticate_legacy(&state, authorization, query.token.as_deref()).await
    {
        Ok(account_id) => account_id,
        Err(_) if all_public => 0,
        Err(error) => {
            return trpc_http_error(
                StatusCode::UNAUTHORIZED,
                trpc_error(paths[0], "UNAUTHORIZED", 401, -32001, &error.to_string()),
                is_batch,
            );
        }
    };

    let mut responses = Vec::with_capacity(paths.len());
    let mut first_error_status = None;

    for (path, input) in paths.iter().zip(inputs) {
        match call_legacy_procedure(&state, account_id, path, input).await {
            Ok(data) => responses.push(trpc_success(data)),
            Err(error) => {
                let (status, code, numeric_code, message) = map_trpc_error(path, error);
                first_error_status.get_or_insert(status);
                responses.push(trpc_error(
                    path,
                    code,
                    status.as_u16(),
                    numeric_code,
                    &message,
                ));
            }
        }
    }

    let value = if is_batch {
        Value::Array(responses)
    } else {
        responses.into_iter().next().expect("one tRPC response")
    };

    let status = first_error_status.unwrap_or(StatusCode::OK);
    (status, Json(value)).into_response()
}

async fn authenticate_legacy(
    state: &AppState,
    authorization: Option<&str>,
    query_token: Option<&str>,
) -> Result<i64, AppError> {
    let candidates = legacy_token_candidates(authorization, query_token);
    if candidates.is_empty() {
        return Err(AppError::Unauthorized("Unauthorized".to_owned()));
    }

    let mut last_error = AppError::Unauthorized("Unauthorized".to_owned());
    for token in candidates {
        match state.auth.authenticate_token(&token).await {
            Ok(account) => return Ok(account.id),
            Err(error) => last_error = error,
        }
    }

    Err(last_error)
}

async fn call_legacy_procedure(
    state: &AppState,
    account_id: i64,
    path: &str,
    input: Value,
) -> Result<SuperJsonValue, FacadeError> {
    match path {
        "notes.list" => {
            let request: LegacyNoteListInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let query = request
                .into_core(NoteTimeOrder::UpdatedAt)
                .map_err(FacadeError::Compat)?;
            let notes = state
                .notes
                .list(account_id, &query)
                .await
                .map_err(FacadeError::App)?;
            superjson_notes_with_relations(state, account_id, notes).await
        }
        "notes.detail" => {
            let request: blinko_compat::legacy_api::LegacyNoteDetailInput =
                serde_json::from_value(input)
                    .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            match state.notes.detail(account_id, request.id).await {
                Ok(note) => superjson_note_with_relations(state, account_id, note).await,
                Err(AppError::NotFound(_)) => Ok(SuperJsonValue::plain(Value::Null)),
                Err(error) => Err(FacadeError::App(error)),
            }
        }
        "notes.upsert" => {
            let request: LegacyNoteUpsertInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let note = match request.into_core().map_err(FacadeError::Compat)? {
                LegacyNoteUpsert::Create {
                    note,
                    references,
                    attachment_paths,
                } => state
                    .notes
                    .create_with_relations(
                        account_id,
                        &note,
                        &blinko_core::domain::note::NoteRelations {
                            references,
                            attachment_paths,
                        },
                    )
                    .await
                    .map_err(FacadeError::App)?,
                LegacyNoteUpsert::Update {
                    note_id,
                    patch,
                    references,
                    attachment_paths,
                } => state
                    .notes
                    .update_with_relations(
                        account_id,
                        note_id,
                        &patch,
                        &blinko_core::domain::note::NoteRelations {
                            references,
                            attachment_paths,
                        },
                    )
                    .await
                    .map_err(FacadeError::App)?,
            };
            Ok(superjson_note(note, false))
        }
        "notes.shareNote" => {
            let request: LegacyShareNoteInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let (note_id, request) = request.into_core().map_err(FacadeError::Compat)?;
            let note = state
                .shares
                .share_note(account_id, note_id, &request)
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_note(note, false))
        }
        "notes.publicList" => {
            let request: LegacyPublicShareListInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let notes = state
                .shares
                .public_list(&request.into())
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_public_share_list(notes))
        }
        "notes.publicDetail" => {
            let request: LegacyPublicShareDetailInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let detail = state
                .shares
                .public_detail(&request.share_encrypted_url, request.password.as_deref())
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_public_share_detail(detail))
        }
        "attachments.list" => {
            let request: LegacyAttachmentListInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let items = state
                .attachments
                .browser_list(
                    account_id,
                    &AttachmentBrowserQuery {
                        page: request.page,
                        size: request.size,
                        search_text: request.search_text,
                        folder: request.folder,
                    },
                )
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_attachment_browser(items))
        }
        "attachments.createFolder" => {
            let request: LegacyCreateFolderInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let (folder_name, folder_path) = state
                .attachments
                .create_folder(
                    account_id,
                    &request.folder_name,
                    request.parent_folder.as_deref(),
                )
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!({
                "success": true,
                "folderName": folder_name,
                "folderPath": folder_path
            })))
        }
        "attachments.rename" => {
            let request: LegacyRenameAttachmentInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            if request.is_folder.unwrap_or(false) {
                let old_prefix = request.old_folder_path.ok_or_else(|| {
                    FacadeError::BadRequest("oldFolderPath is required".to_owned())
                })?;
                state
                    .attachments
                    .rename_folder(account_id, &old_prefix, &request.new_name)
                    .await
                    .map_err(FacadeError::App)?;
                Ok(SuperJsonValue::plain(json!({ "success": true })))
            } else {
                let id = request
                    .id
                    .ok_or_else(|| FacadeError::BadRequest("id is required".to_owned()))?;
                let attachment = state
                    .attachments
                    .rename_file(account_id, id, &request.new_name)
                    .await
                    .map_err(FacadeError::App)?;
                Ok(superjson_attachment(attachment))
            }
        }
        "attachments.move" => {
            let request: LegacyMoveAttachmentInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            state
                .attachments
                .move_files(account_id, &request.source_ids, &request.target_folder)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!({
                "success": true,
                "message": "Files moved successfully"
            })))
        }
        "attachments.delete" => {
            let request: LegacyDeleteAttachmentInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            if request.is_folder.unwrap_or(false) {
                if let Some(folder_path) = request.folder_path {
                    state
                        .attachments
                        .delete_folder(account_id, &folder_path)
                        .await
                        .map_err(FacadeError::App)?;
                }
                Ok(SuperJsonValue::plain(json!({
                    "success": true,
                    "message": "Folder and its contents deleted successfully"
                })))
            } else {
                let id = request
                    .id
                    .ok_or_else(|| FacadeError::BadRequest("id is required".to_owned()))?;
                state
                    .attachments
                    .delete(account_id, id)
                    .await
                    .map_err(FacadeError::App)?;
                Ok(SuperJsonValue::plain(json!({
                    "success": true,
                    "message": "File deleted successfully"
                })))
            }
        }
        "attachments.deleteMany" => {
            let request: LegacyDeleteManyAttachmentsInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            state
                .attachments
                .delete_many_metadata(account_id, &request.ids)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!({
                "success": true,
                "message": "Files deleted successfully"
            })))
        }
        "tags.list" => {
            let tags = state
                .tags
                .list(account_id)
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_tags(tags))
        }
        "tags.fullTagNameById" => {
            let request: LegacyTagIdInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let name = state
                .tags
                .full_name(account_id, request.id)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!(name)))
        }
        "tags.updateTagMany" => {
            let request: LegacyTagBatchUpdateInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            state
                .tags
                .batch_add_to_notes(account_id, &request.ids, &request.tag)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!(true)))
        }
        "tags.updateTagName" => {
            let request: LegacyTagRenameInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            state
                .tags
                .rename_in_notes(account_id, request.id, &request.old_name, &request.new_name)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!(true)))
        }
        "tags.updateTagIcon" => {
            let request: LegacyTagIconInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let tag = state
                .tags
                .update_icon(account_id, request.id, &request.icon)
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_tag(tag))
        }
        "tags.deleteOnlyTag" => {
            let request: LegacyTagIdInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            state
                .tags
                .delete_only_tag(account_id, request.id)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!(true)))
        }
        "tags.deleteTagWithAllNote" => {
            let request: LegacyTagIdInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            state
                .tags
                .delete_tag_with_notes(account_id, request.id)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!(true)))
        }
        "comments.create" => {
            let request: LegacyCommentCreateInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            state
                .comments
                .create(
                    (account_id != 0).then_some(account_id),
                    &blinko_core::domain::comment::NewComment {
                        content: request.content,
                        note_id: request.note_id,
                        parent_id: request.parent_id,
                        guest_name: request.guest_name,
                        guest_ip: None,
                        guest_ua: None,
                    },
                )
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!(true)))
        }
        "comments.list" => {
            let request: LegacyCommentListInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let ascending = match request.order_by.as_str() {
                "asc" => true,
                "desc" => false,
                _ => return Err(FacadeError::BadRequest("invalid orderBy".to_owned())),
            };
            let comments = state
                .comments
                .list(
                    (account_id != 0).then_some(account_id),
                    request.note_id,
                    request.page,
                    request.size,
                    ascending,
                )
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_comment_list(comments))
        }
        "comments.delete" => {
            if account_id == 0 {
                return Err(FacadeError::App(AppError::Unauthorized(
                    "Unauthorized".to_owned(),
                )));
            }
            let request: LegacyCommentDeleteInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let success = state
                .comments
                .delete(account_id, request.id)
                .await
                .map_err(FacadeError::App)?;
            Ok(SuperJsonValue::plain(json!({ "success": success })))
        }
        "comments.update" => {
            if account_id == 0 {
                return Err(FacadeError::App(AppError::Unauthorized(
                    "Unauthorized".to_owned(),
                )));
            }
            let request: LegacyCommentUpdateInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let comment = state
                .comments
                .update(account_id, request.id, &request.content)
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_comment(comment))
        }
        "tags.updateTagOrder" => {
            let request: LegacyTagOrderInput = serde_json::from_value(input)
                .map_err(|error| FacadeError::BadRequest(error.to_string()))?;
            let tag = state
                .tags
                .update_order(account_id, request.id, request.sort_order)
                .await
                .map_err(FacadeError::App)?;
            Ok(superjson_tag(tag))
        }
        _ => Err(FacadeError::ProcedureNotFound),
    }
}

#[derive(Debug, Default, Deserialize)]
struct LegacyFileQuery {
    token: Option<String>,
    thumbnail: Option<String>,
    download: Option<String>,
}

async fn legacy_file_get(
    State(state): State<AppState>,
    Path(path): Path<String>,
    Query(query): Query<LegacyFileQuery>,
    headers: HeaderMap,
) -> Response {
    let (api_path, key) = match local_path_from_capture(&path) {
        Ok(value) => value,
        Err(error) => return http_app_error(error),
    };
    let account = optional_legacy_account(&state, &headers, query.token.as_deref()).await;

    if key.as_str().starts_with("temp/") && account.is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Unauthorized" })),
        )
            .into_response();
    }
    if key.as_str().ends_with(".bko") {
        let is_superadmin = match account.as_ref() {
            Some((_, role)) => role == "superadmin",
            None => false,
        };
        if !is_superadmin {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Only superadmin can access" })),
            )
                .into_response();
        }
    }

    let result = state
        .attachments
        .legacy_content(&api_path, &key, account.as_ref().map(|(id, _)| *id), None)
        .await;

    let (attachment, object) = match result {
        Ok(value) => value,
        Err(AppError::NotFound(_)) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "message": "File not found" })),
            )
                .into_response();
        }
        Err(error) => return http_app_error(error),
    };

    let total_size = object.metadata.size;
    let actual_range = if total_size > LEGACY_STREAM_THRESHOLD_BYTES {
        match parse_range_header(headers.get(header::RANGE), total_size) {
            Ok(value) => value,
            Err(()) => return range_not_satisfiable(),
        }
    } else {
        None
    };
    let object = if let Some(range) = actual_range {
        match state
            .attachments
            .legacy_content(
                &api_path,
                &key,
                account.as_ref().map(|(id, _)| *id),
                Some(range),
            )
            .await
        {
            Ok((_, object)) => object,
            Err(error) => return http_app_error(error),
        }
    } else {
        object
    };

    let response_size = actual_range
        .map(|range| range.end_inclusive - range.start + 1)
        .unwrap_or(total_size);
    let mut response = Response::new(Body::from_stream(object.body));
    *response.status_mut() = if actual_range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };

    let content_type = attachment
        .as_ref()
        .map(|attachment| attachment.attachment_type.as_str())
        .filter(|content_type| !content_type.is_empty())
        .unwrap_or("application/octet-stream");
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&response_size.to_string()) {
        response.headers_mut().insert(header::CONTENT_LENGTH, value);
    }
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Authorization"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox"),
    );

    let etag = legacy_etag(object.metadata.modified_at_millis, total_size);
    if let Ok(value) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    let name = attachment
        .as_ref()
        .map(|attachment| attachment.name.as_str())
        .unwrap_or_else(|| key.as_str().rsplit('/').next().unwrap_or("file"));
    let force_download = query.download.as_deref() == Some("true")
        || crate::resources::is_active_content(name, content_type);
    if force_download {
        response.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            crate::resources::safe_content_disposition(name, content_type, true),
        );
    }
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        == Some(etag.as_str())
        && actual_range.is_none()
    {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        *response.body_mut() = Body::empty();
        response.headers_mut().remove(header::CONTENT_LENGTH);
        return response;
    }
    if let Some(range) = actual_range
        && let Ok(value) = HeaderValue::from_str(&format!(
            "bytes {}-{}/{}",
            range.start, range.end_inclusive, total_size
        ))
    {
        response.headers_mut().insert(header::CONTENT_RANGE, value);
    }
    let _ = query.thumbnail;
    response
}

async fn legacy_file_upload(
    State(state): State<AppState>,
    Query(query): Query<TrpcQuery>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };

    let mut filename = None;
    let mut content_type = None;
    let mut bytes = Vec::new();
    let mut metadata = serde_json::Map::new();

    loop {
        let field = match multipart.next_field().await {
            Ok(field) => field,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": error.to_string() })),
                )
                    .into_response();
            }
        };
        let Some(field) = field else {
            break;
        };
        let name = field.name().unwrap_or("").to_owned();
        if name == "file" {
            filename = field.file_name().map(str::to_owned);
            content_type = field.content_type().map(str::to_owned);
            let limit = state.attachments.max_upload_bytes();
            let mut field = field;
            loop {
                let chunk = match field.chunk().await {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": error.to_string() })),
                        )
                            .into_response();
                    }
                };
                let Some(chunk) = chunk else {
                    break;
                };
                let next_size = match u64::try_from(bytes.len())
                    .ok()
                    .and_then(|size| size.checked_add(u64::try_from(chunk.len()).ok()?))
                {
                    Some(size) => size,
                    None => {
                        return http_app_error(AppError::InvalidInput(
                            "file is too large".to_owned(),
                        ));
                    }
                };
                if let Some(limit) = limit
                    && next_size > limit
                {
                    return http_app_error(AppError::InvalidInput(format!(
                        "storage object exceeds configured {limit} byte limit"
                    )));
                }
                bytes.extend_from_slice(&chunk);
            }
        } else if let Ok(value) = field.text().await {
            match name.as_str() {
                "isUserVoiceRecording" if value == "true" => {
                    metadata.insert("isUserVoiceRecording".to_owned(), json!(true));
                }
                "audioDuration" => {
                    metadata.insert("audioDuration".to_owned(), json!(value));
                }
                "audioDurationSeconds" => {
                    if let Ok(seconds) = value.parse::<i64>() {
                        metadata.insert("audioDurationSeconds".to_owned(), json!(seconds));
                    }
                }
                _ => {}
            }
        }
    }

    let Some(filename) = filename else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No files received." })),
        )
            .into_response();
    };
    let size = match u64::try_from(bytes.len()) {
        Ok(size) => size,
        Err(_) => return http_app_error(AppError::InvalidInput("file is too large".to_owned())),
    };
    let stream = futures_util::stream::once(async move { Ok(bytes.into()) });
    match state
        .attachments
        .upload(
            account_id,
            &AttachmentUpload {
                name: filename,
                attachment_type: content_type
                    .unwrap_or_else(|| "application/octet-stream".to_owned()),
                note_id: None,
                expected_size: Some(size),
                metadata: (!metadata.is_empty()).then_some(Value::Object(metadata)),
            },
            Box::pin(stream) as StorageStream,
        )
        .await
    {
        Ok(attachment) => Json(json!({
            "Message": "Success",
            "status": 200,
            "filePath": attachment.path,
            "fileName": attachment.name,
            "type": attachment.attachment_type,
            "size": size
        }))
        .into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn legacy_file_delete(
    State(state): State<AppState>,
    Query(query): Query<TrpcQuery>,
    headers: HeaderMap,
    Json(request): Json<LegacyFileDeleteInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    match parse_api_path(&request.attachment_path) {
        Ok(LegacyStoragePath::Local(_)) => {}
        Ok(LegacyStoragePath::S3(_)) => {
            return http_app_error(AppError::InvalidInput(
                "S3 storage is not supported by the P4 local-storage runtime".to_owned(),
            ));
        }
        Err(error) => return http_app_error(error),
    }
    match state
        .attachments
        .delete_by_path(account_id, &request.attachment_path)
        .await
    {
        Ok(()) => Json(json!({ "Message": "Success", "status": 200 })).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn optional_legacy_account(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Option<(i64, String)> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    for token in legacy_token_candidates(authorization, query_token) {
        if let Ok(account) = state.auth.authenticate_token(&token).await {
            return Some((account.id, account.role));
        }
    }
    None
}

pub(crate) fn parse_range_header(
    value: Option<&HeaderValue>,
    total_size: u64,
) -> Result<Option<StorageRange>, ()> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| ())?
        .strip_prefix("bytes=")
        .ok_or(())?;
    let (start, end) = value.split_once('-').ok_or(())?;
    if start.is_empty() {
        return Err(());
    }
    let start = start.parse::<u64>().map_err(|_| ())?;
    if total_size == 0 || start >= total_size {
        return Err(());
    }
    let end = if end.is_empty() {
        total_size - 1
    } else {
        end.parse::<u64>().map_err(|_| ())?.min(total_size - 1)
    };
    if end < start {
        return Err(());
    }
    Ok(Some(StorageRange {
        start,
        end_inclusive: end,
    }))
}

fn range_not_satisfiable() -> Response {
    (
        StatusCode::RANGE_NOT_SATISFIABLE,
        Json(json!({ "error": "Invalid range" })),
    )
        .into_response()
}

fn legacy_etag(modified_at_millis: Option<i64>, size: u64) -> String {
    let content = format!("{}-{size}", modified_at_millis.unwrap_or_default());
    format!("\"{}\"", hex::encode(Sha256::digest(content.as_bytes())))
}

async fn http_note_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyNoteListInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    let query = match request.into_core(NoteTimeOrder::UpdatedAt) {
        Ok(query) => query,
        Err(error) => return http_app_error(AppError::InvalidInput(error.to_string())),
    };
    let notes = match state.notes.list(account_id, &query).await {
        Ok(notes) => notes,
        Err(error) => return http_app_error(error),
    };
    match superjson_notes_with_relations(&state, account_id, notes).await {
        Ok(value) => Json(value.json).into_response(),
        Err(FacadeError::App(error)) => http_app_error(error),
        Err(error) => http_app_error(AppError::Internal(format!(
            "legacy note list serialization failed: {error:?}"
        ))),
    }
}

async fn http_note_share(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyShareNoteInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    let (note_id, request) = match request.into_core() {
        Ok(request) => request,
        Err(error) => return http_app_error(AppError::InvalidInput(error.to_string())),
    };
    match state.shares.share_note(account_id, note_id, &request).await {
        Ok(note) => Json(superjson_note(note, false).json).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_public_note_list(
    State(state): State<AppState>,
    Json(request): Json<LegacyPublicShareListInput>,
) -> Response {
    match state.shares.public_list(&request.into()).await {
        Ok(notes) => Json(superjson_public_share_list(notes).json).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_public_note_detail(
    State(state): State<AppState>,
    Json(request): Json<LegacyPublicShareDetailInput>,
) -> Response {
    match state
        .shares
        .public_detail(&request.share_encrypted_url, request.password.as_deref())
        .await
    {
        Ok(detail) => Json(superjson_public_share_detail(detail).json).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_authenticated_account_id(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<i64, AppError> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    authenticate_legacy(state, authorization, query_token).await
}

async fn http_tags_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    match state.tags.list(account_id).await {
        Ok(tags) => Json(
            tags.into_iter()
                .map(legacy_tag_http_json)
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_tags_batch_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyTagBatchUpdateInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    match state
        .tags
        .batch_add_to_notes(account_id, &request.ids, &request.tag)
        .await
    {
        Ok(()) => Json(json!(true)).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_tags_update_name(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyTagRenameInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    match state
        .tags
        .rename_in_notes(account_id, request.id, &request.old_name, &request.new_name)
        .await
    {
        Ok(()) => Json(json!(true)).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_tags_update_icon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyTagIconInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    match state
        .tags
        .update_icon(account_id, request.id, &request.icon)
        .await
    {
        Ok(tag) => Json(legacy_tag_http_json(tag)).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_tags_delete_only(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyTagIdInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    match state.tags.delete_only_tag(account_id, request.id).await {
        Ok(()) => Json(json!(true)).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_tags_delete_with_notes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyTagIdInput>,
) -> Response {
    let account_id =
        match http_authenticated_account_id(&state, &headers, query.token.as_deref()).await {
            Ok(id) => id,
            Err(error) => return http_app_error(error),
        };
    match state
        .tags
        .delete_tag_with_notes(account_id, request.id)
        .await
    {
        Ok(()) => Json(json!(true)).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_comment_account_id(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Option<i64> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    authenticate_legacy(state, authorization, query_token)
        .await
        .ok()
}

async fn http_comment_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyCommentCreateInput>,
) -> Response {
    let account_id = http_comment_account_id(&state, &headers, query.token.as_deref()).await;
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let guest_ip = headers
        .get("x-forwarded-for")
        .or_else(|| headers.get("x-real-ip"))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);

    match state
        .comments
        .create(
            account_id,
            &blinko_core::domain::comment::NewComment {
                content: request.content,
                note_id: request.note_id,
                parent_id: request.parent_id,
                guest_name: request.guest_name,
                guest_ip,
                guest_ua: user_agent,
            },
        )
        .await
    {
        Ok(()) => Json(json!(true)).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_comment_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyCommentListInput>,
) -> Response {
    let account_id = http_comment_account_id(&state, &headers, query.token.as_deref()).await;
    let ascending = match request.order_by.as_str() {
        "asc" => true,
        "desc" => false,
        _ => return http_app_error(AppError::InvalidInput("invalid orderBy".to_owned())),
    };

    match state
        .comments
        .list(
            account_id,
            request.note_id,
            request.page,
            request.size,
            ascending,
        )
        .await
    {
        Ok(comments) => Json(superjson_comment_list(comments).json).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_comment_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyCommentDeleteInput>,
) -> Response {
    let Some(account_id) = http_comment_account_id(&state, &headers, query.token.as_deref()).await
    else {
        return http_app_error(AppError::Unauthorized("Unauthorized".to_owned()));
    };

    match state.comments.delete(account_id, request.id).await {
        Ok(success) => Json(json!({ "success": success })).into_response(),
        Err(error) => http_app_error(error),
    }
}

async fn http_comment_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TrpcQuery>,
    Json(request): Json<LegacyCommentUpdateInput>,
) -> Response {
    let Some(account_id) = http_comment_account_id(&state, &headers, query.token.as_deref()).await
    else {
        return http_app_error(AppError::Unauthorized("Unauthorized".to_owned()));
    };

    match state
        .comments
        .update(account_id, request.id, &request.content)
        .await
    {
        Ok(comment) => Json(superjson_comment(comment).json).into_response(),
        Err(error) => http_app_error(error),
    }
}

fn http_app_error(error: AppError) -> Response {
    let status = match error {
        AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
        AppError::Forbidden(_) => StatusCode::FORBIDDEN,
        AppError::InvalidInput(_) => StatusCode::BAD_REQUEST,
        AppError::Conflict(_) => StatusCode::CONFLICT,
        AppError::NotFound(_) => StatusCode::NOT_FOUND,
        AppError::Configuration(_) | AppError::Unavailable { .. } | AppError::Internal(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    (status, Json(json!({ "error": error.to_string() }))).into_response()
}

#[derive(Debug)]
enum FacadeError {
    App(AppError),
    BadRequest(String),
    Compat(LegacyApiError),
    ProcedureNotFound,
}

fn map_trpc_error(path: &str, error: FacadeError) -> (StatusCode, &'static str, i32, String) {
    match error {
        FacadeError::ProcedureNotFound => (
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            -32004,
            format!("No procedure found on path \"{path}\""),
        ),
        FacadeError::BadRequest(message) => {
            (StatusCode::BAD_REQUEST, "BAD_REQUEST", -32600, message)
        }
        FacadeError::Compat(LegacyApiError::Invalid(message)) => (
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
            -32600,
            message.to_owned(),
        ),
        FacadeError::Compat(LegacyApiError::Unsupported(option)) => (
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
            -32600,
            format!("unsupported legacy note option in current phase: {option}"),
        ),
        FacadeError::App(AppError::InvalidInput(message)) => {
            (StatusCode::BAD_REQUEST, "BAD_REQUEST", -32600, message)
        }
        FacadeError::App(AppError::Unauthorized(_)) => (
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            -32001,
            "Unauthorized".to_owned(),
        ),
        FacadeError::App(error @ (AppError::NotFound(_) | AppError::Forbidden(_)))
            if path == "notes.upsert" =>
        {
            let mapped = legacy_note_upsert_error(&error);
            (
                StatusCode::from_u16(mapped.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                "INTERNAL_SERVER_ERROR",
                -32603,
                mapped.error,
            )
        }
        FacadeError::App(AppError::NotFound(message)) => {
            (StatusCode::NOT_FOUND, "NOT_FOUND", -32004, message)
        }
        FacadeError::App(AppError::Forbidden(message)) => {
            (StatusCode::FORBIDDEN, "FORBIDDEN", -32003, message)
        }
        FacadeError::App(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL_SERVER_ERROR",
            -32603,
            error.to_string(),
        ),
    }
}

fn parse_inputs(body: &Value, count: usize, is_batch: bool) -> Result<Vec<Value>, String> {
    if !is_batch {
        return Ok(vec![superjson_input(body)?]);
    }

    let object = body
        .as_object()
        .ok_or_else(|| "batch tRPC body must be an object".to_owned())?;
    (0..count)
        .map(|index| {
            let key = index.to_string();
            object
                .get(&key)
                .ok_or_else(|| format!("missing batch input {index}"))
                .and_then(superjson_input)
        })
        .collect()
}

fn superjson_input(value: &Value) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "tRPC input must be a SuperJSON object".to_owned())?;
    Ok(object.get("json").cloned().unwrap_or(Value::Null))
}

#[derive(Debug)]
struct SuperJsonValue {
    json: Value,
    date_paths: Vec<String>,
}

impl SuperJsonValue {
    fn plain(json: Value) -> Self {
        Self {
            json,
            date_paths: Vec::new(),
        }
    }

    fn wire(self) -> Value {
        if self.date_paths.is_empty() {
            json!({ "json": self.json })
        } else {
            let mut values = Map::new();
            for path in self.date_paths {
                values.insert(path, json!(["Date"]));
            }
            json!({
                "json": self.json,
                "meta": {
                    "values": Value::Object(values)
                }
            })
        }
    }
}

fn trpc_success(value: SuperJsonValue) -> Value {
    json!({
        "result": {
            "data": value.wire()
        }
    })
}

fn trpc_error(path: &str, code: &str, http_status: u16, numeric_code: i32, message: &str) -> Value {
    json!({
        "error": {
            "json": {
                "message": message,
                "code": numeric_code,
                "data": {
                    "code": code,
                    "httpStatus": http_status,
                    "path": path
                }
            }
        }
    })
}

fn trpc_http_error(status: StatusCode, error: Value, is_batch: bool) -> Response {
    let body = if is_batch {
        Value::Array(vec![error])
    } else {
        error
    };
    (status, Json(body)).into_response()
}

fn native_login_response(result: LoginResult) -> LoginResponse {
    LoginResponse {
        user: auth_user(result.account),
        token: result.token,
        requires_two_factor: false,
        challenge: None,
        expires_at_millis: None,
    }
}

fn auth_user(account: blinko_core::domain::account::Account) -> AuthUser {
    AuthUser {
        id: account.id,
        name: account.name,
        role: account.role,
        nickname: account.nickname,
        image: account.image,
    }
}

fn legacy_http_error(error: LegacyHttpError) -> Response {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({ "error": error.error }))).into_response()
}

fn superjson_comment_list(list: blinko_core::domain::comment::CommentList) -> SuperJsonValue {
    let mut date_paths = Vec::new();
    let items: Vec<Value> = list
        .items
        .into_iter()
        .enumerate()
        .map(|(index, comment)| {
            let (value, paths) = legacy_comment_json(comment);
            date_paths.extend(
                paths
                    .into_iter()
                    .map(|path| format!("items.{index}.{path}")),
            );
            value
        })
        .collect();
    SuperJsonValue {
        json: json!({ "total": list.total, "items": items }),
        date_paths,
    }
}

fn superjson_comment(comment: blinko_core::domain::comment::Comment) -> SuperJsonValue {
    let (json, date_paths) = legacy_comment_json(comment);
    SuperJsonValue { json, date_paths }
}

fn legacy_comment_json(comment: blinko_core::domain::comment::Comment) -> (Value, Vec<String>) {
    let mut date_paths = vec!["createdAt".to_owned(), "updatedAt".to_owned()];
    let replies: Vec<Value> = comment
        .replies
        .into_iter()
        .enumerate()
        .map(|(index, reply)| {
            let (value, paths) = legacy_comment_json(reply);
            date_paths.extend(
                paths
                    .into_iter()
                    .map(|path| format!("replies.{index}.{path}")),
            );
            value
        })
        .collect();
    let account = comment.account.map(|account| {
        json!({
            "id": account.id,
            "name": account.name,
            "nickname": account.nickname,
            "image": account.image
        })
    });
    (
        json!({
            "id": comment.id,
            "content": comment.content,
            "accountId": comment.account_id,
            "guestName": comment.guest_name,
            "guestIP": comment.guest_ip,
            "guestUA": comment.guest_ua,
            "noteId": comment.note_id,
            "parentId": comment.parent_id,
            "createdAt": format_iso8601_millis(comment.created_at_millis),
            "updatedAt": format_iso8601_millis(comment.updated_at_millis),
            "account": account,
            "replies": replies
        }),
        date_paths,
    )
}

fn superjson_public_share_list(notes: Vec<PublicSharedNote>) -> SuperJsonValue {
    let mut date_paths = Vec::new();
    let json = notes
        .into_iter()
        .enumerate()
        .map(|(index, note)| {
            let (value, paths) = legacy_public_shared_note_json(note, true, false);
            date_paths.extend(paths.into_iter().map(|path| format!("{index}.{path}")));
            value
        })
        .collect();
    SuperJsonValue {
        json: Value::Array(json),
        date_paths,
    }
}

fn superjson_public_share_detail(detail: PublicShareDetail) -> SuperJsonValue {
    let mut date_paths = Vec::new();
    let data = detail.data.map(|note| {
        let (value, paths) = legacy_public_shared_note_json(note, false, true);
        date_paths.extend(paths.into_iter().map(|path| format!("data.{path}")));
        value
    });
    let error = match detail.error {
        Some(PublicShareDetailError::Expired) => json!("expired"),
        None => Value::Null,
    };
    SuperJsonValue {
        json: json!({
            "hasPassword": detail.has_password,
            "data": data,
            "error": error
        }),
        date_paths,
    }
}

fn legacy_public_shared_note_json(
    shared: PublicSharedNote,
    include_tags: bool,
    include_references: bool,
) -> (Value, Vec<String>) {
    let (mut value, mut date_paths) = if include_references {
        legacy_note_json_with_references(shared.note, shared.references)
    } else {
        legacy_note_json(shared.note, false)
    };
    let object = value.as_object_mut().expect("legacy public note object");
    object.insert(
        "account".to_owned(),
        shared.owner.map_or(Value::Null, |owner| {
            json!({
                "id": owner.id,
                "name": owner.name,
                "nickname": owner.nickname,
                "image": owner.image
            })
        }),
    );
    let attachments = shared
        .attachments
        .into_iter()
        .enumerate()
        .map(|(index, attachment)| {
            date_paths.push(format!("attachments.{index}.createdAt"));
            date_paths.push(format!("attachments.{index}.updatedAt"));
            legacy_share_attachment_json(attachment)
        })
        .collect();
    object.insert("attachments".to_owned(), Value::Array(attachments));
    if include_tags {
        let tags = shared
            .tags
            .into_iter()
            .enumerate()
            .map(|(index, relation)| {
                date_paths.push(format!("tags.{index}.tag.createdAt"));
                date_paths.push(format!("tags.{index}.tag.updatedAt"));
                legacy_share_tag_relation_json(relation)
            })
            .collect();
        object.insert("tags".to_owned(), Value::Array(tags));
        object.insert(
            "_count".to_owned(),
            json!({ "comments": shared.comment_count }),
        );
    } else {
        object.insert(
            "_count".to_owned(),
            json!({
                "comments": shared.comment_count,
                "histories": shared.history_count
            }),
        );
    }
    (value, date_paths)
}

fn legacy_share_attachment_json(attachment: ShareAttachment) -> Value {
    json!({
        "id": attachment.id,
        "isShare": attachment.is_share,
        "sharePassword": attachment.share_password,
        "name": attachment.name,
        "path": attachment.path,
        "size": attachment.size,
        "type": attachment.attachment_type,
        "noteId": attachment.note_id,
        "accountId": attachment.account_id,
        "sortOrder": attachment.sort_order,
        "createdAt": format_iso8601_millis(attachment.created_at_millis),
        "updatedAt": format_iso8601_millis(attachment.updated_at_millis),
        "perfixPath": attachment.prefix_path,
        "depth": attachment.depth,
        "metadata": attachment.metadata
    })
}

fn legacy_share_tag_relation_json(relation: ShareTagRelation) -> Value {
    let tag = relation.tag;
    json!({
        "id": relation.id,
        "noteId": relation.note_id,
        "tagId": relation.tag_id,
        "tag": {
            "id": tag.id,
            "name": tag.name,
            "icon": tag.icon,
            "parent": tag.parent,
            "sortOrder": tag.sort_order,
            "createdAt": format_iso8601_millis(tag.created_at_millis),
            "updatedAt": format_iso8601_millis(tag.updated_at_millis)
        }
    })
}

fn superjson_attachment(attachment: blinko_core::domain::attachment::Attachment) -> SuperJsonValue {
    let item = AttachmentBrowserItem::from(attachment);
    let (json, date_paths) = legacy_attachment_browser_json(item);
    SuperJsonValue { json, date_paths }
}

fn superjson_attachment_browser(items: Vec<AttachmentBrowserItem>) -> SuperJsonValue {
    let mut date_paths = Vec::new();
    let json = items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let (value, paths) = legacy_attachment_browser_json(item);
            date_paths.extend(paths.into_iter().map(|path| format!("{index}.{path}")));
            value
        })
        .collect();
    SuperJsonValue {
        json: Value::Array(json),
        date_paths,
    }
}

fn legacy_attachment_browser_json(item: AttachmentBrowserItem) -> (Value, Vec<String>) {
    let mut paths = Vec::new();
    let created_at = item.created_at_millis.map(|value| {
        paths.push("createdAt".to_owned());
        format_iso8601_millis(value)
    });
    let updated_at = item.updated_at_millis.map(|value| {
        paths.push("updatedAt".to_owned());
        format_iso8601_millis(value)
    });
    (
        json!({
            "id": item.id,
            "path": item.path,
            "name": item.name,
            "size": item.size,
            "type": item.attachment_type,
            "isShare": item.is_share,
            "sharePassword": item.share_password,
            "noteId": item.note_id,
            "sortOrder": item.sort_order,
            "createdAt": created_at,
            "updatedAt": updated_at,
            "isFolder": item.is_folder,
            "folderName": item.folder_name
        }),
        paths,
    )
}

fn superjson_tags(tags: Vec<Tag>) -> SuperJsonValue {
    let mut date_paths = Vec::new();
    let json = tags
        .into_iter()
        .enumerate()
        .map(|(index, tag)| {
            let (value, paths) = legacy_tag_json(tag);
            date_paths.extend(paths.into_iter().map(|path| format!("{index}.{path}")));
            value
        })
        .collect();

    SuperJsonValue {
        json: Value::Array(json),
        date_paths,
    }
}

fn superjson_tag(tag: Tag) -> SuperJsonValue {
    let (json, date_paths) = legacy_tag_json(tag);
    SuperJsonValue { json, date_paths }
}

fn legacy_tag_http_json(tag: Tag) -> Value {
    legacy_tag_json(tag).0
}

fn legacy_tag_json(tag: Tag) -> (Value, Vec<String>) {
    (
        json!({
            "id": tag.id,
            "name": tag.name,
            "icon": tag.icon,
            "parent": tag.parent,
            "sortOrder": tag.sort_order,
            "createdAt": format_iso8601_millis(tag.created_at_millis),
            "updatedAt": format_iso8601_millis(tag.updated_at_millis)
        }),
        vec!["createdAt".to_owned(), "updatedAt".to_owned()],
    )
}

async fn superjson_notes_with_relations(
    state: &AppState,
    account_id: i64,
    notes: Vec<Note>,
) -> Result<SuperJsonValue, FacadeError> {
    let mut date_paths = Vec::new();
    let mut values = Vec::with_capacity(notes.len());
    for (index, note) in notes.into_iter().enumerate() {
        let relations = state
            .references
            .relations(account_id, note.id)
            .await
            .map_err(FacadeError::App)?;
        let attachments = state
            .attachments
            .list_for_note(account_id, note.id)
            .await
            .map_err(FacadeError::App)?;
        let comment_count = state
            .comments
            .count(account_id, note.id)
            .await
            .map_err(FacadeError::App)?;
        let (mut value, mut paths) = legacy_note_json_with_references(note, relations);
        value["_count"]["comments"] = json!(comment_count);
        insert_legacy_attachments(&mut value, &mut paths, attachments);
        date_paths.extend(paths.into_iter().map(|path| format!("{index}.{path}")));
        values.push(value);
    }
    Ok(SuperJsonValue {
        json: Value::Array(values),
        date_paths,
    })
}

async fn superjson_note_with_relations(
    state: &AppState,
    account_id: i64,
    note: Note,
) -> Result<SuperJsonValue, FacadeError> {
    let relations = state
        .references
        .relations(account_id, note.id)
        .await
        .map_err(FacadeError::App)?;
    let attachments = state
        .attachments
        .list_for_note(account_id, note.id)
        .await
        .map_err(FacadeError::App)?;
    let comment_count = state
        .comments
        .count(account_id, note.id)
        .await
        .map_err(FacadeError::App)?;
    let (mut json, mut date_paths) = legacy_note_json_with_references(note, relations);
    json["_count"]["comments"] = json!(comment_count);
    insert_legacy_attachments(&mut json, &mut date_paths, attachments);
    Ok(SuperJsonValue { json, date_paths })
}

fn superjson_note(note: Note, with_relations: bool) -> SuperJsonValue {
    let (json, date_paths) = legacy_note_json(note, with_relations);
    SuperJsonValue { json, date_paths }
}

fn legacy_note_json_with_references(
    note: Note,
    relations: blinko_core::domain::reference::NoteReferenceRelations,
) -> (Value, Vec<String>) {
    let (mut value, mut date_paths) = legacy_note_json(note, true);
    let object = value.as_object_mut().expect("legacy note object");

    let references: Vec<Value> = relations
        .references
        .into_iter()
        .enumerate()
        .map(|(index, reference)| {
            date_paths.push(format!("references.{index}.toNote.createdAt"));
            date_paths.push(format!("references.{index}.toNote.updatedAt"));
            json!({
                "toNoteId": reference.note_id,
                "toNote": {
                    "content": reference.content,
                    "createdAt": format_iso8601_millis(reference.created_at_millis),
                    "updatedAt": format_iso8601_millis(reference.updated_at_millis)
                }
            })
        })
        .collect();
    let referenced_by: Vec<Value> = relations
        .referenced_by
        .into_iter()
        .enumerate()
        .map(|(index, reference)| {
            date_paths.push(format!("referencedBy.{index}.fromNote.createdAt"));
            date_paths.push(format!("referencedBy.{index}.fromNote.updatedAt"));
            json!({
                "fromNoteId": reference.note_id,
                "fromNote": {
                    "content": reference.content,
                    "createdAt": format_iso8601_millis(reference.created_at_millis),
                    "updatedAt": format_iso8601_millis(reference.updated_at_millis)
                }
            })
        })
        .collect();

    object.insert("references".to_owned(), Value::Array(references));
    object.insert("referencedBy".to_owned(), Value::Array(referenced_by));
    (value, date_paths)
}

fn insert_legacy_attachments(
    value: &mut Value,
    date_paths: &mut Vec<String>,
    attachments: Vec<blinko_core::domain::attachment::Attachment>,
) {
    let object = value.as_object_mut().expect("legacy note object");
    let values = attachments
        .into_iter()
        .enumerate()
        .map(|(index, attachment)| {
            date_paths.push(format!("attachments.{index}.createdAt"));
            date_paths.push(format!("attachments.{index}.updatedAt"));
            json!({
                "id": attachment.id,
                "isShare": attachment.is_share,
                "sharePassword": attachment.share_password,
                "name": attachment.name,
                "path": attachment.path,
                "size": attachment.size,
                "type": attachment.attachment_type,
                "noteId": attachment.note_id,
                "accountId": attachment.account_id,
                "sortOrder": attachment.sort_order,
                "createdAt": format_iso8601_millis(attachment.created_at_millis),
                "updatedAt": format_iso8601_millis(attachment.updated_at_millis),
                "perfixPath": attachment.prefix_path,
                "depth": attachment.depth,
                "metadata": attachment.metadata
            })
        })
        .collect();
    object.insert("attachments".to_owned(), Value::Array(values));
}

fn legacy_note_json(note: Note, with_relations: bool) -> (Value, Vec<String>) {
    let mut object = Map::new();
    object.insert("id".to_owned(), json!(note.id));
    object.insert("type".to_owned(), json!(note.note_type));
    object.insert("content".to_owned(), json!(note.content));
    object.insert("isArchived".to_owned(), json!(note.is_archived));
    object.insert("isRecycle".to_owned(), json!(note.is_recycle));
    object.insert("isShare".to_owned(), json!(note.is_share));
    object.insert("isTop".to_owned(), json!(note.is_top));
    object.insert("isReviewed".to_owned(), json!(note.is_reviewed));
    object.insert("sharePassword".to_owned(), json!(note.share_password));
    object.insert(
        "shareEncryptedUrl".to_owned(),
        json!(note.share_encrypted_url),
    );
    object.insert("shareMaxView".to_owned(), json!(note.share_max_view));
    object.insert("shareViewCount".to_owned(), json!(note.share_view_count));
    object.insert("metadata".to_owned(), note.metadata.unwrap_or(Value::Null));
    object.insert("sortOrder".to_owned(), json!(note.sort_order));
    object.insert("accountId".to_owned(), json!(note.account_id));
    object.insert(
        "createdAt".to_owned(),
        json!(format_iso8601_millis(note.created_at_millis)),
    );
    object.insert(
        "updatedAt".to_owned(),
        json!(format_iso8601_millis(note.updated_at_millis)),
    );

    let mut date_paths = vec!["createdAt".to_owned(), "updatedAt".to_owned()];
    if let Some(expiry) = note.share_expiry_millis {
        object.insert(
            "shareExpiryDate".to_owned(),
            json!(format_iso8601_millis(expiry)),
        );
        date_paths.push("shareExpiryDate".to_owned());
    } else {
        object.insert("shareExpiryDate".to_owned(), Value::Null);
    }

    if with_relations {
        object.insert("attachments".to_owned(), json!([]));
        object.insert("tags".to_owned(), json!([]));
        object.insert("references".to_owned(), json!([]));
        object.insert("referencedBy".to_owned(), json!([]));
        object.insert("comments".to_owned(), json!([]));
        object.insert(
            "_count".to_owned(),
            json!({
                "comments": 0,
                "histories": 0
            }),
        );
    }

    (Value::Object(object), date_paths)
}

fn format_iso8601_millis(timestamp_ms: i64) -> String {
    const MILLIS_PER_DAY: i64 = 86_400_000;
    let days = timestamp_ms.div_euclid(MILLIS_PER_DAY);
    let day_millis = timestamp_ms.rem_euclid(MILLIS_PER_DAY);

    let (year, month, day) = civil_from_days(days);
    let hour = day_millis / 3_600_000;
    let minute = (day_millis % 3_600_000) / 60_000;
    let second = (day_millis % 60_000) / 1_000;
    let millis = day_millis % 1_000;

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batched_superjson_inputs() {
        let body = json!({
            "0": {"json": {"page": 1}},
            "1": {"json": {"id": 42}}
        });
        assert_eq!(
            parse_inputs(&body, 2, true).expect("batch"),
            vec![json!({"page": 1}), json!({"id": 42})]
        );
    }

    #[test]
    fn serializes_epoch_as_superjson_date() {
        assert_eq!(format_iso8601_millis(0), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn serializes_modern_timestamp_as_superjson_date() {
        assert_eq!(
            format_iso8601_millis(1_704_067_200_123),
            "2024-01-01T00:00:00.123Z"
        );
    }
}
