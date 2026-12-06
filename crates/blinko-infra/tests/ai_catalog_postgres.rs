use blinko_core::{AppError, domain::ai_catalog::*};
use blinko_infra::{
    ai::{
        catalog,
        config::{self, ProviderConfig},
    },
    config::AppConfig,
    postgres::Database,
};
use std::collections::HashMap;
use uuid::Uuid;
async fn fixture() -> Database {
    let mut c = AppConfig::from_env().unwrap();
    c.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&c).await.unwrap();
    db.migrate().await.unwrap();
    sqlx::query("DELETE FROM config WHERE key IN ('p_ai.catalog.v1','p6.ai.provider.v1') AND \"userId\" IS NULL").execute(db.pool()).await.unwrap();
    let old = ProviderConfig {
        enabled: true,
        protocol: "openai-compatible".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "old-model".into(),
        api_key: "old-fixture-key".into(),
        timeout_ms: 5000,
    };
    sqlx::query("INSERT INTO config(key,config) VALUES('p6.ai.provider.v1',$1)")
        .bind(serde_json::to_value(old).unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    db
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn bootstrap_old_config_once() {
    let db = fixture().await;
    catalog::initialize(db.pool()).await.unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert_eq!(c.definition.revision, 1);
    let resolved = catalog::resolve(&c, AiFeature::Chat, None).unwrap();
    assert_eq!(resolved.provider.api_key, "old-fixture-key");
    assert_eq!(resolved.provider.model, "old-model");
    catalog::initialize(db.pool()).await.unwrap();
    let second = catalog::load(db.pool()).await.unwrap();
    assert_eq!(second.definition.revision, 1);
    assert_eq!(second.definition.defaults.chat, c.definition.defaults.chat);
    let ids = &c.definition.defaults;
    assert_eq!(ids.chat, ids.writing);
    assert_eq!(ids.chat, ids.notes);
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn save_revision_and_key_semantics() {
    let db = fixture().await;
    catalog::initialize(db.pool()).await.unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    let p = c.definition.providers[0].id;
    let saved = catalog::save(db.pool(), 1, c.definition.clone(), HashMap::new())
        .await
        .unwrap();
    assert_eq!(saved.revision, 2);
    assert!(matches!(
        catalog::save(
            db.pool(),
            1,
            c.definition,
            HashMap::from([(p, Some("must-not-write".into()))])
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let c = catalog::load(db.pool()).await.unwrap();
    assert_eq!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .api_key,
        "old-fixture-key"
    );
    let saved = catalog::save(db.pool(), 2, c.definition, HashMap::from([(p, None)]))
        .await
        .unwrap();
    assert_eq!(saved.revision, 3);
    let c = catalog::load(db.pool()).await.unwrap();
    assert_eq!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .api_key,
        "old-fixture-key"
    );
    catalog::save(
        db.pool(),
        3,
        c.definition,
        HashMap::from([(p, Some(String::new()))]),
    )
    .await
    .unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .api_key
            .is_empty()
    );
    let mut bad = c.definition.clone();
    bad.providers[0].base_url = "https://user:secret@example.com/v1".into();
    assert!(
        catalog::save(db.pool(), 4, bad, HashMap::new())
            .await
            .is_err()
    );
    assert_eq!(
        catalog::load(db.pool()).await.unwrap().definition.revision,
        4
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn legacy_put_preserves_catalog() {
    let db = fixture().await;
    catalog::initialize(db.pool()).await.unwrap();
    let mut c = catalog::load(db.pool()).await.unwrap().definition;
    let mut p = c.providers[0].clone();
    p.id = Uuid::new_v4();
    p.name = "Other provider".into();
    c.providers.push(p.clone());
    let mut m = c.models[0].clone();
    m.id = Uuid::new_v4();
    m.provider_id = p.id;
    m.model = "writer-model".into();
    c.models.push(m.clone());
    c.defaults.writing = Some(m.id);
    catalog::save(
        db.pool(),
        1,
        c,
        HashMap::from([(p.id, Some("writer-key".into()))]),
    )
    .await
    .unwrap();
    let mut old = config::load(db.pool()).await.unwrap();
    old.model = "new-chat-model".into();
    old.base_url = "http://127.0.0.1:19/v1".into();
    config::update(db.pool(), old, None).await.unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert_eq!(c.definition.revision, 3);
    assert_eq!(c.definition.models.len(), 2);
    assert_eq!(c.definition.defaults.writing, Some(m.id));
    assert_eq!(
        catalog::resolve(&c, AiFeature::Writing, None)
            .unwrap()
            .provider
            .api_key,
        "writer-key"
    );
    assert_eq!(
        catalog::resolve(&c, AiFeature::Writing, None)
            .unwrap()
            .provider
            .model,
        "writer-model"
    );
    assert_eq!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .model,
        "new-chat-model"
    );
    assert_eq!(
        config::load(db.pool()).await.unwrap().api_key,
        "old-fixture-key"
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn concurrent_legacy_and_catalog_writes() {
    let db = fixture().await;
    catalog::initialize(db.pool()).await.unwrap();
    let c = catalog::load(db.pool()).await.unwrap().definition;
    let (a, b) = tokio::join!(
        catalog::save(db.pool(), 1, c.clone(), HashMap::new()),
        catalog::save(db.pool(), 1, c.clone(), HashMap::new())
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let mut legacy = config::load(db.pool()).await.unwrap();
    legacy.model = "racing-legacy".into();
    let current = catalog::load(db.pool()).await.unwrap().definition;
    let (legacy_result, new_result) = tokio::join!(
        config::update(db.pool(), legacy, None),
        catalog::save(db.pool(), 2, current, HashMap::new())
    );
    assert!(legacy_result.is_ok());
    let c = catalog::load(db.pool()).await.unwrap();
    assert_eq!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .model,
        "racing-legacy"
    );
    assert_eq!(
        c.definition.revision,
        if new_result.is_ok() { 4 } else { 3 }
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn provider_id_never_inherits_deleted_secret() {
    let db = fixture().await;
    catalog::initialize(db.pool()).await.unwrap();
    let mut c = catalog::load(db.pool()).await.unwrap().definition;
    let old_id = c.providers[0].id;
    let new_id = Uuid::new_v4();
    c.providers[0].id = new_id;
    c.models[0].provider_id = new_id;
    catalog::save(db.pool(), 1, c, HashMap::new())
        .await
        .unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .api_key
            .is_empty()
    );
    let mut definition = c.definition;
    definition.providers[0].id = old_id;
    definition.models[0].provider_id = old_id;
    catalog::save(db.pool(), 2, definition, HashMap::new())
        .await
        .unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .api_key
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn disabled_empty_bootstrap_is_editable_and_stays_saved() {
    let db = fixture().await;
    sqlx::query("UPDATE config SET config=jsonb_set(jsonb_set(config::jsonb,'{enabled}','false'),'{model}','\"\"') WHERE key='p6.ai.provider.v1'").execute(db.pool()).await.unwrap();
    catalog::initialize(db.pool()).await.unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert!(!c.definition.enabled);
    assert!(c.definition.models.is_empty());
    assert!(catalog::resolve(&c, AiFeature::Chat, None).is_err());
    let mut old = config::load(db.pool()).await.unwrap();
    assert!(old.model.is_empty());
    assert_eq!(old.api_key, "old-fixture-key");
    old.enabled = true;
    old.model = "first-configured-model".into();
    config::update(db.pool(), old, None).await.unwrap();
    catalog::initialize(db.pool()).await.unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert_eq!(c.definition.revision, 2);
    assert_eq!(c.definition.defaults.chat, c.definition.defaults.notes);
    assert_eq!(c.definition.defaults.chat, c.definition.defaults.writing);
    assert_eq!(
        catalog::resolve(&c, AiFeature::Chat, None)
            .unwrap()
            .provider
            .model,
        "first-configured-model"
    );
    let mut old = config::load(db.pool()).await.unwrap();
    old.enabled = false;
    old.model = String::new();
    config::update(db.pool(), old, None).await.unwrap();
    assert!(config::load(db.pool()).await.unwrap().model.is_empty());
    assert!(
        catalog::resolve(
            &catalog::load(db.pool()).await.unwrap(),
            AiFeature::Chat,
            None
        )
        .is_err()
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn disabled_or_unknown_requested_model_does_not_fallback() {
    let db = fixture().await;
    catalog::initialize(db.pool()).await.unwrap();
    let mut c = catalog::load(db.pool()).await.unwrap().definition;
    let mut disabled = c.models[0].clone();
    disabled.id = Uuid::new_v4();
    disabled.enabled = false;
    let id = disabled.id;
    c.models.push(disabled);
    catalog::save(db.pool(), 1, c, HashMap::new())
        .await
        .unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert!(catalog::resolve(&c, AiFeature::Chat, Some(id)).is_err());
    assert!(catalog::resolve(&c, AiFeature::Chat, Some(Uuid::new_v4())).is_err());
    assert!(catalog::resolve_for_test(&c, id).is_ok());
    let mut c = c.definition;
    c.enabled = false;
    catalog::save(db.pool(), 2, c, HashMap::new())
        .await
        .unwrap();
    let c = catalog::load(db.pool()).await.unwrap();
    assert!(catalog::resolve(&c, AiFeature::Writing, None).is_err());
    assert!(catalog::resolve_for_test(&c, id).is_ok());
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn absent_chat_legacy_round_trip_preserves_unrelated_provider_and_key() {
    let db = fixture().await;
    catalog::initialize(db.pool()).await.unwrap();
    let mut c = catalog::load(db.pool()).await.unwrap().definition;
    let mut unrelated = c.providers[0].clone();
    unrelated.id = Uuid::new_v4();
    unrelated.name = "Unrelated provider".into();
    unrelated.base_url = "http://127.0.0.1:19/v1".into();
    c.enabled = false;
    c.models.clear();
    c.defaults = AiDefaults::default();
    c.providers = vec![unrelated.clone()];
    catalog::save(
        db.pool(),
        1,
        c,
        HashMap::from([(unrelated.id, Some("unrelated-key".into()))]),
    )
    .await
    .unwrap();
    let projected = config::load(db.pool()).await.unwrap();
    let mut input = projected.clone();
    input.model = "legacy-draft".into();
    let saved = config::update(db.pool(), input, None).await.unwrap();
    let current = catalog::load(db.pool()).await.unwrap();
    let kept = current
        .definition
        .providers
        .iter()
        .find(|p| p.id == unrelated.id)
        .unwrap();
    assert_eq!(
        kept.base_url, unrelated.base_url,
        "legacy PUT must not overwrite an unrelated endpoint"
    );
    assert_eq!(kept.name, unrelated.name);
    assert!(
        projected.model.is_empty(),
        "no deleted model may reappear through legacy GET"
    );
    assert!(
        projected.api_key.is_empty(),
        "no stale key may be projected without a chat or dedicated draft"
    );
    assert!(
        saved.api_key.is_empty(),
        "new legacy provider cannot borrow unrelated key"
    );
    let model = current
        .definition
        .models
        .iter()
        .find(|m| Some(m.id) == current.definition.defaults.chat)
        .unwrap();
    assert_ne!(model.provider_id, unrelated.id);
    assert_eq!(current.definition.providers.len(), 2);
    // Prove the unrelated secret survived, not just its public has-key flag.
    let mut definition = current.definition;
    definition.models.push(AiModelDefinition {
        id: Uuid::new_v4(),
        provider_id: unrelated.id,
        label: "Unrelated model".into(),
        model: "unrelated-model".into(),
        enabled: true,
        budget: ModelBudget::default(),
    });
    let id = definition.models.last().unwrap().id;
    catalog::save(db.pool(), definition.revision, definition, HashMap::new())
        .await
        .unwrap();
    let resolved = catalog::resolve_for_test(&catalog::load(db.pool()).await.unwrap(), id).unwrap();
    assert_eq!(resolved.provider.api_key, "unrelated-key");
    assert_eq!(resolved.provider.base_url, unrelated.base_url);
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn incomplete_legacy_draft_uses_current_catalog_and_loses_provenance_after_setup() {
    let db = fixture().await;
    sqlx::query("UPDATE config SET config=jsonb_set(jsonb_set(config::jsonb,'{enabled}','false'),'{model}','\"\"') WHERE key='p6.ai.provider.v1'").execute(db.pool()).await.unwrap();
    catalog::initialize(db.pool()).await.unwrap();
    let mut c = catalog::load(db.pool()).await.unwrap().definition;
    let original = c.providers[0].id;
    c.providers[0].base_url = "http://127.0.0.1:29/v1".into();
    catalog::save(
        db.pool(),
        1,
        c,
        HashMap::from([(original, Some("current-draft-key".into()))]),
    )
    .await
    .unwrap();
    let mut projected = config::load(db.pool()).await.unwrap();
    assert_eq!(
        projected.base_url, "http://127.0.0.1:29/v1",
        "blank bootstrap projects current draft rather than stale P6"
    );
    assert_eq!(projected.api_key, "current-draft-key");
    projected.enabled = true;
    projected.model = "first-model".into();
    config::update(db.pool(), projected, None).await.unwrap();
    let current = catalog::load(db.pool()).await.unwrap();
    assert_eq!(current.definition.providers.len(), 1);
    assert_eq!(
        catalog::resolve(&current, AiFeature::Chat, None)
            .unwrap()
            .provider
            .api_key,
        "current-draft-key"
    );
    // A formerly configured provider is not an incomplete legacy draft anymore.
    let mut c = current.definition;
    c.enabled = false;
    c.models.clear();
    c.defaults = AiDefaults::default();
    catalog::save(db.pool(), c.revision, c, HashMap::new())
        .await
        .unwrap();
    let mut input = config::load(db.pool()).await.unwrap();
    assert!(input.api_key.is_empty());
    // Repeated blank legacy saves reuse only their newly dedicated draft.
    config::update(db.pool(), input.clone(), None)
        .await
        .unwrap();
    config::update(db.pool(), input.clone(), None)
        .await
        .unwrap();
    input.model = "new-legacy-model".into();
    config::update(db.pool(), input, None).await.unwrap();
    let current = catalog::load(db.pool()).await.unwrap();
    assert_eq!(current.definition.providers.len(), 2);
    assert_ne!(current.definition.models[0].provider_id, original);
    assert_eq!(
        current
            .definition
            .providers
            .iter()
            .find(|p| p.id == original)
            .unwrap()
            .base_url,
        "http://127.0.0.1:29/v1"
    );
    assert!(config::load(db.pool()).await.unwrap().api_key.is_empty());
}
