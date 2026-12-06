use blinko_core::{
    application::{
        ai_budget::{apply_request_budget, effective_output},
        conversations::{build_conversation_request, build_conversation_request_with_budget},
    },
    domain::{
        ai::{AiContentPart, AiMessage, AiRequest, AiRole},
        ai_catalog::ModelBudget,
        conversations::{ConversationMode, GenerationParameters, HistoryTurn},
        rag::RagSource,
    },
};
fn small() -> ModelBudget {
    ModelBudget {
        context_window: 4096,
        default_output_tokens: 1024,
        max_output_tokens: 2048,
    }
}
fn large() -> ModelBudget {
    ModelBudget {
        context_window: 262144,
        default_output_tokens: 16384,
        max_output_tokens: 16384,
    }
}
#[test]
fn effective_output_uses_model_default_and_rejects_invalid_limits() {
    assert_eq!(effective_output(&small(), None).unwrap(), 1024);
    assert_eq!(effective_output(&small(), Some(1)).unwrap(), 1);
    assert_eq!(effective_output(&small(), Some(2048)).unwrap(), 2048);
    assert!(effective_output(&small(), Some(0)).is_err());
    assert!(effective_output(&small(), Some(2049)).is_err());
    assert_eq!(effective_output(&large(), None).unwrap(), 16384);
    let mut invalid = small();
    invalid.context_window = 4095;
    assert!(effective_output(&invalid, None).is_err());
}
#[test]
fn fixed_request_boundary_reserves_effective_output_without_truncation() {
    // (4096 - 1024)*90% =2764 estimated tokens; each text adds8 tokens.
    let text = "x".repeat((2764 - 8) * 3);
    let mut request = AiRequest::new("m", vec![AiMessage::text(AiRole::User, text.clone())]);
    apply_request_budget(&mut request, &small()).unwrap();
    assert_eq!(request.max_output_tokens, Some(1024));
    let mut over = AiRequest::new("m", vec![AiMessage::text(AiRole::User, text.clone() + "x")]);
    assert!(apply_request_budget(&mut over, &small()).is_err());
    let mut reserve = AiRequest::new("m", vec![AiMessage::text(AiRole::User, text.clone())]);
    reserve.max_output_tokens = Some(2048);
    assert!(apply_request_budget(&mut reserve, &small()).is_err());
    let unchanged = match &reserve.messages[0].content[0] {
        AiContentPart::Text { text } => text,
        _ => panic!("expected text"),
    };
    assert_eq!(unchanged, &text);
    let mut wide = AiRequest::new("m", vec![AiMessage::text(AiRole::User, text)]);
    apply_request_budget(&mut wide, &large()).unwrap();
    assert_eq!(wide.max_output_tokens, Some(16384));
}
#[test]
fn conversation_budget_keeps_recent_complete_turns_and_current_question() {
    let history = vec![
        HistoryTurn {
            question: "q".repeat(8000),
            answer: "a".repeat(8000),
            complete: true,
        },
        HistoryTurn {
            question: "recent question".into(),
            answer: "recent complete answer".into(),
            complete: true,
        },
        HistoryTurn {
            question: "failed question".into(),
            answer: "partial".repeat(10000),
            complete: false,
        },
    ];
    let p = build_conversation_request_with_budget(
        "m".into(),
        ConversationMode::Chat,
        &history,
        "latest question",
        &[],
        GenerationParameters::default(),
        small(),
    )
    .unwrap();
    assert!(p.context_trimmed);
    assert_eq!(p.request.messages.len(), 4);
    assert_eq!(p.request.max_output_tokens, Some(1024));
    let texts = p
        .request
        .messages
        .iter()
        .map(|m| match &m.content[0] {
            AiContentPart::Text { text } => text.as_str(),
            _ => panic!("expected text"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        &texts[1..],
        &[
            "recent question",
            "recent complete answer",
            "latest question"
        ]
    );
    let legacy = build_conversation_request(
        "m".into(),
        ConversationMode::Chat,
        &[],
        "question",
        &[],
        GenerationParameters::default(),
    )
    .unwrap();
    assert_eq!(legacy.request.max_output_tokens, Some(2048));
}
#[test]
fn fixed_question_and_notes_overflow_reject_instead_of_silent_truncation() {
    let question = "q".repeat(16000);
    assert!(
        build_conversation_request_with_budget(
            "m".into(),
            ConversationMode::Chat,
            &[],
            &question,
            &[],
            GenerationParameters::default(),
            small()
        )
        .is_err()
    );
    assert!(
        build_conversation_request_with_budget(
            "m".into(),
            ConversationMode::Chat,
            &[],
            &question,
            &[],
            GenerationParameters::default(),
            large()
        )
        .is_ok()
    );
    let source = RagSource {
        note_id: 1,
        chunk_index: 0,
        content: "A".repeat(15000),
        distance: 0.2,
    };
    assert!(
        build_conversation_request_with_budget(
            "m".into(),
            ConversationMode::Notes,
            &[],
            "what",
            std::slice::from_ref(&source),
            GenerationParameters::default(),
            small()
        )
        .is_err()
    );
    let wide = build_conversation_request_with_budget(
        "m".into(),
        ConversationMode::Notes,
        &[],
        "what",
        std::slice::from_ref(&source),
        GenerationParameters::default(),
        large(),
    )
    .unwrap();
    let text = match &wide.request.messages[0].content[0] {
        AiContentPart::Text { text } => text,
        _ => panic!("expected text"),
    };
    assert!(text.contains(&source.content));
}
