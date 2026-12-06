//! Rejecting malformed range/question calls before any tool effect is the boundary.
use blinko_core::{
    application::agent::{
        machine::AgentMachine,
        tools::{builtin_tool_definitions, validate_builtin_arguments},
    },
    domain::agent::{AgentFinishReason, AgentRound, AgentToolCall},
};
use serde_json::json;

#[test]
fn range_tools_accept_inclusive_leap_dates_and_owned_filter_shapes() {
    for name in ["notes.summarize_range", "notes.stats"] {
        assert!(
            validate_builtin_arguments(
                name,
                &json!({
                    "date_from":"2024-02-29", "date_to":"2024-03-01", "timezone":"Europe/Berlin",
                    "include_archived":true, "types":[0,1,2], "tag_ids":[12,17]
                })
            )
            .is_ok(),
            "{name} should accept a valid explicit range"
        );
    }
    let names: Vec<_> = builtin_tool_definitions()
        .into_iter()
        .map(|x| x.name)
        .collect();
    assert!(names.iter().any(|n| n == "interaction.ask_user"));
}

#[test]
fn ranges_reject_impossible_dates_reversed_ranges_and_unknown_fields() {
    for args in [
        json!({"date_from":"2023-02-29","date_to":"2023-03-01","timezone":"UTC"}),
        json!({"date_from":"2024-04-31","date_to":"2024-05-01","timezone":"UTC"}),
        json!({"date_from":"2024-05-02","date_to":"2024-05-01","timezone":"UTC"}),
        json!({"date_from":"2024-5-01","date_to":"2024-05-01","timezone":"UTC"}),
        json!({"date_from":"2024-05-01","date_to":"2024-05-01","timezone":""}),
        json!({"date_from":"2024-05-01","date_to":"2024-05-01","timezone":"UTC","owner":2}),
        json!({"date_from":"2024-05-01","date_to":"2024-05-01","timezone":"UTC","types":[7]}),
        json!({"date_from":"2024-05-01","date_to":"2024-05-01","timezone":"UTC","tag_ids":[0]}),
    ] {
        assert!(
            validate_builtin_arguments("notes.stats", &args).is_err(),
            "{args}"
        );
    }
}

#[test]
fn questions_accept_plain_text_and_unicode_with_bounded_optional_choices() {
    assert!(
        validate_builtin_arguments(
            "interaction.ask_user",
            &json!({"question":"你想总结哪个月份？"})
        )
        .is_ok()
    );
    assert!(
        validate_builtin_arguments(
            "interaction.ask_user",
            &json!({"question":"选择范围", "options":["今年","去年"]})
        )
        .is_ok()
    );
    for args in [
        json!({"question":" "}),
        json!({"question":"哪条？","options":["A"]}),
        json!({"question":"哪条？","options":["A","A"]}),
        json!({"question":"哪条？","options":["A"," "]}),
        json!({"question":"哪条？","approve":true}),
        json!({"question":"字".repeat(501)}),
    ] {
        assert!(
            validate_builtin_arguments("interaction.ask_user", &args).is_err(),
            "{args}"
        );
    }
}
fn round(calls: Vec<AgentToolCall>) -> AgentRound {
    AgentRound {
        content: String::new(),
        reasoning: String::new(),
        calls,
        finish_reason: AgentFinishReason::ToolCalls,
        usage: Default::default(),
    }
}
fn ask(id: &str, question: &str) -> AgentToolCall {
    AgentToolCall {
        id: id.into(),
        name: "interaction_ask_user".into(),
        arguments: json!({"question":question}),
    }
}
#[test]
fn a_question_must_be_the_only_call_and_cannot_repeat_forever() {
    let tools = builtin_tool_definitions();
    let mut machine = AgentMachine::new();
    machine.begin_round().unwrap();
    assert!(
        machine
            .accept_round(
                round(vec![
                    ask("q1", "哪年？"),
                    AgentToolCall {
                        id: "s1".into(),
                        name: "notes_search".into(),
                        arguments: json!({"query":"work"})
                    }
                ]),
                &tools
            )
            .is_err()
    );
    assert!(
        machine
            .accept_round(round(vec![ask("q1", "哪年？")]), &tools)
            .is_ok()
    );
    machine.begin_round().unwrap();
    assert!(
        machine
            .accept_round(round(vec![ask("q2", "哪个标签？")]), &tools)
            .is_ok()
    );
    machine.begin_round().unwrap();
    assert!(
        machine
            .accept_round(round(vec![ask("q3", "什么主题？")]), &tools)
            .is_err()
    );
}

#[test]
fn all_seven_builtins_are_selectable_but_combined_catalog_is_bounded() {
    use blinko_core::domain::agent_execution::{
        AgentRemoteToolRef, AgentToolSelection, normalize_tool_selection,
    };
    let mut selection = AgentToolSelection {
        builtin: builtin_tool_definitions()
            .iter()
            .map(|t| t.name.clone())
            .collect(),
        remote: vec![],
    };
    assert!(normalize_tool_selection(selection.clone()).is_ok());
    for n in 0..10 {
        selection.remote.push(AgentRemoteToolRef {
            server_id: 1,
            revision: 1,
            name: format!("tool{n}"),
            fingerprint: "abc".into(),
        });
    }
    assert!(normalize_tool_selection(selection).is_err());
}
#[test]
fn calendar_months_and_answer_boundaries_are_not_byte_counts() {
    use blinko_core::domain::insights::{AgentAnswerInput, NoteRangeFilter};
    let filter: NoteRangeFilter = serde_json::from_value(
        json!({"date_from":"2016-01-01","date_to":"2025-12-31","timezone":"UTC"}),
    )
    .unwrap();
    assert_eq!(filter.month_count().unwrap(), 120);
    let mut answer = AgentAnswerInput {
        request_id: uuid::Uuid::new_v4(),
        expected_version: 1,
        answer: "字".repeat(2000),
    };
    assert!(answer.validate().is_ok());
    answer.answer.push('字');
    assert!(answer.validate().is_err());
}
