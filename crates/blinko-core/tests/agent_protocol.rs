use blinko_core::{
    application::agent::{machine::AgentMachine, tools::builtin_tool_definitions},
    domain::agent::{AgentAction, AgentFinishReason, AgentRound, AgentToolCall},
};
use serde_json::json;

fn round(calls: Vec<AgentToolCall>) -> AgentRound {
    AgentRound {
        content: String::new(),
        reasoning: String::new(),
        calls,
        finish_reason: AgentFinishReason::ToolCalls,
        usage: Default::default(),
    }
}
fn call(id: &str, name: &str, arguments: serde_json::Value) -> AgentToolCall {
    AgentToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    }
}
#[test]
fn invalid_second_call_causes_zero_dispatch() {
    let mut machine = AgentMachine::new();
    machine.begin_round().unwrap();
    let tools = builtin_tool_definitions();
    assert!(
        machine
            .accept_round(
                round(vec![
                    call("a", "notes_search", json!({"query":"hello"})),
                    call("b", "unknown", json!({}))
                ]),
                &tools
            )
            .is_err()
    );
    // Failed batch must not reserve the valid prefix's signature.
    assert!(matches!(
        machine
            .accept_round(
                round(vec![call("a", "notes_search", json!({"query":"hello"}))]),
                &tools
            )
            .unwrap(),
        AgentAction::Execute(_)
    ));
}
#[test]
fn duplicate_signature_ignores_json_key_order() {
    let mut machine = AgentMachine::new();
    let tools = builtin_tool_definitions();
    machine.begin_round().unwrap();
    machine
        .accept_round(
            round(vec![call(
                "a",
                "notes_get",
                json!({"note_id":1,"offset":0}),
            )]),
            &tools,
        )
        .unwrap();
    machine.begin_round().unwrap();
    assert!(
        machine
            .accept_round(
                round(vec![call(
                    "b",
                    "notes_get",
                    json!({"offset":0,"note_id":1})
                )]),
                &tools
            )
            .is_err()
    );
}
#[test]
fn text_limits_apply_across_rounds() {
    let mut machine = AgentMachine::new();
    machine.begin_round().unwrap();
    machine.account_delta(1024 * 1024, 1024 * 1024).unwrap();
    machine.begin_round().unwrap();
    assert!(machine.account_delta(1, 0).is_err());
}
#[test]
fn sixth_request_must_not_dispatch_more_tools() {
    let mut machine = AgentMachine::new();
    for _ in 0..6 {
        machine.begin_round().unwrap();
    }
    assert!(
        machine
            .accept_round(
                round(vec![call("a", "notes_search", json!({"query":"hello"}))]),
                &builtin_tool_definitions()
            )
            .is_err()
    );
    assert!(machine.begin_round().is_err());
}

#[test]
fn usage_snapshots_are_not_increments() {
    use blinko_core::{application::agent::usage::AgentUsageAccumulator, domain::ai::AiUsage};
    let mut sum = AgentUsageAccumulator::new();
    let mut usage = AiUsage::default();
    usage.input_tokens = Some(10);
    usage.output_tokens = Some(2);
    sum.observe(1, usage);
    usage.output_tokens = Some(5);
    sum.observe(1, usage);
    sum.observe(2, usage);
    assert_eq!(sum.total().input_tokens, Some(20));
    assert_eq!(sum.total().output_tokens, Some(10));
    assert_eq!(sum.total().total_tokens, None);
}

#[test]
fn fragmented_calls_are_complete_before_execution() {
    use blinko_core::{
        application::agent::round::AgentRoundAssembler, domain::agent::AgentProviderEvent,
    };
    let mut assembler = AgentRoundAssembler::new();
    assert!(
        assembler
            .push(AgentProviderEvent::ToolCallDelta {
                index: 0,
                id: Some("call".into()),
                name: Some("notes_".into()),
                arguments: "{\"query\":\"你".into()
            })
            .unwrap()
            .is_none()
    );
    assert!(
        assembler
            .push(AgentProviderEvent::ToolCallDelta {
                index: 0,
                id: Some("_1".into()),
                name: Some("search".into()),
                arguments: "好\"}".into()
            })
            .unwrap()
            .is_none()
    );
    let complete = assembler
        .push(AgentProviderEvent::RoundEnd(AgentFinishReason::ToolCalls))
        .unwrap()
        .unwrap();
    assert_eq!(
        complete.calls,
        vec![call("call_1", "notes_search", json!({"query":"你好"}))]
    );
    assert!(
        assembler
            .push(AgentProviderEvent::TextDelta("late".into()))
            .is_err()
    );
}

#[test]
fn malformed_arguments_never_produce_a_round() {
    use blinko_core::{
        application::agent::round::AgentRoundAssembler, domain::agent::AgentProviderEvent,
    };
    let mut assembler = AgentRoundAssembler::new();
    assembler
        .push(AgentProviderEvent::ToolCallDelta {
            index: 0,
            id: Some("a".into()),
            name: Some("notes_search".into()),
            arguments: "{".into(),
        })
        .unwrap();
    assert!(
        assembler
            .push(AgentProviderEvent::RoundEnd(AgentFinishReason::ToolCalls))
            .is_err()
    );
}

#[test]
fn limits_and_context_include_schema_results_reasoning() {
    use blinko_core::{
        application::agent::context::{AgentHistoryTurn, prepare_agent_request},
        domain::{
            agent::AgentMessage,
            ai_catalog::{ModelBudget, ModelSelection},
            conversations::GenerationParameters,
        },
    };
    let selection = ModelSelection {
        provider_id: None,
        model_id: None,
        provider_name: "p".into(),
        model_label: "m".into(),
        model: "m".into(),
        protocol: "openai-compatible".into(),
        configuration_revision: None,
        budget: ModelBudget {
            context_window: 4096,
            default_output_tokens: 123,
            max_output_tokens: 512,
        },
    };
    let current = vec![AgentMessage::User("hello".into())];
    let tools = builtin_tool_definitions();
    let prepared = prepare_agent_request(
        &selection,
        &[],
        &current,
        &tools,
        &GenerationParameters::default(),
    )
    .unwrap();
    assert_eq!(prepared.request.max_output_tokens, 123);
    let huge = AgentMessage::Assistant {
        content: "old".repeat(5000),
        reasoning: String::new(),
        calls: vec![],
    };
    let history = vec![AgentHistoryTurn {
        source_run_id: None,
        messages: vec![AgentMessage::User("old".into()), huge],
        complete: true,
    }];
    let prepared = prepare_agent_request(
        &selection,
        &history,
        &current,
        &tools,
        &GenerationParameters::default(),
    )
    .unwrap();
    assert!(prepared.trimmed);
    assert!(prepared.retained_history_indices.is_empty());
    assert_eq!(prepared.request.messages, current);
    let chain = vec![AgentMessage::Assistant {
        content: String::new(),
        reasoning: "r".repeat(15000),
        calls: vec![],
    }];
    assert!(
        prepare_agent_request(
            &selection,
            &[],
            &chain,
            &tools,
            &GenerationParameters::default()
        )
        .is_err()
    );
    let mut huge_tools = tools;
    huge_tools[0].input_schema = json!({"description":"x".repeat(15000)});
    assert!(
        prepare_agent_request(
            &selection,
            &[],
            &current,
            &huge_tools,
            &GenerationParameters::default()
        )
        .is_err()
    );
}

#[test]
fn eight_calls_are_allowed_but_ninth_is_rejected() {
    let mut machine = AgentMachine::new();
    let tools = builtin_tool_definitions();
    machine.begin_round().unwrap();
    let calls = (0..8)
        .map(|n| {
            call(
                &format!("c{n}"),
                "notes_search",
                json!({"query":format!("q{n}")}),
            )
        })
        .collect();
    assert!(matches!(
        machine.accept_round(round(calls), &tools).unwrap(),
        AgentAction::Execute(_)
    ));
    machine.begin_round().unwrap();
    assert!(
        machine
            .accept_round(
                round(vec![call("ninth", "notes_search", json!({"query":"new"}))]),
                &tools
            )
            .is_err()
    );
}
#[test]
fn local_arguments_reject_extra_fields_and_oversized_body() {
    let tools = builtin_tool_definitions();
    for arguments in [
        json!({"content":"ok","isShare":true}),
        json!({"content":"x".repeat(12289)}),
    ] {
        let mut machine = AgentMachine::new();
        machine.begin_round().unwrap();
        assert!(
            machine
                .accept_round(round(vec![call("c", "notes_create", arguments)]), &tools)
                .is_err()
        );
    }
}
