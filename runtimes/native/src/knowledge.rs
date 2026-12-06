use crate::{
    ApiError, AppState, RequestContext, attachment_response, authenticated_account_id,
    note_list_query, note_response,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use blinko_contract::{api::NoteListRequest, knowledge::*};
use blinko_core::domain::{
    attachment::AttachmentBrowserQuery,
    comment::{Comment, NewComment},
    note::Note,
    share::ShareNoteRequest,
    tag::Tag,
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/notes/cards", get(cards))
        .route("/api/v2/notes/{note_id}/detail", get(detail))
        .route(
            "/api/v2/notes/{note_id}/comments",
            get(comments).post(create_comment),
        )
        .route("/api/v2/notes/{note_id}/share", post(share))
        .route("/api/v2/shares/detail", post(public_detail))
        .route("/api/v2/resources/browser", get(resources))
        .route("/api/v2/tags", get(tags))
        .route(
            "/api/v2/comments/{id}",
            axum::routing::delete(delete_comment).patch(update_comment),
        )
        .route("/api/v2/tags/{tag_id}", axum::routing::delete(delete_tag))
        .route(
            "/api/v2/tags/{tag_id}/notes",
            axum::routing::delete(delete_tag_notes),
        )
        .route("/api/v2/tags/{tag_id}/full-name", get(full_name))
        .route("/api/v2/tags/{tag_id}/icon", axum::routing::put(icon))
        .route("/api/v2/tags/{tag_id}/order", axum::routing::put(order))
        .route("/api/v2/tags/{tag_id}/name", axum::routing::put(rename))
}
pub(crate) async fn project(
    state: &AppState,
    owner: i64,
    note: Note,
) -> Result<NoteDetailResponse, ApiError> {
    let actor = owner;
    let owner = crate::note_products::service(state)?
        .access(actor, note.id, false)
        .await?;
    let history_count = crate::note_products::service(state)?
        .history(actor, note.id, 1, 1)
        .await?
        .total;
    let mut references = state.references.relations(owner, note.id).await?;
    if actor != owner {
        let mut outgoing = vec![];
        for r in references.references {
            match crate::note_products::service(state)?
                .access(actor, r.note_id, false)
                .await
            {
                Ok(_) => outgoing.push(r),
                Err(blinko_core::AppError::NotFound(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        references.references = outgoing;
        let mut incoming = vec![];
        for r in references.referenced_by {
            match crate::note_products::service(state)?
                .access(actor, r.note_id, false)
                .await
            {
                Ok(_) => incoming.push(r),
                Err(blinko_core::AppError::NotFound(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        references.referenced_by = incoming;
    }
    let products = crate::note_products::service(state)?;
    let ids = products.tag_ids(actor, note.id).await?;
    let tags = state
        .tags
        .list(owner)
        .await?
        .into_iter()
        .filter(|t| ids.contains(&t.id))
        .map(tag_response)
        .collect();
    let can_edit = match products.access(actor, note.id, true).await {
        Ok(_) => true,
        Err(blinko_core::AppError::NotFound(_)) => false,
        Err(e) => return Err(e.into()),
    };
    let is_internal_shared = actor != owner || !products.shares(owner, note.id).await?.is_empty();
    let attachments = state.attachments.list_for_note(owner, note.id).await?;
    let comment_count = state.comments.count(owner, note.id).await?;
    Ok(NoteDetailResponse {
        note: {
            let mut dto = note_response(note);
            if actor != owner {
                dto.share_password.clear();
            }
            dto
        },
        attachments: attachments.into_iter().map(attachment_response).collect(),
        references: references
            .references
            .into_iter()
            .map(|r| ReferenceResponse {
                note_id: r.note_id,
                content: r.content,
            })
            .collect(),
        referenced_by: references
            .referenced_by
            .into_iter()
            .map(|r| ReferenceResponse {
                note_id: r.note_id,
                content: r.content,
            })
            .collect(),
        comment_count,
        history_count,
        tags,
        can_edit,
        is_internal_shared,
    })
}
async fn cards(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Query(request): Query<NoteListRequest>,
) -> Result<Json<NoteCardsResponse>, ApiError> {
    let owner = authenticated_account_id(&ctx)?;
    let query = note_list_query(&request)?;
    let mut items = Vec::new();
    for note in state.notes.list(owner, &query).await? {
        items.push(project(&state, owner, note).await?);
    }
    Ok(Json(NoteCardsResponse {
        items,
        page: query.normalized_page(),
        size: query.normalized_size(),
    }))
}
async fn detail(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<NoteDetailResponse>, ApiError> {
    let owner = authenticated_account_id(&ctx)?;
    let note = state.notes.detail(owner, id).await?;
    Ok(Json(project(&state, owner, note).await?))
}
fn tag_response(t: Tag) -> TagResponse {
    TagResponse {
        id: t.id,
        name: t.name,
        icon: t.icon,
        parent: t.parent,
        sort_order: t.sort_order,
    }
}
async fn tags(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
) -> Result<Json<Vec<TagResponse>>, ApiError> {
    Ok(Json(
        s.tags
            .list(authenticated_account_id(&c)?)
            .await?
            .into_iter()
            .map(tag_response)
            .collect(),
    ))
}
async fn full_name(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<Json<String>, ApiError> {
    Ok(Json(
        s.tags.full_name(authenticated_account_id(&c)?, id).await?,
    ))
}
async fn icon(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(r): Json<TagIconRequest>,
) -> Result<Json<TagResponse>, ApiError> {
    Ok(Json(tag_response(
        s.tags
            .update_icon(authenticated_account_id(&c)?, id, &r.icon)
            .await?,
    )))
}
async fn order(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(r): Json<TagOrderRequest>,
) -> Result<Json<TagResponse>, ApiError> {
    Ok(Json(tag_response(
        s.tags
            .update_order(authenticated_account_id(&c)?, id, r.sort_order)
            .await?,
    )))
}
async fn rename(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(r): Json<TagRenameRequest>,
) -> Result<StatusCode, ApiError> {
    s.tags
        .rename_in_notes(authenticated_account_id(&c)?, id, &r.old_name, &r.new_name)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn delete_tag(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    s.tags
        .delete_only_tag(authenticated_account_id(&c)?, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn delete_tag_notes(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    s.tags
        .delete_tag_with_notes(authenticated_account_id(&c)?, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
pub(crate) fn comment_response(c: Comment) -> CommentResponse {
    CommentResponse {
        id: c.id,
        content: c.content,
        account: c.account.map(|a| CommentAuthor {
            id: a.id,
            name: a.name,
            nickname: a.nickname,
            image: a.image,
        }),
        account_id: c.account_id,
        note_id: c.note_id,
        parent_id: c.parent_id,
        guest_name: c.guest_name,
        created_at_millis: c.created_at_millis,
        updated_at_millis: c.updated_at_millis,
        replies: c.replies.into_iter().map(comment_response).collect(),
    }
}
async fn comments(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Query(r): Query<CommentsQuery>,
) -> Result<Json<CommentsResponse>, ApiError> {
    let owner = authenticated_account_id(&c)?;
    s.notes.detail(owner, id).await?;
    let result = s
        .comments
        .list(
            Some(owner),
            id,
            r.page.unwrap_or(1),
            r.size.unwrap_or(50),
            r.ascending.unwrap_or(true),
        )
        .await?;
    Ok(Json(CommentsResponse {
        total: result.total,
        items: result.items.into_iter().map(comment_response).collect(),
    }))
}
async fn create_comment(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(r): Json<CreateCommentRequest>,
) -> Result<StatusCode, ApiError> {
    let owner = authenticated_account_id(&c)?;
    s.notes.detail(owner, id).await?;
    s.comments
        .create(
            Some(owner),
            &NewComment {
                content: r.content,
                note_id: id,
                parent_id: r.parent_id,
                guest_name: None,
                guest_ip: None,
                guest_ua: None,
            },
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn resources(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Query(r): Query<ResourceBrowserQuery>,
) -> Result<Json<Vec<ResourceBrowserResponse>>, ApiError> {
    let result = s
        .attachments
        .browser_list(
            authenticated_account_id(&c)?,
            &AttachmentBrowserQuery {
                page: r.page.unwrap_or(1),
                size: r.size.unwrap_or(100),
                search_text: r.search_text.unwrap_or_default(),
                folder: r.folder,
            },
        )
        .await?;
    Ok(Json(
        result
            .into_iter()
            .map(|r| ResourceBrowserResponse {
                created_at_millis: r.created_at_millis,
                updated_at_millis: r.updated_at_millis,
                id: r.id,
                path: r.path,
                name: r.name,
                size: r.size,
                attachment_type: r.attachment_type,
                note_id: r.note_id,
                is_folder: r.is_folder,
                folder_name: r.folder_name,
            })
            .collect(),
    ))
}
async fn share(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(r): Json<ShareRequest>,
) -> Result<Json<blinko_contract::api::NoteResponse>, ApiError> {
    let result = s
        .shares
        .share_note(
            authenticated_account_id(&c)?,
            id,
            &ShareNoteRequest {
                is_cancel: r.is_cancel,
                password: r.password,
                expire_at: r.expire_at,
            },
        )
        .await?;
    Ok(Json(note_response(result)))
}
async fn public_detail(
    State(s): State<AppState>,
    Json(r): Json<PublicShareRequest>,
) -> Result<Json<PublicDetailResponse>, ApiError> {
    let result = s
        .shares
        .public_detail(&r.share_key, r.password.as_deref())
        .await?;
    Ok(Json(PublicDetailResponse {
        has_password: result.has_password,
        error: result.error.map(|_| "expired".to_owned()),
        data: result.data.map(|r| PublicNoteResponse {
            id: r.note.id,
            content: r.note.content,
            attachments: r
                .attachments
                .into_iter()
                .map(|a| PublicAttachmentResponse {
                    id: a.id,
                    name: a.name,
                    path: a.path,
                    attachment_type: a.attachment_type,
                })
                .collect(),
        }),
    }))
}

#[derive(serde::Deserialize)]
struct CommentUpdate {
    content: String,
}
async fn delete_comment(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    s.comments.delete(authenticated_account_id(&c)?, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn update_comment(
    State(s): State<AppState>,
    Extension(c): Extension<RequestContext>,
    Path(id): Path<i64>,
    Json(i): Json<CommentUpdate>,
) -> Result<Json<CommentResponse>, ApiError> {
    Ok(Json(comment_response(
        s.comments
            .update(authenticated_account_id(&c)?, id, &i.content)
            .await?,
    )))
}
