use blinko_core::domain::ai_catalog::*;
use uuid::Uuid;
fn catalog() -> AiCatalog {
    let p = Uuid::new_v4();
    let m = Uuid::new_v4();
    AiCatalog {
        revision: 1,
        enabled: true,
        providers: vec![AiProviderDefinition {
            id: p,
            name: "Local model server".into(),
            enabled: true,
            protocol: "openai-compatible".into(),
            base_url: "http://127.0.0.1:9/v1".into(),
            timeout_ms: 5000,
        }],
        models: vec![AiModelDefinition {
            id: m,
            provider_id: p,
            label: "Writer".into(),
            model: "fixture-model".into(),
            enabled: true,
            budget: ModelBudget {
                context_window: 16000,
                default_output_tokens: 2048,
                max_output_tokens: 2048,
            },
        }],
        defaults: AiDefaults {
            chat: Some(m),
            writing: Some(m),
            notes: Some(m),
        },
    }
}
#[test]
fn catalog_count_limits_are_inclusive() {
    let mut c = catalog();
    for _ in 1..32 {
        let mut p = c.providers[0].clone();
        p.id = Uuid::new_v4();
        c.providers.push(p);
    }
    for _ in 1..128 {
        let mut m = c.models[0].clone();
        m.id = Uuid::new_v4();
        c.models.push(m);
    }
    assert!(validate_catalog(&c).is_ok());
    let mut extra = c.clone();
    let mut p = extra.providers[0].clone();
    p.id = Uuid::new_v4();
    extra.providers.push(p);
    assert!(validate_catalog(&extra).is_err());
    let mut m = c.models[0].clone();
    m.id = Uuid::new_v4();
    c.models.push(m);
    assert!(validate_catalog(&c).is_err());
}
#[test]
fn catalog_references_and_enabled_defaults_are_enforced() {
    let c = catalog();
    assert!(validate_catalog(&c).is_ok());
    let mut bad = c.clone();
    bad.models[0].provider_id = Uuid::new_v4();
    assert!(validate_catalog(&bad).is_err());
    let mut bad = c.clone();
    bad.defaults.notes = Some(Uuid::new_v4());
    assert!(validate_catalog(&bad).is_err());
    let mut bad = c.clone();
    bad.models.push(bad.models[0].clone());
    assert!(validate_catalog(&bad).is_err());
    let mut bad = c.clone();
    bad.providers.push(bad.providers[0].clone());
    assert!(validate_catalog(&bad).is_err());
    let mut bad = c.clone();
    bad.models[0].enabled = false;
    assert!(validate_catalog(&bad).is_err());
    bad.enabled = false;
    assert!(validate_catalog(&bad).is_ok());
    let mut bad = c.clone();
    bad.providers[0].enabled = false;
    assert!(validate_catalog(&bad).is_err());
    let mut bad = c;
    bad.defaults.chat = None;
    assert!(validate_catalog(&bad).is_err());
    bad.enabled = false;
    assert!(validate_catalog(&bad).is_ok());
}
#[test]
fn catalog_budget_and_text_boundaries() {
    let c = catalog();
    for (window, output) in [(4096, 1), (262144, 16384)] {
        let mut v = c.clone();
        v.models[0].budget = ModelBudget {
            context_window: window,
            default_output_tokens: output,
            max_output_tokens: output,
        };
        assert!(validate_catalog(&v).is_ok());
    }
    for b in [
        ModelBudget {
            context_window: 4095,
            default_output_tokens: 1,
            max_output_tokens: 1,
        },
        ModelBudget {
            context_window: 262145,
            default_output_tokens: 1,
            max_output_tokens: 1,
        },
        ModelBudget {
            context_window: 16000,
            default_output_tokens: 0,
            max_output_tokens: 1,
        },
        ModelBudget {
            context_window: 20000,
            default_output_tokens: 1,
            max_output_tokens: 16385,
        },
        ModelBudget {
            context_window: 4096,
            default_output_tokens: 4096,
            max_output_tokens: 4096,
        },
        ModelBudget {
            context_window: 16000,
            default_output_tokens: 2,
            max_output_tokens: 1,
        },
    ] {
        let mut v = c.clone();
        v.models[0].budget = b;
        assert!(validate_catalog(&v).is_err());
    }
    let mut v = c.clone();
    v.providers[0].name = "界".repeat(100);
    v.models[0].label = "界".repeat(100);
    v.models[0].model = "m".repeat(512);
    assert!(validate_catalog(&v).is_ok());
    v.models[0].model.push('x');
    assert!(validate_catalog(&v).is_err());
    let mut v = c.clone();
    v.providers[0].name = "界".repeat(101);
    assert!(validate_catalog(&v).is_err());
    let mut v = c.clone();
    v.models[0].label = "界".repeat(101);
    assert!(validate_catalog(&v).is_err());
    let mut v = c.clone();
    v.models[0].model = "bad\nmodel".into();
    assert!(validate_catalog(&v).is_err());
    for timeout in [999, 3600001] {
        let mut v = c.clone();
        v.providers[0].timeout_ms = timeout;
        assert!(validate_catalog(&v).is_err());
    }
    for timeout in [1000, 3600000] {
        let mut v = c.clone();
        v.providers[0].timeout_ms = timeout;
        assert!(validate_catalog(&v).is_ok());
    }
}
