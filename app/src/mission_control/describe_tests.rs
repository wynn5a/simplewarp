use serde_json::json;

use super::*;

fn command(command: &str) -> AIAgentActionType {
    AIAgentActionType::RequestCommandOutput {
        command: command.to_owned(),
        is_read_only: None,
        is_risky: None,
        wait_until_completion: false,
        uses_pager: None,
        rationale: None,
    }
}

#[test]
fn one_line_flattens_strips_and_caps() {
    assert_eq!(
        one_line("  fix\n\tthe \u{202E}bug\u{7} ").as_deref(),
        Some("fix the bug")
    );
    assert_eq!(one_line(" \n\u{200B}"), None);
    let capped = one_line(&"é".repeat(10_000)).unwrap();
    assert!(capped.chars().count() <= MAX_LINE_CHARS);
    assert_eq!(first_line("\n \nfirst\nsecond").as_deref(), Some("first"));
}

#[test]
fn long_command_is_shown_whole_and_can_be_approved() {
    let text = format!("echo {}\nrm -rf build", "x".repeat(MAX_DETAIL_CHARS));
    let description = describe_action(&command(&text), None);
    assert_eq!(description.message, "Wants to run");
    assert_eq!(description.detail.as_deref(), Some(text.as_str()));
    assert!(description.is_complete);
}

#[test]
fn command_that_cannot_be_shown_faithfully_cannot_be_approved() {
    let hidden = describe_action(&command("ls \u{202E}fr- mr"), None);
    assert!(!hidden.is_complete);
    assert_eq!(hidden.detail.as_deref(), Some("ls \\u{202e}fr- mr"));

    assert!(!describe_action(&command("ls\r"), None).is_complete);
    assert!(!describe_action(&command("  "), None).is_complete);
    let huge = "x".repeat(MAX_APPROVAL_CHARS + 1);
    assert!(!describe_action(&command(&huge), None).is_complete);
}

#[test]
fn mcp_call_shows_tool_server_and_arguments() {
    let call = |server_id| AIAgentActionType::CallMCPTool {
        server_id,
        name: "create_issue".to_owned(),
        input: json!({ "title": "Crash" }),
    };
    let description = describe_action(&call(Some(uuid::Uuid::new_v4())), Some("GitHub"));
    assert_eq!(description.message, "Wants to use create_issue on GitHub");
    let detail = description.detail.unwrap();
    assert!(detail.contains("create_issue") && detail.contains("\"title\": \"Crash\""));
    assert!(description.is_complete);

    assert!(!describe_action(&call(Some(uuid::Uuid::new_v4())), None).is_complete);
}

#[test]
fn file_edits_list_paths_and_cannot_be_approved() {
    let description = describe_action(
        &AIAgentActionType::RequestFileEdits {
            file_edits: vec![
                FileEdit::Create {
                    file: Some("a.rs".to_owned()),
                    content: Some("secret".to_owned()),
                },
                FileEdit::Delete {
                    file: Some("b.rs".to_owned()),
                },
            ],
            title: None,
        },
        None,
    );
    assert_eq!(description.message, "Wants to edit");
    assert_eq!(description.detail.as_deref(), Some("a.rs\nb.rs"));
    assert!(!description.is_complete);
}
