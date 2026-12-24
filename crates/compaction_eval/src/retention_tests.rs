use futures::executor::block_on;
use warp_multi_agent_api::message::{self, tool_call, tool_call_result};

use super::*;

fn message(id: usize, inner: Message) -> api::Message {
    api::Message {
        id: format!("m{id}"),
        message: Some(inner),
        ..Default::default()
    }
}

/// Turns of a question, two parallel reads, their results and an answer.
fn messages(turns: usize) -> Vec<api::Message> {
    let mut messages = Vec::new();
    let mut push = |inner| messages.push(message(messages.len(), inner));
    for turn in 0..turns {
        push(Message::UserQuery(message::UserQuery {
            query: format!("question {turn} {}", "please look closely ".repeat(20)),
            ..Default::default()
        }));
        for call in 0..2 {
            push(Message::ToolCall(message::ToolCall {
                tool_call_id: format!("call-{turn}-{call}"),
                tool: Some(tool_call::Tool::RunShellCommand(
                    tool_call::RunShellCommand {
                        command: format!("cat file-{turn}-{call}"),
                        ..Default::default()
                    },
                )),
            }));
        }
        for call in 0..2 {
            push(Message::ToolCallResult(message::ToolCallResult {
                tool_call_id: format!("call-{turn}-{call}"),
                result: Some(tool_call_result::Result::RunShellCommand(
                    api::RunShellCommandResult {
                        result: Some(api::run_shell_command_result::Result::CommandFinished(
                            api::ShellCommandFinished {
                                output: format!("fact-{turn} {}", "line of output ".repeat(50)),
                                ..Default::default()
                            },
                        )),
                        ..Default::default()
                    },
                )),
                ..Default::default()
            }));
        }
        push(Message::AgentOutput(message::AgentOutput {
            text: format!("answer {turn}"),
        }));
    }
    messages
}

fn probe(id: &str, kind: ProbeKind, expect: &[&[&str]], forbid: &[&str]) -> Probe {
    let owned = |texts: &[&str]| {
        texts
            .iter()
            .map(|text| text.to_string())
            .collect::<Vec<_>>()
    };
    Probe {
        id: id.to_string(),
        kind,
        question: format!("what about {id}?"),
        expect: expect.iter().map(|group| owned(group)).collect(),
        forbid: owned(forbid),
    }
}

fn case(turns: usize) -> Case {
    Case {
        id: "synthetic".to_string(),
        origin: Origin::Synthetic,
        messages: messages(turns),
        reported_context: None,
        probes: vec![
            probe("first", ProbeKind::Artifact, &[&["fact-0"]], &[]),
            probe("last", ProbeKind::Error, &[&["fact-7"]], &[]),
        ],
    }
}

/// Answers both probes when uncompacted; after a compaction it knows only the last one. Keeps the
/// requests it was sent.
#[derive(Default)]
struct FakeModel {
    requests: RefCell<Vec<api::Request>>,
    fails_questions: bool,
}

impl Model for FakeModel {
    fn complete(&self, request: api::Request) -> LocalBoxFuture<'_, anyhow::Result<Reply>> {
        let summaries = self.summary_prompts().len();
        let compacted = request.task_context.as_ref().is_some_and(|context| {
            context.tasks[0]
                .messages
                .iter()
                .any(|message| matches!(message.message, Some(Message::Summarization(_))))
        });
        let text = if compaction::plan(&request).is_some() {
            Ok(format!("summary number {summaries}"))
        } else if self.fails_questions {
            Err(anyhow!("overloaded"))
        } else if compacted {
            Ok("1. unknown\n2. fact-7".to_string())
        } else {
            Ok("1. fact-0\n2. fact-7".to_string())
        };
        self.requests.borrow_mut().push(request);
        let usage = Usage {
            input: 10,
            cached_input: 1,
            output: 2,
        };
        std::future::ready(text.map(|text| Reply { text, usage })).boxed_local()
    }
}

impl FakeModel {
    fn summary_prompts(&self) -> Vec<String> {
        self.requests
            .borrow()
            .iter()
            .filter_map(compaction::plan)
            .map(|plan| plan.prompt_text)
            .collect()
    }
}

fn options(arms: &[Arm], repeats: u32) -> Options {
    Options {
        arms: arms.to_vec(),
        repeats,
        ..Default::default()
    }
}

#[test]
fn segments_end_only_between_steps() {
    let messages = messages(8);
    for segments in [1, 3, 5] {
        let points = split_points(&messages, segments).unwrap();
        assert_eq!(points.len(), segments as usize);
        assert_eq!(points.last(), Some(&messages.len()));
        assert!(points.is_sorted_by(|a, b| a < b));
        for point in &points[..points.len() - 1] {
            // Six messages a turn: a turn's start, or its answer right after both results.
            assert!(matches!(point % 6, 0 | 5), "cut at {point}");
        }
    }
}

#[test]
fn a_short_conversation_cannot_be_compacted_often() {
    assert!(split_points(&messages(1), 5).is_err());
    assert!(split_points(&[], 1).is_err());
}

#[test]
fn each_compaction_updates_the_summary_before_it() {
    let model = FakeModel::default();
    let results = block_on(run(&model, &[case(8)], &options(&[Arm::Compacted(3)], 1))).unwrap();
    assert_eq!(results[0].error, None);
    let prompts = model.summary_prompts();
    assert_eq!(prompts.len(), 3);
    assert!(!prompts[0].contains("<previous-summary>"));
    assert!(prompts[1].contains("<previous-summary>\nsummary number 0\n"));
    assert!(prompts[2].contains("<previous-summary>\nsummary number 1\n"));
    // What leaves the conversation has been in exactly one summary prompt.
    for turn in 0..6 {
        let fact = format!("fact-{turn} line of output");
        let shown = prompts.iter().filter(|prompt| prompt.contains(&fact));
        assert_eq!(shown.count(), 1, "{fact}");
    }

    let requests = model.requests.borrow();
    let turns = turns_from_request(requests.last().unwrap());
    let local_inference::convert::Turn::User(first) = &turns[0] else {
        panic!("the summary does not open the conversation");
    };
    assert!(first.contains("summary number 2"));
    assert!(!format!("{turns:?}").contains("fact-0"));
}

#[test]
fn retention_is_measured_against_the_uncompacted_arm() {
    let model = FakeModel::default();
    let arms = [Arm::Full, Arm::Compacted(1)];
    let results = block_on(run(&model, &[case(8)], &options(&arms, 2))).unwrap();
    assert_eq!(results.len(), 4);
    let aggregate = aggregate(&results);
    let [full, compacted] = aggregate.arms.as_slice() else {
        panic!("expected two arms");
    };
    assert_eq!(full.retention, Some(1.0));
    assert_eq!(compacted.retention, Some(0.5));
    assert_eq!(compacted.unknown, 2);
    assert_eq!(compacted.by_kind[&ProbeKind::Artifact].correct, 0);
    assert_eq!(compacted.by_kind[&ProbeKind::Error].correct, 2);
    assert_eq!(compacted.usage.input, 40);
    assert!(compacted.mean_summary_tokens.is_some());
}

#[test]
fn a_provider_error_is_recorded_and_left_out_of_retention() {
    let failing = FakeModel {
        fails_questions: true,
        ..Default::default()
    };
    let mut results = block_on(run(&failing, &[case(8)], &options(&[Arm::Full], 1))).unwrap();
    assert!(results[0].error.as_ref().unwrap().contains("overloaded"));
    let working = FakeModel::default();
    let arm = options(&[Arm::Compacted(1)], 1);
    results.extend(block_on(run(&working, &[case(8)], &arm)).unwrap());

    let aggregate = aggregate(&results);
    assert_eq!(aggregate.arms[0].failed_runs, 1);
    assert_eq!(aggregate.arms[0].accuracy, None);
    assert_eq!(aggregate.arms[1].retention, None);
}

#[test]
fn a_local_conversation_is_never_put_in_a_request() {
    let local = Case {
        origin: Origin::Local,
        ..case(8)
    };
    assert!(compaction_request(&local, local.messages.clone(), 1).is_err());
    assert!(question_request(&local, local.messages.clone()).is_err());

    let model = FakeModel::default();
    let cases = [case(8), local];
    assert!(block_on(run(&model, &cases, &Options::default())).is_err());
    assert!(model.requests.borrow().is_empty());
    let mut counter = Counter::new().unwrap();
    assert!(plan_cost(&cases, &DEFAULT_ARMS, 1, &mut counter).is_err());
}

#[test]
fn grading_needs_every_group_and_no_forbidden_text() {
    let probe = probe(
        "p",
        ProbeKind::Decision,
        &[&["SQLite", "sqlite3"], &["lock"]],
        &["postgres"],
    );
    assert!(is_correct(&probe, "sqlite, because of LOCKs"));
    assert!(!is_correct(&probe, "sqlite"));
    assert!(!is_correct(&probe, "Postgres, not sqlite, for its locks"));
}

#[test]
fn answers_are_found_in_common_formats() {
    let reply = "Here are the answers:\n\n**1.** src/a.rs\n2) one\n1. nested\n**Q3:** `E0308`\n\
                 - 4. took\n5.5 seconds\n### 5. unknown.\n7: skipped six";
    let answers = parse_answers(reply, 7);
    let text = |index: usize| answers[index].as_deref();
    assert_eq!(text(0), Some("src/a.rs"));
    assert_eq!(text(1), Some("one\n1. nested"));
    assert_eq!(text(2), Some("`E0308`"));
    assert_eq!(text(3), Some("took\n5.5 seconds"));
    assert!(says_unknown(text(4).unwrap()));
    assert_eq!(text(5), None);
    assert_eq!(text(6), Some("skipped six"));
    assert_eq!(
        parse_answers("just this", 1),
        [Some("just this".to_string())]
    );
}

#[test]
fn a_missing_answer_is_wrong_and_counted() {
    let score = grade(&case(1).probes, "1. fact-0");
    assert_eq!((score.overall.correct, score.overall.total), (1, 2));
    assert_eq!(score.unparseable, 1);
    assert_eq!(score.failed_probes, ["last"]);
}

#[test]
fn the_dry_run_counts_every_call() {
    let mut counter = Counter::new().unwrap();
    let costs = plan_cost(&[case(8)], &DEFAULT_ARMS, 2, &mut counter).unwrap();
    let calls = costs.iter().map(|cost| cost.calls).collect::<Vec<_>>();
    assert_eq!(calls, [2, 2, 4, 8, 12]);
    assert!(costs.iter().all(|cost| cost.input_tokens > 0));
    assert_eq!(costs[0].output_tokens, 2 * 2 * ASSUMED_TOKENS_PER_ANSWER);
}

#[test]
fn a_reply_is_rebuilt_from_its_events() {
    use api::response_event::stream_finished::TokenUsage;
    use api::response_event::{ClientActions, StreamFinished, Type};

    let action = |action| api::ResponseEvent {
        r#type: Some(Type::ClientActions(ClientActions {
            actions: vec![api::ClientAction {
                action: Some(action),
            }],
        })),
    };
    let output = |text: &str| {
        message(
            0,
            Message::AgentOutput(message::AgentOutput {
                text: text.to_string(),
            }),
        )
    };
    let finished = |reason| api::ResponseEvent {
        r#type: Some(Type::Finished(StreamFinished {
            reason: Some(reason),
            token_usage: vec![TokenUsage {
                total_input: 7,
                output: 3,
                ..Default::default()
            }],
            ..Default::default()
        })),
    };
    let mut collector = ReplyCollector::default();
    collector.push(action(Action::AddMessagesToTask(
        api::client_action::AddMessagesToTask {
            messages: messages(1)[..1]
                .iter()
                .cloned()
                .chain([output("1. a")])
                .collect(),
            ..Default::default()
        },
    )));
    collector.push(action(Action::AppendToMessageContent(
        api::client_action::AppendToMessageContent {
            message: Some(output("bc\n\n<read-files>\nx.rs\n</read-files>")),
            ..Default::default()
        },
    )));
    collector.push(finished(Reason::Done(Default::default())));
    let reply = collector.finish().unwrap();
    assert_eq!(reply.text, "1. abc");
    assert_eq!((reply.usage.input, reply.usage.output), (7, 3));

    let mut cut_off = ReplyCollector::default();
    cut_off.push(finished(Reason::MaxTokenLimit(Default::default())));
    assert!(cut_off.finish().is_err());
}
