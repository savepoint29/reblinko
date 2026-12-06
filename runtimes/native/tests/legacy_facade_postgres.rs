use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
};
use blinko_infra::{
    attachments::PostgresAttachmentRepository,
    auth::{
        LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier,
        PostgresAccountRepository, load_or_create_jwt_secret,
    },
    comments::PostgresCommentRepository,
    config::AppConfig,
    notes::PostgresNoteRepository,
    postgres::Database,
    references::PostgresReferenceRepository,
    setup::PostgresSetupRepository,
    share::PostgresShareRepository,
    storage::LocalStorage,
    tags::PostgresTagRepository,
};
use blinko_native::{AppServices, AppState, build_router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const USERNAME: &str = "p2-facade-user";
const PASSWORD: &str = "blinko-rust-p0";
const ENCODED: &str = "pbkdf2:00112233445566778899aabbccddeeff:88a81166e02b4a9bb3c1b0c9b79a0a54451137629aad9356f4ce96660d1d4aa5713aa2edf657ca99267c91be9345949f6aa35176c50e50d74ca28909b5b1cd2c";

#[tokio::test]
#[ignore = "requires PostgreSQL 14+"]
async fn legacy_auth_and_notes_facade_work_end_to_end() {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be configured");
    let database = Database::connect(&AppConfig::for_test(database_url))
        .await
        .expect("connect");
    database.migrate().await.expect("migrate");

    cleanup(database.pool()).await;
    let account_id = insert_account(database.pool()).await;

    let jwt_secret = load_or_create_jwt_secret(database.pool())
        .await
        .expect("load JWT secret");
    let auth = Arc::new(AuthService::new(
        Arc::new(PostgresAccountRepository::new(database.pool().clone())),
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new(jwt_secret)),
    ));
    let storage_root =
        std::env::temp_dir().join(format!("blinko-facade-resources-{}", uuid::Uuid::new_v4()));
    let attachments = Arc::new(AttachmentService::new(
        Arc::new(PostgresAttachmentRepository::new(database.pool().clone())),
        Arc::new(LocalStorage::new(&storage_root, 8 * 1024 * 1024)),
    ));
    let setup = Arc::new(SetupService::new(
        Arc::new(PostgresSetupRepository::new(database.pool().clone())),
        Arc::new(LegacyPasswordHasher),
    ));

    let comments = Arc::new(CommentService::new(Arc::new(
        PostgresCommentRepository::new(database.pool().clone()),
    )));
    let notes = Arc::new(NoteService::new(Arc::new(PostgresNoteRepository::new(
        database.pool().clone(),
    ))));
    let references = Arc::new(ReferenceService::new(Arc::new(
        PostgresReferenceRepository::new(database.pool().clone()),
    )));
    let shares = Arc::new(ShareService::new(Arc::new(PostgresShareRepository::new(
        database.pool().clone(),
    ))));

    let tags = Arc::new(
        TagService::new(Arc::new(PostgresTagRepository::new(
            database.pool().clone(),
        )))
        .with_notes(notes.clone()),
    );

    let app = build_router(AppState::new(
        blinko_native::RuntimeDatabase::Postgres(database.clone()),
        PlatformCapabilities::native(),
        "blinko-rust-test",
        AppServices::new(auth, attachments, comments, notes, references, shares, tags),
        setup,
    ));

    let login = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "username": USERNAME,
                    "password": PASSWORD
                })
                .to_string(),
            ))
            .expect("login request"),
    )
    .await;
    assert_eq!(login.0, StatusCode::OK);
    assert_eq!(login.1["user"]["id"], account_id);
    let token = login.1["token"].as_str().expect("session token").to_owned();

    let profile = send_json(
        &app,
        Request::builder()
            .uri("/api/auth/profile")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("profile request"),
    )
    .await;
    assert_eq!(profile.0, StatusCode::OK);
    assert_eq!(profile.1["user"]["name"], USERNAME);

    let created = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.upsert")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "json": {
                        "content": "facade note",
                        "type": 0,
                        "isTop": true
                    }
                })
                .to_string(),
            ))
            .expect("upsert request"),
    )
    .await;
    assert_eq!(created.0, StatusCode::OK);
    assert_eq!(
        created.1["result"]["data"]["json"]["content"],
        "facade note"
    );
    let note_id = created.1["result"]["data"]["json"]["id"]
        .as_i64()
        .expect("created note id");

    let uploaded = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/v2/resources?name=facade-resource.txt&type=text%2Fplain")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from("resource bytes"))
            .expect("resource upload request"),
    )
    .await;
    assert_eq!(uploaded.0, StatusCode::CREATED);
    let resource_id = uploaded.1["id"].as_i64().expect("resource id");
    let resource_path = uploaded.1["path"]
        .as_str()
        .expect("resource path")
        .to_owned();

    let attach = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.upsert")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "json": {
                        "id": note_id,
                        "content": "facade note",
                        "type": -1,
                        "attachments": [{
                            "name": "facade-resource.txt",
                            "path": resource_path,
                            "size": 14,
                            "type": "text/plain"
                        }]
                    }
                })
                .to_string(),
            ))
            .expect("attach resource request"),
    )
    .await;
    assert_eq!(attach.0, StatusCode::OK);

    // Both public adapters must reject a missing relation without committing body/history.
    for (method, uri, body) in [
        (
            "PATCH",
            format!("/api/v2/notes/{note_id}"),
            json!({"content":"must roll back", "attachment_paths":["/api/file/missing-p85.bin"]}),
        ),
        (
            "POST",
            "/api/trpc/notes.upsert".to_owned(),
            json!({"json":{"id":note_id,"content":"must roll back","attachments":[{"path":"/api/file/missing-p85.bin","name":"missing","size":1,"type":"application/octet-stream"}]}}),
        ),
    ] {
        let before: (String, i64) = sqlx::query_as(r#"SELECT content,(SELECT count(*) FROM "noteHistory" WHERE "noteId"=$1) FROM notes WHERE id=$1"#)
            .bind(i32::try_from(note_id).unwrap()).fetch_one(database.pool()).await.unwrap();
        let failed = send_json(
            &app,
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert!(
            !failed.0.is_success(),
            "missing attachment must fail: {failed:?}"
        );
        let after: (String, i64) = sqlx::query_as(r#"SELECT content,(SELECT count(*) FROM "noteHistory" WHERE "noteId"=$1) FROM notes WHERE id=$1"#)
            .bind(i32::try_from(note_id).unwrap()).fetch_one(database.pool()).await.unwrap();
        assert_eq!(before, after);
    }

    let list = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/trpc/notes.list?token={token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": {}}).to_string()))
            .expect("list request"),
    )
    .await;
    assert_eq!(list.0, StatusCode::OK);
    assert_eq!(list.1["result"]["data"]["json"][0]["id"], note_id);
    assert_eq!(
        list.1["result"]["data"]["meta"]["values"]["0.createdAt"][0],
        "Date"
    );

    let detail = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.detail")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": {"id": note_id}}).to_string()))
            .expect("detail request"),
    )
    .await;
    assert_eq!(detail.0, StatusCode::OK);
    assert_eq!(detail.1["result"]["data"]["json"]["id"], note_id);
    assert_eq!(
        detail.1["result"]["data"]["json"]["attachments"][0]["id"],
        resource_id
    );
    assert_eq!(
        detail.1["result"]["data"]["json"]["attachments"][0]["path"],
        resource_path
    );
    assert_eq!(
        detail.1["result"]["data"]["meta"]["values"]["attachments.0.createdAt"][0],
        "Date"
    );
    assert_eq!(detail.1["result"]["data"]["json"]["tags"], json!([]));

    let content_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v2/resources/{resource_id}/content"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .expect("resource content request"),
        )
        .await
        .expect("resource content response");
    assert_eq!(content_response.status(), StatusCode::OK);
    let content_bytes = content_response
        .into_body()
        .collect()
        .await
        .expect("resource content body")
        .to_bytes();
    assert_eq!(content_bytes.as_ref(), b"resource bytes");

    let legacy_file = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(resource_path.clone())
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .expect("legacy file request"),
        )
        .await
        .expect("legacy file response");
    assert_eq!(legacy_file.status(), StatusCode::OK);
    assert_eq!(legacy_file.headers()[header::ACCEPT_RANGES], "bytes");
    let etag = legacy_file.headers()[header::ETAG]
        .to_str()
        .expect("etag")
        .to_owned();
    let legacy_bytes = legacy_file
        .into_body()
        .collect()
        .await
        .expect("legacy file body")
        .to_bytes();
    assert_eq!(legacy_bytes.as_ref(), b"resource bytes");

    let cached = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(resource_path.clone())
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::IF_NONE_MATCH, etag)
                .body(Body::empty())
                .expect("etag request"),
        )
        .await
        .expect("etag response");
    assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);

    let ranged = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(resource_path.clone())
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, "bytes=0-7")
                .body(Body::empty())
                .expect("small range request"),
        )
        .await
        .expect("small range response");
    assert_eq!(ranged.status(), StatusCode::OK);
    assert_eq!(
        ranged
            .into_body()
            .collect()
            .await
            .expect("small range body")
            .to_bytes()
            .as_ref(),
        b"resource bytes"
    );

    let large_bytes = vec![b'x'; 5 * 1024 * 1024 + 1];
    let large_upload = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/v2/resources?name=large.bin&type=application%2Foctet-stream")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(large_bytes))
            .expect("large resource upload"),
    )
    .await;
    assert_eq!(large_upload.0, StatusCode::CREATED);
    let large_path = large_upload.1["path"]
        .as_str()
        .expect("large resource path")
        .to_owned();

    let large_range = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(large_path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::RANGE, "bytes=0-7")
                .body(Body::empty())
                .expect("large range request"),
        )
        .await
        .expect("large range response");
    assert_eq!(large_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        large_range.headers()[header::CONTENT_RANGE],
        "bytes 0-7/5242881"
    );
    assert_eq!(
        large_range
            .into_body()
            .collect()
            .await
            .expect("large range body")
            .to_bytes()
            .as_ref(),
        b"xxxxxxxx"
    );

    let folder = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/attachments.createFolder")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"folderName": "docs"}}).to_string(),
            ))
            .expect("create folder request"),
    )
    .await;
    assert_eq!(folder.0, StatusCode::OK);
    assert_eq!(folder.1["result"]["data"]["json"]["folderPath"], "docs");

    let browser = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/attachments.list")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": {}}).to_string()))
            .expect("attachment browser request"),
    )
    .await;
    assert_eq!(browser.0, StatusCode::OK);
    assert!(
        browser.1["result"]["data"]["json"]
            .as_array()
            .expect("browser list")
            .iter()
            .any(|item| item["isFolder"] == true && item["folderName"] == "docs")
    );

    let boundary = "blinko-p4-legacy-boundary";
    let multipart_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"legacy-upload.txt\"\r\nContent-Type: text/plain\r\n\r\nlegacy multipart bytes\r\n--{boundary}--\r\n"
    );
    let legacy_upload = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/file/upload")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(multipart_body))
            .expect("legacy multipart upload"),
    )
    .await;
    assert_eq!(legacy_upload.0, StatusCode::OK);
    assert_eq!(legacy_upload.1["Message"], "Success");
    let legacy_upload_path = legacy_upload.1["filePath"]
        .as_str()
        .expect("legacy uploaded path")
        .to_owned();

    let legacy_uploaded_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(legacy_upload_path.clone())
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .expect("legacy uploaded get"),
        )
        .await
        .expect("legacy uploaded get response");
    assert_eq!(legacy_uploaded_get.status(), StatusCode::OK);
    assert_eq!(
        legacy_uploaded_get
            .into_body()
            .collect()
            .await
            .expect("legacy uploaded body")
            .to_bytes()
            .as_ref(),
        b"legacy multipart bytes"
    );

    let legacy_delete = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/file/delete")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"attachment_path": legacy_upload_path}).to_string(),
            ))
            .expect("legacy delete request"),
    )
    .await;
    assert_eq!(legacy_delete.0, StatusCode::OK);
    assert_eq!(legacy_delete.1["Message"], "Success");

    let batch = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.list,notes.detail?batch=1")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "0": {"json": {}},
                    "1": {"json": {"id": note_id}}
                })
                .to_string(),
            ))
            .expect("batch request"),
    )
    .await;
    assert_eq!(batch.0, StatusCode::OK);
    assert_eq!(batch.1[0]["result"]["data"]["json"][0]["id"], note_id);
    assert_eq!(batch.1[1]["result"]["data"]["json"]["id"], note_id);

    let updated = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.upsert")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "json": {
                        "id": note_id,
                        "content": "facade note updated",
                        "type": -1
                    }
                })
                .to_string(),
            ))
            .expect("update request"),
    )
    .await;
    assert_eq!(updated.0, StatusCode::OK);
    assert_eq!(
        updated.1["result"]["data"]["json"]["content"],
        "facade note updated"
    );
    assert_eq!(updated.1["result"]["data"]["json"]["type"], 0);

    let searched = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.list")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"searchText": "UPDATED", "type": -1, "isArchived": null}})
                    .to_string(),
            ))
            .expect("search request"),
    )
    .await;
    assert_eq!(searched.0, StatusCode::OK);
    assert_eq!(
        searched.1["result"]["data"]["json"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(searched.1["result"]["data"]["json"][0]["id"], note_id);

    let http_search = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/note/list")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"searchText": "facade note", "type": -1, "isArchived": null}).to_string(),
            ))
            .expect("HTTP note search request"),
    )
    .await;
    assert_eq!(http_search.0, StatusCode::OK);
    assert_eq!(http_search.1.as_array().unwrap().len(), 1);
    assert_eq!(http_search.1[0]["id"], note_id);

    let tagged = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.upsert")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "json": {
                        "content": "tagged #parent/child",
                        "type": 0
                    }
                })
                .to_string(),
            ))
            .expect("tagged note request"),
    )
    .await;
    assert_eq!(tagged.0, StatusCode::OK);
    let tagged_note_id = tagged.1["result"]["data"]["json"]["id"]
        .as_i64()
        .expect("tagged note id");

    let tags_list = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/tags.list")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": null}).to_string()))
            .expect("tags list request"),
    )
    .await;
    assert_eq!(tags_list.0, StatusCode::OK);
    assert_eq!(
        tags_list.1["result"]["data"]["json"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let child_id = tags_list.1["result"]["data"]["json"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tag| tag["name"] == "child")
        .and_then(|tag| tag["id"].as_i64())
        .expect("child tag id");

    let full_name = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/tags.fullTagNameById")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": {"id": child_id}}).to_string()))
            .expect("full tag name request"),
    )
    .await;
    assert_eq!(full_name.0, StatusCode::OK);
    assert_eq!(full_name.1["result"]["data"]["json"], "#parent/child");

    let renamed = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/tags.updateTagName")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"id": child_id, "oldName": "parent/child", "newName": "parent/renamed"}})
                    .to_string(),
            ))
            .expect("rename tag request"),
    )
    .await;
    assert_eq!(renamed.0, StatusCode::OK);
    assert_eq!(renamed.1["result"]["data"]["json"], true);
    assert_eq!(
        sqlx::query_scalar::<_, String>(r#"SELECT "content" FROM "notes" WHERE "id" = $1"#)
            .bind(i32::try_from(tagged_note_id).expect("note id"))
            .fetch_one(database.pool())
            .await
            .expect("renamed note content"),
        "tagged #parent/renamed"
    );

    let http_list = send_json(
        &app,
        Request::builder()
            .uri("/v1/tags/list")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("HTTP tags list request"),
    )
    .await;
    assert_eq!(http_list.0, StatusCode::OK);
    assert_eq!(http_list.1.as_array().unwrap().len(), 2);

    let deleted = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/tags.deleteOnlyTag")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": {"id": child_id}}).to_string()))
            .expect("delete tag request"),
    )
    .await;
    assert_eq!(deleted.0, StatusCode::OK);
    assert_eq!(deleted.1["result"]["data"]["json"], true);

    let comment_create = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/comments.create")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"content": "hello", "noteId": note_id}}).to_string(),
            ))
            .expect("comment create request"),
    )
    .await;
    assert_eq!(comment_create.0, StatusCode::OK);
    assert_eq!(comment_create.1["result"]["data"]["json"], true);

    let comment_list = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/comments.list")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"noteId": note_id, "page": 1, "size": 20, "orderBy": "desc"}})
                    .to_string(),
            ))
            .expect("comment list request"),
    )
    .await;
    assert_eq!(comment_list.0, StatusCode::OK);
    assert_eq!(comment_list.1["result"]["data"]["json"]["total"], 1);
    assert_eq!(
        comment_list.1["result"]["data"]["json"]["items"][0]["content"],
        "hello"
    );

    let parent_id = comment_list.1["result"]["data"]["json"]["items"][0]["id"]
        .as_i64()
        .unwrap();
    let reply = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/comments.create")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"content": "reply", "noteId": note_id, "parentId": parent_id}})
                    .to_string(),
            ))
            .expect("comment reply request"),
    )
    .await;
    assert_eq!(reply.0, StatusCode::OK);

    // Rich cards use persisted counts in both list and detail responses.
    for (procedure, input) in [
        ("notes.list", json!({"page": 1, "size": 100, "type": -1})),
        ("notes.detail", json!({"id": note_id})),
    ] {
        let response = send_json(
            &app,
            Request::builder()
                .method("POST")
                .uri(format!("/api/trpc/{procedure}"))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"json": input}).to_string()))
                .expect("note count request"),
        )
        .await;
        assert_eq!(response.0, StatusCode::OK);
        let value = &response.1["result"]["data"]["json"];
        let note = if procedure == "notes.list" {
            value
                .as_array()
                .unwrap()
                .iter()
                .find(|note| note["id"] == note_id)
                .unwrap()
        } else {
            value
        };
        assert_eq!(note["_count"]["comments"], 2);
    }

    let shared = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.shareNote")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"id": note_id, "password": "123456"}}).to_string(),
            ))
            .expect("share request"),
    )
    .await;
    assert_eq!(shared.0, StatusCode::OK);
    let share_url = shared.1["result"]["data"]["json"]["shareEncryptedUrl"]
        .as_str()
        .expect("share url")
        .to_owned();
    assert_eq!(share_url.len(), 8);

    // Anonymous raw paths must not bypass protected-share admission.
    let anonymous_shared_file = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(resource_path.clone())
                .body(Body::empty())
                .expect("anonymous shared file request"),
        )
        .await
        .expect("anonymous shared file response");
    // P9.5 closes the upstream password bypass. Protected public bytes are
    // available only through the admitted native share ticket transport.
    assert_eq!(anonymous_shared_file.status(), StatusCode::UNAUTHORIZED);

    let password_gate = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/notes.publicDetail")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"shareEncryptedUrl": share_url}}).to_string(),
            ))
            .expect("public detail gate"),
    )
    .await;
    assert_eq!(password_gate.0, StatusCode::OK);
    assert_eq!(
        password_gate.1["result"]["data"]["json"]["hasPassword"],
        true
    );
    assert_eq!(
        password_gate.1["result"]["data"]["json"]["data"],
        Value::Null
    );

    let public_detail = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/note/public-detail")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"shareEncryptedUrl": share_url, "password": "123456"}).to_string(),
            ))
            .expect("HTTP public detail"),
    )
    .await;
    assert_eq!(public_detail.0, StatusCode::OK);
    assert_eq!(public_detail.1["hasPassword"], true);
    assert_eq!(public_detail.1["data"]["id"], note_id);

    let cancelled = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/note/share")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"id": note_id, "isCancel": true}).to_string(),
            ))
            .expect("HTTP cancel share"),
    )
    .await;
    assert_eq!(cancelled.0, StatusCode::OK);
    assert_eq!(cancelled.1["isShare"], false);
    assert_eq!(cancelled.1["sharePassword"], "");
    assert_eq!(cancelled.1["shareEncryptedUrl"], Value::Null);

    let moved = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/attachments.move")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"sourceIds": [resource_id], "targetFolder": "docs"}}).to_string(),
            ))
            .expect("move attachment request"),
    )
    .await;
    assert_eq!(moved.0, StatusCode::OK);
    assert_eq!(moved.1["result"]["data"]["json"]["success"], true);

    let renamed = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/attachments.rename")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"json": {"id": resource_id, "newName": "renamed.txt"}}).to_string(),
            ))
            .expect("rename attachment request"),
    )
    .await;
    assert_eq!(renamed.0, StatusCode::OK);
    assert_eq!(
        renamed.1["result"]["data"]["json"]["path"],
        "/api/file/docs/renamed.txt"
    );

    let renamed_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/file/docs/renamed.txt")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .expect("renamed file get"),
        )
        .await
        .expect("renamed file response");
    assert_eq!(renamed_get.status(), StatusCode::OK);

    let deleted_attachment = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/trpc/attachments.delete")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": {"id": resource_id}}).to_string()))
            .expect("delete attachment request"),
    )
    .await;
    assert_eq!(deleted_attachment.0, StatusCode::OK);
    assert_eq!(
        deleted_attachment.1["result"]["data"]["json"]["success"],
        true
    );

    let logout = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/auth/logout")
            .body(Body::empty())
            .expect("logout request"),
    )
    .await;
    assert_eq!(logout.0, StatusCode::OK);
    assert_eq!(logout.1["message"], "Logout successful");

    // P9 additive contracts: legacy-created data and native-created relations are
    // read through shared owner-scoped services, without tRPC wire mapping.
    let (status, native) = native_json(
        &app,
        "POST",
        "/api/v2/notes",
        Some(&token),
        json!({"content":"P9 中文 migration #p9contract","note_type":0}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let native_id = native["id"].as_i64().unwrap();
    let (_, target) = native_json(
        &app,
        "POST",
        "/api/v2/notes",
        Some(&token),
        json!({"content":"P9 target"}),
    )
    .await;
    let target_id = target["id"].as_i64().unwrap();
    let (status, _) = native_json(
        &app,
        "PATCH",
        &format!("/api/v2/notes/{native_id}"),
        Some(&token),
        json!({"references":[target_id]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = native_json(
        &app,
        "POST",
        &format!("/api/v2/notes/{native_id}/comments"),
        Some(&token),
        json!({"content":"P9 comment"}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, detail) = native_json(
        &app,
        "GET",
        &format!("/api/v2/notes/{native_id}/detail"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["references"][0]["note_id"], target_id);
    assert_eq!(detail["comment_count"], 1);
    assert_eq!(detail["note"]["content"], "P9 中文 migration #p9contract");
    let (_, comments) = native_json(
        &app,
        "GET",
        &format!("/api/v2/notes/{native_id}/comments"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(comments["items"][0]["content"], "P9 comment");
    let (_, tags) = native_json(&app, "GET", "/api/v2/tags", Some(&token), Value::Null).await;
    let native_tag = tags
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "p9contract")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let (_, fullname) = native_json(
        &app,
        "GET",
        &format!("/api/v2/tags/{native_tag}/full-name"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(fullname, "#p9contract");
    for (suffix, body, key, value) in [
        ("icon", json!({"icon":"🌿"}), "icon", json!("🌿")),
        ("order", json!({"sort_order":17}), "sort_order", json!(17)),
    ] {
        let (status, result) = native_json(
            &app,
            "PUT",
            &format!("/api/v2/tags/{native_tag}/{suffix}"),
            Some(&token),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result[key], value);
    }
    let (_, filtered) = native_json(
        &app,
        "GET",
        &format!("/api/v2/notes/cards?tag_id={native_tag}&search_text=P9"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["note"]["id"], native_id);
    let (_, base_filtered) = native_json(
        &app,
        "GET",
        &format!("/api/v2/notes?tag_id={native_tag}&search_text=P9"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(base_filtered["items"][0]["id"], native_id);
    let (_, without) = native_json(
        &app,
        "GET",
        &format!("/api/v2/notes/cards?tag_id={native_tag}&without_tag=true"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert!(without["items"].as_array().unwrap().is_empty());
    let (status, _) = native_json(
        &app,
        "GET",
        "/api/v2/resources/browser?search_text=P9",
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = native_json(
        &app,
        "PUT",
        &format!("/api/v2/tags/{native_tag}/name"),
        Some(&token),
        json!({"old_name":"p9contract","new_name":"p9renamed"}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, changed) = native_json(
        &app,
        "GET",
        &format!("/api/v2/notes/{native_id}/detail"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert!(
        changed["note"]["content"]
            .as_str()
            .unwrap()
            .contains("#p9renamed")
    );
    let (_, shared) = native_json(
        &app,
        "POST",
        &format!("/api/v2/notes/{native_id}/share"),
        Some(&token),
        json!({"password":"native-share-password"}),
    )
    .await;
    let key = shared["share_encrypted_url"].as_str().unwrap();
    let (_, gated) = native_json(
        &app,
        "POST",
        "/api/v2/shares/detail",
        None,
        json!({"share_key":key}),
    )
    .await;
    assert_eq!(gated["has_password"], true);
    assert!(gated["data"].is_null());
    let (_, public) = native_json(
        &app,
        "POST",
        "/api/v2/shares/detail",
        None,
        json!({"share_key":key,"password":"native-share-password"}),
    )
    .await;
    assert_eq!(public["data"]["id"], native_id);
    assert!(public["data"].get("share_password").is_none());
    assert!(public["data"].get("account_id").is_none());
    // Strict owner-only native comment/detail reads, including shared notes.
    let foreign_id: i32 = sqlx::query_scalar("INSERT INTO accounts (name,nickname,password,role,\"updatedAt\") VALUES ('p9-foreign','P9 Foreign',$1,'user',now()) RETURNING id").bind(ENCODED).fetch_one(database.pool()).await.unwrap();
    let (_, foreign_login) = native_json(
        &app,
        "POST",
        "/api/v2/auth/login",
        None,
        json!({"name":"p9-foreign","password":PASSWORD}),
    )
    .await;
    let foreign_token = foreign_login["token"].as_str().unwrap();
    for path in [
        format!("/api/v2/notes/{native_id}/detail"),
        format!("/api/v2/notes/{native_id}/comments"),
        format!("/api/v2/tags/{native_tag}/full-name"),
    ] {
        let (status, _) = native_json(&app, "GET", &path, Some(foreign_token), Value::Null).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = native_json(&app, "GET", &path, None, Value::Null).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = native_json(
        &app,
        "POST",
        &format!("/api/v2/notes/{native_id}/comments"),
        Some(foreign_token),
        json!({"content":"forbidden"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, foreign_cards) = native_json(
        &app,
        "GET",
        "/api/v2/notes/cards",
        Some(foreign_token),
        Value::Null,
    )
    .await;
    assert!(foreign_cards["items"].as_array().unwrap().is_empty());
    let (status, _) = native_json(
        &app,
        "POST",
        &format!("/api/v2/notes/{native_id}/share"),
        Some(&token),
        json!({"is_cancel":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, current_tags) =
        native_json(&app, "GET", "/api/v2/tags", Some(&token), Value::Null).await;
    let renamed_id = current_tags
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "p9renamed")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let (status, _) = native_json(
        &app,
        "DELETE",
        &format!("/api/v2/tags/{renamed_id}"),
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = native_json(
        &app,
        "GET",
        "/api/v2/notes/cards?direction=invalid",
        Some(&token),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    sqlx::query("DELETE FROM accounts WHERE id=$1")
        .bind(foreign_id)
        .execute(database.pool())
        .await
        .unwrap();

    let (status, _) = native_json(
        &app,
        "PATCH",
        &format!("/api/v2/notes/{native_id}"),
        Some(&token),
        json!({"references":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    cleanup(database.pool()).await;
    let _ = tokio::fs::remove_dir_all(storage_root).await;
}

async fn send_json(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.expect("HTTP response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    let value = serde_json::from_slice(&bytes).expect("JSON response");
    (status, value)
}

async fn insert_account(pool: &sqlx::PgPool) -> i64 {
    let id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO "accounts"
            ("name", "nickname", "password", "role", "updatedAt")
        VALUES ($1, $2, $3, 'user', now())
        RETURNING "id"
        "#,
    )
    .bind(USERNAME)
    .bind("P2 Facade User")
    .bind(ENCODED)
    .fetch_one(pool)
    .await
    .expect("insert facade account");

    i64::from(id)
}

async fn cleanup(pool: &sqlx::PgPool) {
    let ids: Vec<i32> = sqlx::query_scalar(
        r#"
        SELECT "id"
        FROM "accounts"
        WHERE "name" = $1
        "#,
    )
    .bind(USERNAME)
    .fetch_all(pool)
    .await
    .expect("query facade accounts");

    if ids.is_empty() {
        return;
    }

    sqlx::query(r#"DELETE FROM "attachments" WHERE "accountId" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup facade attachments");
    sqlx::query(
        r#"DELETE FROM "comments" WHERE "noteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#,
    )
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup facade comments");
    sqlx::query(
        r#"DELETE FROM "tagsToNote" WHERE "noteId" IN (SELECT "id" FROM "notes" WHERE "accountId" = ANY($1))"#,
    )
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup facade tag relations");
    sqlx::query(r#"DELETE FROM "tag" WHERE "accountId" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup facade tags");
    sqlx::query(r#"DELETE FROM "notes" WHERE "accountId" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup facade notes");
    sqlx::query(r#"DELETE FROM "accounts" WHERE "id" = ANY($1)"#)
        .bind(&ids)
        .execute(pool)
        .await
        .expect("cleanup facade accounts");
}

async fn native_json(
    app: &axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(
            builder
                .body(if body.is_null() {
                    Body::empty()
                } else {
                    Body::from(body.to_string())
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}
