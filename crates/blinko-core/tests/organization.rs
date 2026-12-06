use blinko_core::domain::organization::{OrganizationOptions, append_tags, parse_result};
fn options() -> OrganizationOptions {
    OrganizationOptions {
        tags: true,
        summary: true,
    }
}
#[test]
fn strict_bounded_suggestions() {
    let result = parse_result(
        r##"{"tags":["工作/Rust","工作/Rust"],"summary":"摘要"}"##,
        options(),
    )
    .unwrap();
    assert_eq!(result.tags, vec!["工作/Rust"]);
    for text in [
        r#"{"tags":[],"summary":"ok","command":"delete"}"#,
        r#"```json {} ```"#,
        r#"{"tags":["bad tag"],"summary":""}"#,
        r#"{"tags":["x//y"],"summary":""}"#,
        r#"{"tags":["[click](url)"],"summary":""}"#,
    ] {
        assert!(parse_result(text, options()).is_err(), "{text}");
    }
    for (tags, summary) in [
        (vec!["a".repeat(65)], String::new()),
        ((0..6).map(|n| format!("t{n}")).collect(), String::new()),
        (vec![], "文".repeat(601)),
    ] {
        assert!(
            parse_result(
                &serde_json::json!({"tags":tags,"summary":summary}).to_string(),
                options()
            )
            .is_err()
        );
    }
    assert!(
        parse_result(
            r#"{"tags":["a"],"summary":"text"}"#,
            OrganizationOptions {
                tags: false,
                summary: true
            }
        )
        .is_err()
    );
}
#[test]
fn append_is_explicit_non_destructive_and_roundtrips() {
    let original = "正文 #已有\n```\n#代码\n```";
    assert_eq!(
        append_tags(original, &["已有".into(), "工作/Rust".into()]).unwrap(),
        format!("{original}\n\n#工作/Rust")
    );
    assert_eq!(append_tags(original, &["已有".into()]).unwrap(), original);
    assert!(append_tags("unterminated\n```\ntext", &["x".into()]).is_err());
    assert!(append_tags("hello", &["<script>".into()]).is_err());
}
