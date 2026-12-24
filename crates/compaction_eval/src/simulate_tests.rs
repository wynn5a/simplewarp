use local_inference::convert::{ToolResult, ToolUse};
use serde_json::json;
use warp_multi_agent_api::message;
use warp_multi_agent_api::message::{tool_call, tool_call_result};

use super::*;

fn message(id: String, inner: Message) -> api::Message {
    api::Message {
        id,
        message: Some(inner),
        ..Default::default()
    }
}

fn user(id: usize, text: &str) -> api::Message {
    message(
        format!("user-{id}"),
        Message::UserQuery(message::UserQuery {
            query: text.to_string(),
            ..Default::default()
        }),
    )
}

fn agent(id: usize, text: &str) -> api::Message {
    message(
        format!("agent-{id}"),
        Message::AgentOutput(message::AgentOutput {
            text: text.to_string(),
        }),
    )
}

fn call(id: usize) -> api::Message {
    message(
        format!("call-{id}"),
        Message::ToolCall(message::ToolCall {
            tool_call_id: format!("tool-{id}"),
            tool: Some(tool_call::Tool::RunShellCommand(
                tool_call::RunShellCommand {
                    command: format!("cargo test case_{id}"),
                    ..Default::default()
                },
            )),
        }),
    )
}

fn result(id: usize, output: &str) -> api::Message {
    message(
        format!("result-{id}"),
        Message::ToolCallResult(message::ToolCallResult {
            tool_call_id: format!("tool-{id}"),
            result: Some(tool_call_result::Result::RunShellCommand(
                api::RunShellCommandResult {
                    result: Some(api::run_shell_command_result::Result::CommandFinished(
                        api::ShellCommandFinished {
                            output: output.to_string(),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                },
            )),
            ..Default::default()
        }),
    )
}

fn case(messages: Vec<api::Message>) -> Case {
    Case {
        id: "case".to_string(),
        origin: Origin::Synthetic,
        messages,
        reported_context: None,
        probes: Vec::new(),
    }
}

/// `steps` tool calls of about 2,000 tokens each, after one question.
fn long_case(steps: usize) -> Case {
    let output = "test result: ok. 12 passed; 0 failed\n".repeat(150);
    let mut messages = vec![user(0, "Fix the flaky parser test")];
    for step in 0..steps {
        messages.extend([call(step), result(step, &output)]);
    }
    messages.push(agent(0, "Done."));
    case(messages)
}

#[test]
fn a_short_conversation_is_never_compacted() {
    let mut counter = Counter::new().unwrap();
    let metrics = simulate(&long_case(2), 200_000, &mut counter);

    assert_eq!(metrics.requests, 3);
    assert!(metrics.compactions.is_empty());
    assert_eq!(metrics.violations, Violations::default());
    assert_eq!((metrics.overflows, metrics.dead_ends), (0, 0));
    assert!(metrics.final_context >= metrics.peak_context);
}

#[test]
fn a_long_conversation_is_compacted_and_stays_in_the_window() {
    let mut counter = Counter::new().unwrap();
    let metrics = simulate(&long_case(40), 32_000, &mut counter);

    assert!(metrics.compactions.len() > 1);
    assert_eq!(metrics.violations, Violations::default());
    assert_eq!(metrics.dead_ends, 0);
    assert!(metrics.peak_context <= 32_000);
    let first = &metrics.compactions[0];
    assert_eq!(first.trigger, Trigger::Threshold);
    assert!(first.after < first.before);
    assert!(first.summary_fits && !first.failed);
    assert_eq!(first.user_messages_verbatim, 1.0);
}

#[test]
fn a_smaller_window_costs_less_input_than_an_uncompacted_run() {
    let mut counter = Counter::new().unwrap();
    let case = long_case(60);
    let compacted = simulate(&case, 32_000, &mut counter);
    let whole = simulate(&case, 1_000_000, &mut counter);

    assert!(whole.compactions.is_empty());
    assert!(compacted.peak_context < whole.peak_context);
    assert!(compacted.final_context < whole.final_context);
}

#[test]
fn a_question_larger_than_the_window_is_shortened() {
    let mut counter = Counter::new().unwrap();
    let huge = "please look at this log line\n".repeat(8_000);
    let metrics = simulate(&case(vec![user(0, &huge)]), 32_000, &mut counter);

    assert_eq!((metrics.overflows, metrics.dead_ends), (1, 0));
    assert_eq!(metrics.compactions[0].trigger, Trigger::Overflow);
    assert!(!metrics.compactions[0].failed && metrics.compactions[0].summary_fits);
}

#[test]
fn running_in_parallel_gives_what_one_simulation_gives() {
    let cases = [long_case(5), {
        let mut other = long_case(30);
        other.id = "other".to_string();
        other
    }];
    let report = run(&cases, &[32_000, 64_000]).unwrap();
    let mut counter = Counter::new().unwrap();

    assert_eq!(report.cases.len(), 2);
    assert_eq!(
        report.cases["other"][&32_000],
        simulate(&cases[1], 32_000, &mut counter)
    );
}

#[test]
fn the_stand_in_summary_is_as_long_as_a_real_one() {
    let mut counter = Counter::new().unwrap();
    let tokens = counter.text(&stand_in_summary());
    assert!((1_000..=1_400).contains(&tokens), "{tokens}");
}

#[test]
fn reasoning_counts_when_the_report_only_adds_up_with_it() {
    let mut counter = Counter::new().unwrap();
    let reasoning = "Weigh both parsers before the change. ".repeat(500);
    let mut case = case(vec![
        user(0, "Fix it"),
        message(
            "thinking-0".to_string(),
            Message::AgentReasoning(message::AgentReasoning {
                reasoning: reasoning.clone(),
                ..Default::default()
            }),
        ),
        agent(0, "Done."),
    ]);
    let without = simulate(&case, 200_000, &mut counter);
    case.reported_context = Some(without.final_context + counter.text(&reasoning) + 500);
    let with = simulate(&case, 200_000, &mut counter);

    assert!(!without.replays_reasoning && with.replays_reasoning);
    assert_eq!(
        with.final_context,
        without.final_context + counter.text(&reasoning)
    );
}

#[test]
fn unpaired_calls_and_results_are_counted() {
    let calls = |ids: &[&str]| Turn::Assistant {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: ids
            .iter()
            .map(|id| ToolUse {
                id: id.to_string(),
                name: "grep".to_string(),
                arguments: json!({}),
            })
            .collect(),
    };
    let results = |ids: &[&str]| {
        Turn::ToolResults(
            ids.iter()
                .map(|id| ToolResult {
                    id: id.to_string(),
                    content: String::new(),
                    is_error: false,
                })
                .collect(),
        )
    };

    assert_eq!(
        unpaired(&[calls(&["a", "b"]), results(&["a", "b"])]),
        (0, 0)
    );
    assert_eq!(
        unpaired(&[calls(&["a", "b"]), results(&["a", "x"])]),
        (1, 1)
    );
    assert_eq!(
        unpaired(&[calls(&["a"]), Turn::User("hi".to_string())]),
        (1, 0)
    );
    assert_eq!(unpaired(&[calls(&["a"])]), (1, 0));
}

#[test]
fn a_request_extends_the_one_before_when_only_its_last_turn_grew() {
    let turn = |text: &str| Turn::User(text.to_string());
    assert!(extends(&[], &[turn("a")]));
    assert!(extends(&[turn("a")], &[turn("a\n\nb")]));
    assert!(!extends(&[turn("a")], &[turn("b")]));
    assert!(!extends(&[turn("a"), turn("b")], &[turn("a")]));
}
