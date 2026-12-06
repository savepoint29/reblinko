use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LegacyWebhookBody<'a> {
    data: &'a Value,
    webhook_type: &'a str,
    activity_type: &'a str,
}

pub fn serialize_legacy_webhook(
    data: &Value,
    webhook_type: &str,
    activity_type: &str,
) -> Result<String, serde_json::Error> {
    serde_json::to_string(&LegacyWebhookBody {
        data,
        webhook_type,
        activity_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializer_matches_frozen_legacy_fixture_example() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../fixtures/webhook/legacy-webhook.json"
        ))
        .expect("fixture JSON");
        let example = &fixture["examples"][0];

        let serialized = serialize_legacy_webhook(
            &example["data"],
            example["webhookType"].as_str().expect("webhook type"),
            example["activityType"].as_str().expect("activity type"),
        )
        .expect("serialize webhook");
        let actual: Value = serde_json::from_str(&serialized).expect("serialized JSON");

        assert_eq!(actual, *example);
        assert_eq!(
            serialized,
            r#"{"data":{"content":"synthetic","id":101},"webhookType":"create","activityType":"blinko.note.create"}"#
        );
    }
}
