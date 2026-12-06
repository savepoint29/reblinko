use blinko_core::domain::agent_execution::{
    AgentRemoteToolRef, AgentToolSelection, normalize_tool_selection,
};
#[test]
fn tool_identity_is_order_independent_but_duplicates_are_invalid() {
    let a = AgentToolSelection {
        builtin: vec!["notes.get".into(), "notes.search".into()],
        remote: vec![AgentRemoteToolRef {
            server_id: 2,
            revision: 1,
            name: "tool".into(),
            fingerprint: "abc".into(),
        }],
    };
    let mut b = a.clone();
    b.builtin.reverse();
    assert_eq!(
        normalize_tool_selection(a.clone()).unwrap(),
        normalize_tool_selection(b).unwrap()
    );
    let mut duplicate = a;
    duplicate.builtin.push("notes.get".into());
    assert!(normalize_tool_selection(duplicate).is_err());
}
#[test]
fn remote_selection_cannot_exceed_two_services_or_twelve_tools() {
    let mut tools = AgentToolSelection {
        builtin: vec!["notes.search".into()],
        remote: vec![],
    };
    for server_id in 1..=3 {
        tools.remote.push(AgentRemoteToolRef {
            server_id,
            revision: 1,
            name: "tool".into(),
            fingerprint: "abc".into(),
        });
    }
    assert!(normalize_tool_selection(tools).is_err());
}
