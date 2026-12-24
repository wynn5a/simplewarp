use super::*;
use crate::convert::ToolResult;

fn call(id: &str, name: &str, arguments: Value) -> Turn {
    Turn::Assistant {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: vec![ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            arguments,
        }],
    }
}

fn result(id: &str, content: &str) -> Turn {
    Turn::ToolResults(vec![ToolResult {
        id: id.to_string(),
        content: content.to_string(),
        is_error: false,
    }])
}

#[test]
fn a_detail_inside_a_long_output_is_found_with_its_source() {
    let noise = "test storage::ok ... ok\n".repeat(300);
    let archive = Archive::new(&[
        Turn::User("Fix the exporter".to_string()),
        call("1", "run_shell_command", json!({"command": "cargo test"})),
        result("1", &format!("{noise}expected 41 invoice rows\n{noise}")),
    ]);
    let answer = archive.answer(&json!({"queries": ["invoice rows expected", "zebra"]}));
    assert!(answer.contains("expected 41 invoice rows"));
    assert!(answer.contains("[from the result of run_shell_command {\"command\":\"cargo test\"}]"));
    assert!(answer.ends_with("Matches for \"zebra\": none."));
}

#[test]
fn chinese_text_is_matched_without_spaces() {
    let archive = Archive::new(&[
        Turn::User("接口超时要设成 45 秒".to_string()),
        Turn::User("日志不要记录原文".to_string()),
    ]);
    let answer = archive.answer(&json!({"queries": "超时时间"}));
    assert!(answer.contains("45 秒"));
    assert!(!answer.contains("日志"));
}

#[test]
fn earlier_recalls_are_not_searched() {
    let archive = Archive::new(&[
        call("1", NAME, json!({"queries": ["walrus"]})),
        result("1", "walrus"),
    ]);
    assert!(
        archive
            .answer(&json!({"queries": ["walrus"]}))
            .ends_with("none.")
    );
}

#[test]
fn an_answer_stays_within_the_limit_for_a_tool_result() {
    let archive = Archive::new(&[Turn::User("walrus 海象".repeat(20_000))]);
    let answer = archive.answer(&json!({"queries": vec!["walrus"; 40]}));
    assert!(answer.chars().count() <= MAX_RESULT_CHARS + 100);
    assert!(archive.answer(&json!({})).starts_with("No query"));
}

#[test]
fn calls_and_results_survive_storage_and_others_are_not_claimed() {
    let arguments = json!({"queries": ["a"]});
    let Some(tool_call::Tool::Server(server)) = call_to_proto("1", &arguments).tool else {
        panic!("not a server call");
    };
    assert_eq!(call_from_proto(&server), Some(arguments));
    let foreign = tool_call::Server {
        payload: "opaque".to_string(),
    };
    assert_eq!(call_from_proto(&foreign), None);
}
