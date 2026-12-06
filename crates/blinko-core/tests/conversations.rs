use blinko_core::application::conversations::{
    build_conversation_request, validate_input, validate_title,
};
use blinko_core::domain::conversations::*;
#[test]
fn input_and_title_unicode_limits() {
    assert!(validate_title(&"界".repeat(200)).is_ok());
    assert!(validate_title(&"界".repeat(201)).is_err());
    assert!(validate_input(&"界".repeat(16000), ConversationMode::Chat).is_ok());
    assert!(validate_input(&"界".repeat(16001), ConversationMode::Chat).is_err());
    assert!(validate_input(&"界".repeat(4001), ConversationMode::Notes).is_err());
    assert!(validate_input(" \n ", ConversationMode::Chat).is_err());
}
#[test]
fn context_keeps_complete_turns_and_latest_question() {
    let history = vec![
        HistoryTurn {
            question: "first".into(),
            answer: "answer".into(),
            complete: true,
        },
        HistoryTurn {
            question: "failed".into(),
            answer: "partial".into(),
            complete: false,
        },
    ];
    let r = build_conversation_request(
        "model".into(),
        ConversationMode::Chat,
        &history,
        "latest",
        &[],
        GenerationParameters::default(),
    )
    .unwrap();
    let text = format!("{:?}", r.request.messages);
    assert!(text.contains("first") && text.contains("answer") && text.contains("latest"));
    assert!(!text.contains("failed") && !text.contains("partial"));
}
#[test]
fn context_rejects_fixed_overflow() {
    let sources = vec![blinko_core::domain::rag::RagSource {
        note_id: 1,
        chunk_index: 0,
        content: "界".repeat(50000),
        distance: 0.0,
    }];
    assert!(
        build_conversation_request(
            "m".into(),
            ConversationMode::Notes,
            &[],
            "q",
            &sources,
            GenerationParameters::default()
        )
        .is_err()
    );
    let history = vec![HistoryTurn {
        question: "q".into(),
        answer: "x".repeat(100000),
        complete: true,
    }];
    let r = build_conversation_request(
        "m".into(),
        ConversationMode::Chat,
        &history,
        "latest",
        &[],
        GenerationParameters::default(),
    )
    .unwrap();
    assert!(r.context_trimmed);
    assert_eq!(r.request.messages.len(), 2);
}
