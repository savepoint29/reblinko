use crate::{ApiError, AppState};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use blinko_contract::{
    knowledge::{CommentAuthor, CommentsResponse, ReferenceResponse, TagResponse},
    public_shares::*,
};
use blinko_core::domain::share::{PublicShareListQuery, PublicSharedNote};
pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v2/public-shares", get(list))
        .route("/api/v2/public-shares/detail", post(detail))
        .route(
            "/api/v2/public-shares/resources/{id}/content",
            post(content),
        )
        .route("/api/v2/public-shares/comments", post(comments))
        .route("/api/v2/public-shares/guest-comments", post(create_comment))
}
fn project(r: PublicSharedNote) -> PublicShareCard {
    PublicShareCard {
        id: r.note.id,
        content: r.note.content,
        note_type: r.note.note_type,
        is_top: r.note.is_top,
        created_at_millis: r.note.created_at_millis,
        updated_at_millis: r.note.updated_at_millis,
        share_key: r.note.share_encrypted_url.unwrap_or_default(),
        account: r.owner.map(|a| CommentAuthor {
            id: a.id,
            name: a.name,
            nickname: a.nickname,
            image: a.image,
        }),
        tags: r
            .tags
            .into_iter()
            .map(|r| TagResponse {
                id: r.tag.id,
                name: r.tag.name,
                icon: r.tag.icon,
                parent: r.tag.parent,
                sort_order: r.tag.sort_order,
            })
            .collect(),
        attachments: r
            .attachments
            .into_iter()
            .map(|a| PublicShareAttachment {
                alias_paths: a.alias_paths,
                id: a.id,
                name: a.name,
                path: a.path,
                size: a.size,
                attachment_type: a.attachment_type,
                sort_order: a.sort_order,
                created_at_millis: a.created_at_millis,
                updated_at_millis: a.updated_at_millis,
            })
            .collect(),
        references: r
            .references
            .references
            .into_iter()
            .map(|r| ReferenceResponse {
                note_id: r.note_id,
                content: r.content,
            })
            .collect(),
        referenced_by: r
            .references
            .referenced_by
            .into_iter()
            .map(|r| ReferenceResponse {
                note_id: r.note_id,
                content: r.content,
            })
            .collect(),
        comment_count: r.comment_count,
        history_count: r.history_count,
    }
}
async fn list(
    State(s): State<AppState>,
    Query(q): Query<PublicShareListRequest>,
) -> Result<Json<Vec<PublicShareCard>>, ApiError> {
    let notes = s
        .shares
        .public_list(&PublicShareListQuery {
            page: q.page.unwrap_or(1),
            size: q.size.unwrap_or(30),
            search_text: q.search_text.unwrap_or_default(),
        })
        .await?;
    let mut result = vec![];
    for n in notes {
        match s
            .shares
            .public_access(
                n.note.share_encrypted_url.as_deref().unwrap_or_default(),
                None,
                None,
            )
            .await
        {
            Ok(_) => result.push(project(n)),
            Err(blinko_core::AppError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Json(result))
}
async fn detail(
    State(s): State<AppState>,
    Json(r): Json<PublicShareAccessRequest>,
) -> Result<Json<PublicShareProductDetail>, ApiError> {
    let d = if let Some(ticket) = r.ticket.as_deref() {
        s.shares.public_session_detail(&r.share_key, ticket).await?
    } else {
        s.shares
            .public_detail(&r.share_key, r.password.as_deref())
            .await?
    };
    let ticket = if d.data.is_some() {
        Some(
            s.shares
                .public_admit(&r.share_key, r.password.as_deref(), r.ticket.as_deref())
                .await?,
        )
    } else {
        None
    };
    let d = if let Some(ticket) = ticket.as_deref() {
        s.shares.public_session_detail(&r.share_key, ticket).await?
    } else {
        d
    };
    Ok(Json(PublicShareProductDetail {
        has_password: d.has_password,
        ticket,
        error: d.error.map(|_| "expired".into()),
        data: d.data.map(project),
    }))
}
async fn content(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(r): Json<PublicShareAccessRequest>,
) -> Result<Response, ApiError> {
    let (owner, _) = s
        .shares
        .public_session_access(
            &r.share_key,
            r.ticket.as_deref().unwrap_or_default(),
            Some(id),
        )
        .await?;
    let (a, o) = s.attachments.content(owner, id).await?;
    let mut response = Response::new(Body::from_stream(o.body));
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&o.metadata.size.to_string())
            .map_err(|e| ApiError::BadRequest(e.to_string()))?,
    );
    if let Ok(t) = HeaderValue::from_str(&a.attachment_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, t);
    }
    crate::resources::apply_attachment_security_headers(
        response.headers_mut(),
        &a.name,
        &a.attachment_type,
        false,
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(response)
}
async fn comments(
    State(s): State<AppState>,
    Json(r): Json<PublicShareAccessRequest>,
) -> Result<Json<CommentsResponse>, ApiError> {
    let (owner, id) = s
        .shares
        .public_session_access(&r.share_key, r.ticket.as_deref().unwrap_or_default(), None)
        .await?;
    let c = s.comments.list(Some(owner), id, 1, 500, true).await?;
    Ok(Json(CommentsResponse {
        total: c.total,
        items: c
            .items
            .into_iter()
            .map(crate::knowledge::comment_response)
            .collect(),
    }))
}
async fn create_comment(
    State(s): State<AppState>,
    Json(r): Json<PublicGuestCommentRequest>,
) -> Result<StatusCode, ApiError> {
    s.shares
        .public_session_comment(
            &r.share_key,
            r.ticket.as_deref().unwrap_or_default(),
            &r.content,
            &r.guest_name,
            r.parent_id,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
