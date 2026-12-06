use serde_json::Value;

const FIXTURE: &str = include_str!("../../../fixtures/notes/legacy-notes-core.json");

#[test]
fn frozen_notes_core_fixture_captures_legacy_type_sentinel() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("notes compatibility fixture");

    assert_eq!(fixture["upsert_type_sentinel"]["input_default"], -1);
    assert_eq!(
        fixture["upsert_type_sentinel"]["create"]["behavior"],
        "persist_input_value"
    );
    assert_eq!(
        fixture["upsert_type_sentinel"]["update"]["minus_one_behavior"],
        "omit_type_update"
    );
    assert_eq!(
        fixture["list_type_sentinel"]["minus_one_behavior"],
        "omit_type_filter"
    );
}

#[test]
fn frozen_notes_core_fixture_captures_history_and_ordering() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("notes compatibility fixture");

    assert_eq!(
        fixture["history"]["trigger"],
        "content_supplied_and_changed"
    );
    assert_eq!(fixture["history"]["first_version"], 1);
    assert_eq!(
        fixture["list_order"],
        serde_json::json!(["isTop DESC", "sortOrder ASC", "updatedAt or createdAt"])
    );
}
