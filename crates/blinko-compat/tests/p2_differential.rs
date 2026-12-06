use blinko_compat::legacy_comments::{LegacyCommentCreateInput, LegacyCommentListInput};
use blinko_compat::legacy_share::{
    LegacyPublicShareDetailInput, LegacyPublicShareListInput, LegacyShareNoteInput,
};
use blinko_compat::legacy_storage::{
    LegacyStoragePath, folder_to_prefix, parse_api_path, prefix_to_folder,
};
use blinko_compat::legacy_tags::{
    LegacyTagBatchUpdateInput, LegacyTagIdInput, LegacyTagRenameInput,
};
use blinko_compat::{
    legacy_api::{
        LegacyNoteListInput, LegacyNoteUpsert, LegacyNoteUpsertInput, legacy_note_upsert_error,
    },
    legacy_auth::{
        LegacyLoginRequest, legacy_login_error, legacy_logout_response, legacy_profile_error,
        legacy_profile_missing_token_error, legacy_token_candidates,
    },
};
use blinko_contract::api::LoginRequest;
use blinko_core::{
    AppError,
    domain::note::{NoteOrderDirection, NoteTimeOrder},
};
use serde_json::{Value, json};

const FIXTURE: &str = include_str!("../../../fixtures/compat/p2-node-rust.json");

#[test]
fn auth_adapter_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");
    let auth = &fixture["auth"];

    let request: LegacyLoginRequest =
        serde_json::from_value(auth["login_request"]["node_input"].clone()).expect("login input");
    let native: LoginRequest = request.into();
    assert_eq!(
        json!({"name": native.name, "password": native.password}),
        auth["login_request"]["rust_native_expected"]
    );

    assert_eq!(
        serde_json::to_value(legacy_logout_response()).expect("logout response"),
        auth["logout_response"]["node_expected"]
    );

    let candidates = legacy_token_candidates(
        auth["token_candidates"]["authorization"].as_str(),
        auth["token_candidates"]["query_token"].as_str(),
    );
    assert_eq!(
        serde_json::to_value(candidates).expect("token candidates"),
        auth["token_candidates"]["node_expected_order"]
    );
}

#[test]
fn note_list_adapter_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");
    let vectors = fixture["notes"]["list_vectors"]
        .as_array()
        .expect("list vectors");

    for vector in vectors {
        let input: LegacyNoteListInput =
            serde_json::from_value(vector["node_input"].clone()).expect("list input");
        let expected = &vector["native_expected"];
        let time_order = match expected["time_order"].as_str().expect("time order") {
            "created_at" => NoteTimeOrder::CreatedAt,
            "updated_at" => NoteTimeOrder::UpdatedAt,
            value => panic!("unexpected time order {value}"),
        };
        let query = input.into_core(time_order).expect("list adapter");

        let direction = match query.direction {
            NoteOrderDirection::Asc => "asc",
            NoteOrderDirection::Desc => "desc",
        };
        let time_order = match query.time_order {
            NoteTimeOrder::CreatedAt => "created_at",
            NoteTimeOrder::UpdatedAt => "updated_at",
        };
        let actual = json!({
            "page": query.page,
            "size": query.size,
            "note_type": query.note_type,
            "is_archived": query.is_archived,
            "is_recycle": query.is_recycle,
            "direction": direction,
            "time_order": time_order
        });

        assert_eq!(actual, *expected, "vector {}", vector["name"]);
    }
}

#[test]
fn note_search_adapter_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");
    let vectors = fixture["notes"]["search_vectors"]
        .as_array()
        .expect("search vectors");

    for vector in vectors {
        let input: LegacyNoteListInput =
            serde_json::from_value(vector["node_input"].clone()).expect("search input");
        let query = input
            .into_core(NoteTimeOrder::UpdatedAt)
            .expect("search adapter");
        let actual = json!({
            "tag_id": query.tag_id,
            "search_text": query.search_text,
            "is_share": query.is_share,
            "without_tag": query.without_tag,
            "with_file": query.with_file,
            "with_link": query.with_link,
            "start_date": query.start_date,
            "end_date": query.end_date,
            "has_todo": query.has_todo
        });
        assert_eq!(
            actual, vector["native_expected"],
            "vector {}",
            vector["name"]
        );
    }

    let ai = LegacyNoteListInput {
        search_text: "@question".to_owned(),
        is_use_ai_query: true,
        ..LegacyNoteListInput::default()
    };
    assert_eq!(
        ai.into_core(NoteTimeOrder::UpdatedAt),
        Err(blinko_compat::legacy_api::LegacyApiError::Unsupported(
            "isUseAiQuery"
        ))
    );
}

#[test]
fn note_upsert_adapter_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");
    let vectors = fixture["notes"]["upsert_vectors"]
        .as_array()
        .expect("upsert vectors");

    for vector in vectors {
        let input: LegacyNoteUpsertInput =
            serde_json::from_value(vector["node_input"].clone()).expect("upsert input");
        let mapped = input.into_core().expect("upsert adapter");

        let actual = match mapped {
            LegacyNoteUpsert::Create { note, .. } => json!({
                "kind": "create",
                "content": note.content,
                "note_type": note.note_type,
                "is_share": note.is_share,
                "is_top": note.is_top
            }),
            LegacyNoteUpsert::Update { note_id, patch, .. } => json!({
                "kind": "update",
                "note_id": note_id,
                "content": patch.content,
                "note_type": patch.note_type,
                "is_archived": patch.is_archived,
                "is_recycle": patch.is_recycle
            }),
        };

        assert_eq!(
            actual, vector["native_expected"],
            "vector {}",
            vector["name"]
        );
    }
}

#[test]
fn note_attachment_adapter_matches_frozen_node_behavior() {
    let input: LegacyNoteUpsertInput = serde_json::from_value(json!({
        "content": "resource note",
        "type": 0,
        "attachments": [{
            "name": "a.txt",
            "path": "/api/file/uploads/a.txt",
            "size": 3,
            "type": "text/plain"
        }]
    }))
    .expect("attachment upsert input");
    let mapped = input.into_core().expect("attachment upsert mapping");
    let LegacyNoteUpsert::Create {
        attachment_paths, ..
    } = mapped
    else {
        panic!("expected create");
    };
    assert_eq!(attachment_paths, vec!["/api/file/uploads/a.txt"]);
}

#[test]
fn legacy_storage_paths_match_frozen_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/storage/legacy-storage.json"
    ))
    .expect("storage fixture");
    for item in fixture["paths"].as_array().expect("paths") {
        let api_path = item["api_path"].as_str().expect("api path");
        let storage_key = item["storage_key"].as_str().expect("storage key");
        match parse_api_path(api_path).expect("legacy path") {
            LegacyStoragePath::Local(key) => assert_eq!(key.as_str(), storage_key),
            LegacyStoragePath::S3(key) => assert_eq!(key, storage_key),
        }
    }
    assert_eq!(folder_to_prefix("folder1/nested"), "folder1,nested");
    assert_eq!(prefix_to_folder("folder1,nested"), "folder1/nested");
}

#[test]
fn facade_error_mapping_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");

    assert_eq!(
        serde_json::to_value(legacy_login_error(&AppError::Unauthorized(
            "invalid credentials".to_owned(),
        )))
        .expect("login error"),
        fixture["auth"]["error_mapping"]["login_unauthorized"]
    );
    assert_eq!(
        serde_json::to_value(legacy_profile_missing_token_error()).expect("profile error"),
        fixture["auth"]["error_mapping"]["profile_missing_token"]
    );
    assert_eq!(
        serde_json::to_value(legacy_profile_error(&AppError::Unauthorized(
            "invalid token".to_owned(),
        )))
        .expect("profile invalid token"),
        fixture["auth"]["error_mapping"]["profile_invalid_token"]
    );
    assert_eq!(
        serde_json::to_value(legacy_profile_error(&AppError::NotFound(
            "account not found".to_owned(),
        )))
        .expect("profile missing user"),
        fixture["auth"]["error_mapping"]["profile_missing_user"]
    );
    assert_eq!(
        serde_json::to_value(legacy_note_upsert_error(&AppError::NotFound(
            "note not found".to_owned(),
        )))
        .expect("note upsert error"),
        fixture["notes"]["error_mapping"]["upsert_not_found_or_forbidden"]
    );
}

#[test]
fn tag_adapter_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");
    let tags = &fixture["tags"];

    let batch: LegacyTagBatchUpdateInput =
        serde_json::from_value(json!({"ids":[1,2],"tag":"topic"})).expect("batch tag input");
    assert_eq!(batch.ids, vec![1, 2]);
    assert_eq!(batch.tag, "topic");

    let rename: LegacyTagRenameInput = serde_json::from_value(json!({
        "oldName":"old",
        "newName":"new",
        "id":7
    }))
    .expect("rename tag input");
    assert_eq!(rename.old_name, "old");
    assert_eq!(rename.new_name, "new");
    assert_eq!(rename.id, 7);

    let id: LegacyTagIdInput = serde_json::from_value(json!({"id":9})).expect("tag id input");
    assert_eq!(id.id, 9);

    assert_eq!(tags["mutation_vectors"]["batch_update_returns"], true);
    assert_eq!(tags["mutation_vectors"]["rename_returns"], true);
    assert_eq!(tags["mutation_vectors"]["delete_only_returns"], true);
    assert_eq!(tags["mutation_vectors"]["delete_with_notes_returns"], true);
}

#[test]
fn share_adapter_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");
    let share = &fixture["share"];

    let (id, request) = LegacyShareNoteInput {
        id: 42,
        password: Some("123456".to_owned()),
        expire_at: Some(json!("2026-12-31T00:00:00.000Z")),
        ..LegacyShareNoteInput::default()
    }
    .into_core()
    .expect("share input");
    assert_eq!(id, 42);
    assert_eq!(request.password.as_deref(), Some("123456"));
    assert_eq!(
        request.expire_at.as_deref(),
        Some("2026-12-31T00:00:00.000Z")
    );

    let list: blinko_core::domain::share::PublicShareListQuery =
        LegacyPublicShareListInput::default().into();
    assert_eq!(
        list.page,
        share["public_list"]["defaults"]["page"].as_u64().unwrap() as u32
    );
    assert_eq!(
        list.size,
        share["public_list"]["defaults"]["size"].as_u64().unwrap() as u32
    );
    assert_eq!(list.search_text, "");

    let detail: LegacyPublicShareDetailInput = serde_json::from_value(json!({
        "shareEncryptedUrl": "abc123xy",
        "password": "123456"
    }))
    .expect("public detail input");
    assert_eq!(detail.share_encrypted_url, "abc123xy");
    assert_eq!(detail.password.as_deref(), Some("123456"));

    assert_eq!(
        share["view_limit_fields"]["behavior"],
        "schema fields exist but shareNote/publicDetail/publicList do not enforce, increment, or otherwise use them in Blinko 1.8.8"
    );
}

#[test]
fn comment_adapter_matches_frozen_node_vectors() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("compat fixture");
    let comments = &fixture["comments"];

    let create: LegacyCommentCreateInput = serde_json::from_value(json!({
        "content": "hello",
        "noteId": 42,
        "parentId": 7,
        "guestName": "guest"
    }))
    .expect("comment create input");
    assert_eq!(create.content, "hello");
    assert_eq!(create.note_id, 42);
    assert_eq!(create.parent_id, Some(7));
    assert_eq!(create.guest_name.as_deref(), Some("guest"));

    let list: LegacyCommentListInput =
        serde_json::from_value(json!({"noteId":42})).expect("comment list input");
    assert_eq!(list.page, 1);
    assert_eq!(list.size, 20);
    assert_eq!(list.order_by, "desc");

    assert_eq!(comments["procedures"]["create"]["returns"], true);
    assert_eq!(comments["procedures"]["delete"]["returns"]["success"], true);
}
