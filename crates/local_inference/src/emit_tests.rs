use warp_multi_agent_api as api;

use super::*;

fn request_with_task(task_id: &str) -> api::Request {
    api::Request {
        task_context: Some(api::request::TaskContext {
            tasks: vec![api::Task {
                id: task_id.to_string(),
                ..Default::default()
            }],
        }),
        ..Default::default()
    }
}

/// Collects the actions out of a list of events, so that a test can read them in order.
fn actions_of(events: &[api::ResponseEvent]) -> Vec<Action> {
    events
        .iter()
        .filter_map(|event| match event.r#type.as_ref() {
            Some(api::response_event::Type::ClientActions(actions)) => Some(actions),
            _ => None,
        })
        .flat_map(|actions| actions.actions.iter())
        .filter_map(|action| action.action.clone())
        .collect()
}

#[test]
fn the_reply_opens_with_init_and_a_transaction() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let events = emitter.start();

    assert!(matches!(
        events[0].r#type,
        Some(api::response_event::Type::Init(_))
    ));
    assert!(matches!(
        actions_of(&events).as_slice(),
        [Action::BeginTransaction(_)]
    ));
}

/// The task is created before the transaction opens, so rolling back a failed attempt keeps it.
#[test]
fn a_request_with_no_task_creates_one_outside_the_transaction() {
    let mut emitter = Emitter::new(&api::Request::default());
    let events = emitter.start();

    let create_event = actions_of(&events[1..2]);
    let [Action::CreateTask(create)] = create_event.as_slice() else {
        panic!("expected a CreateTask on its own, got {create_event:?}");
    };
    assert!(!create.task.as_ref().expect("a task").id.is_empty());
    assert!(matches!(
        actions_of(&events[2..])[0],
        Action::BeginTransaction(_)
    ));
}

#[test]
fn a_request_with_a_task_does_not_create_one() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let actions = actions_of(&emitter.start());
    assert_eq!(actions.len(), 1, "expected only BeginTransaction");
}

#[test]
fn the_first_text_adds_a_message_and_the_rest_append_to_it() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();

    let first = actions_of(&emitter.on_delta(Delta::Text("Hel".to_string())));
    let Action::AddMessagesToTask(add) = &first[0] else {
        panic!("expected an AddMessagesToTask, got {:?}", first[0]);
    };
    assert_eq!(add.task_id, "task-1");
    let message_id = add.messages[0].id.clone();
    assert!(!message_id.is_empty());

    let second = actions_of(&emitter.on_delta(Delta::Text("lo".to_string())));
    let Action::AppendToMessageContent(append) = &second[0] else {
        panic!("expected an AppendToMessageContent, got {:?}", second[0]);
    };
    assert_eq!(append.task_id, "task-1");
    assert_eq!(
        append.message.as_ref().expect("a message").id,
        message_id,
        "the append must target the message that the first delta made"
    );
    assert_eq!(
        append.mask.as_ref().expect("a mask").paths,
        vec!["agent_output.text".to_string()]
    );
}

#[test]
fn reasoning_and_text_go_to_separate_messages() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();

    let reasoning = actions_of(&emitter.on_delta(Delta::Reasoning("hmm".to_string())));
    let Action::AddMessagesToTask(add_reasoning) = &reasoning[0] else {
        panic!("expected an AddMessagesToTask");
    };
    let reasoning_id = add_reasoning.messages[0].id.clone();

    let text = actions_of(&emitter.on_delta(Delta::Text("Hello".to_string())));
    let Action::AddMessagesToTask(add_text) = &text[0] else {
        panic!("expected an AddMessagesToTask");
    };
    assert_ne!(add_text.messages[0].id, reasoning_id);
}

#[test]
fn a_tool_call_is_held_back_until_the_reply_ends() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();

    let start = emitter.on_delta(Delta::ToolCallStart {
        index: 0,
        id: "call-1".to_string(),
        name: "run_shell_command".to_string(),
    });
    assert!(start.is_empty(), "a partial tool call must not be emitted");

    let partial = emitter.on_delta(Delta::ToolCallArguments {
        index: 0,
        fragment: "{\"command\":".to_string(),
    });
    assert!(partial.is_empty());

    let rest = emitter.on_delta(Delta::ToolCallArguments {
        index: 0,
        fragment: "\"ls\"}".to_string(),
    });
    assert!(rest.is_empty());

    let actions = actions_of(&emitter.finish(StopReason::ToolUse));
    let Action::AddMessagesToTask(add) = &actions[0] else {
        panic!("expected an AddMessagesToTask, got {:?}", actions[0]);
    };
    let Some(api::message::Message::ToolCall(call)) = &add.messages[0].message else {
        panic!("expected a tool call message");
    };
    assert_eq!(call.tool_call_id, "call-1");
    let Some(api::message::tool_call::Tool::RunShellCommand(run)) = &call.tool else {
        panic!("expected a shell command");
    };
    assert_eq!(run.command, "ls");
}

#[test]
fn parallel_tool_calls_keep_the_order_the_model_gave() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();

    for (index, command) in [(1, "pwd"), (0, "ls")] {
        emitter.on_delta(Delta::ToolCallStart {
            index,
            id: format!("call-{index}"),
            name: "run_shell_command".to_string(),
        });
        emitter.on_delta(Delta::ToolCallArguments {
            index,
            fragment: format!("{{\"command\":\"{command}\"}}"),
        });
    }

    let actions = actions_of(&emitter.finish(StopReason::ToolUse));
    let Action::AddMessagesToTask(add) = &actions[0] else {
        panic!("expected an AddMessagesToTask");
    };
    assert_eq!(add.messages.len(), 2);
    // Index 0 was streamed second, but it must still come first.
    let ids: Vec<_> = add
        .messages
        .iter()
        .filter_map(|message| match &message.message {
            Some(api::message::Message::ToolCall(call)) => Some(call.tool_call_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, vec!["call-0".to_string(), "call-1".to_string()]);
}

#[test]
fn a_tool_call_with_broken_arguments_is_dropped() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();

    emitter.on_delta(Delta::ToolCallStart {
        index: 0,
        id: "call-1".to_string(),
        name: "run_shell_command".to_string(),
    });
    // The stream was cut off part way through the arguments.
    emitter.on_delta(Delta::ToolCallArguments {
        index: 0,
        fragment: "{\"comm".to_string(),
    });

    let actions = actions_of(&emitter.finish(StopReason::ToolUse));
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::AddMessagesToTask(_))),
        "an unusable tool call must not reach the client"
    );
    assert!(matches!(actions[0], Action::CommitTransaction(_)));
}

#[test]
fn an_invented_tool_name_is_dropped() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();

    emitter.on_delta(Delta::ToolCallStart {
        index: 0,
        id: "call-1".to_string(),
        name: "delete_everything".to_string(),
    });
    emitter.on_delta(Delta::ToolCallArguments {
        index: 0,
        fragment: "{}".to_string(),
    });

    let actions = actions_of(&emitter.finish(StopReason::ToolUse));
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::AddMessagesToTask(_))),
        "a tool that was never offered must not reach the client"
    );
}

#[test]
fn the_reply_closes_with_a_commit_and_a_finish() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();
    let events = emitter.finish(StopReason::EndTurn);

    assert!(matches!(
        actions_of(&events).last(),
        Some(Action::CommitTransaction(_))
    ));
    let Some(api::response_event::Type::Finished(finished)) =
        &events.last().expect("an event").r#type
    else {
        panic!("expected a Finished event");
    };
    assert!(matches!(
        finished.reason,
        Some(api::response_event::stream_finished::Reason::Done(_))
    ));
}

#[test]
fn a_tool_use_stop_is_a_normal_finish() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();
    let events = emitter.finish(StopReason::ToolUse);

    let Some(api::response_event::Type::Finished(finished)) =
        &events.last().expect("an event").r#type
    else {
        panic!("expected a Finished event");
    };
    assert!(
        matches!(
            finished.reason,
            Some(api::response_event::stream_finished::Reason::Done(_))
        ),
        "a tool-use stop means the client runs the tools, not that the reply failed"
    );
}

fn finished_of(events: &[api::ResponseEvent]) -> &api::response_event::StreamFinished {
    let Some(api::response_event::Type::Finished(finished)) =
        &events.last().expect("an event").r#type
    else {
        panic!("expected a Finished event");
    };
    finished
}

#[test]
fn the_finish_reports_the_merged_token_usage_for_the_requested_model() {
    let mut request = request_with_task("task-1");
    request.settings = Some(api::request::Settings {
        model_config: Some(api::request::settings::ModelConfig {
            base: "claude-sonnet-4-5".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut emitter = Emitter::new(&request);
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Usage(TokenUsage {
        input: 920,
        output: 1,
        cache_read: 800,
        cache_write: 100,
        reasoning: 0,
    }));
    let _ = emitter.on_delta(Delta::Usage(TokenUsage {
        output: 57,
        ..Default::default()
    }));
    let events = emitter.finish(StopReason::EndTurn);

    assert_eq!(
        finished_of(&events).token_usage,
        vec![api::response_event::stream_finished::TokenUsage {
            model_id: "claude-sonnet-4-5".to_string(),
            total_input: 920,
            output: 57,
            input_cache_read: 800,
            input_cache_write: 100,
            ..Default::default()
        }]
    );
}

#[test]
fn a_reply_without_usage_reports_none() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();
    let events = emitter.finish(StopReason::EndTurn);

    assert!(finished_of(&events).token_usage.is_empty());
}

#[test]
fn hitting_the_token_limit_is_reported_as_such() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();
    let events = emitter.finish(StopReason::MaxTokens);

    let Some(api::response_event::Type::Finished(finished)) =
        &events.last().expect("an event").r#type
    else {
        panic!("expected a Finished event");
    };
    assert!(matches!(
        finished.reason,
        Some(api::response_event::stream_finished::Reason::MaxTokenLimit(
            _
        ))
    ));
}

#[test]
fn empty_arguments_become_an_empty_object() {
    assert_eq!(parse_arguments(""), serde_json::json!({}));
    assert_eq!(parse_arguments("   "), serde_json::json!({}));
    assert_eq!(parse_arguments("{\"a\":1}"), serde_json::json!({"a": 1}));
}

/// Builds a request whose input is a question, the way the client sends the first turn.
fn request_with_query(task_id: &str, query: &str) -> api::Request {
    use api::request::input::user_inputs::{UserInput, user_input};

    let mut request = request_with_task(task_id);
    request.input = Some(api::request::Input {
        r#type: Some(api::request::input::Type::UserInputs(
            api::request::input::UserInputs {
                inputs: vec![UserInput {
                    input: Some(user_input::Input::UserQuery(
                        api::request::input::UserQuery {
                            query: query.to_string(),
                            ..Default::default()
                        },
                    )),
                }],
            },
        )),
        ..Default::default()
    });
    request
}

/// Reads the queries that a list of actions stores on the task.
fn stored_queries(actions: &[Action]) -> Vec<String> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::AddMessagesToTask(add) => Some(&add.messages),
            _ => None,
        })
        .flatten()
        .filter_map(|message| match message.message.as_ref()? {
            api::message::Message::UserQuery(query) => Some(query.query.clone()),
            _ => None,
        })
        .collect()
}

/// Without this the task holds the reply but not the question, so the history panel drops the
/// conversation and a later request replays the answers without the questions.
#[test]
fn the_question_is_stored_before_the_reply_to_it() {
    let mut emitter = Emitter::new(&request_with_query("task-1", "how many rs files are here"));
    let events = emitter.start();

    let actions = actions_of(&events);
    assert!(
        matches!(actions[0], Action::BeginTransaction(_)),
        "the transaction must open first"
    );
    assert_eq!(stored_queries(&actions), vec!["how many rs files are here"]);
}

#[test]
fn the_question_is_stored_on_the_task_the_reply_belongs_to() {
    let mut emitter = Emitter::new(&request_with_query("task-1", "hello"));
    let events = emitter.start();

    let Some(Action::AddMessagesToTask(add)) = actions_of(&events)
        .into_iter()
        .find(|action| matches!(action, Action::AddMessagesToTask(_)))
    else {
        panic!("expected the question to be added to a task");
    };
    assert_eq!(add.task_id, "task-1");
    assert_eq!(add.messages[0].task_id, "task-1");
    assert!(!add.messages[0].id.is_empty(), "a message needs an id");
}

/// The later steps of an agent loop send tool results, not a question. Inventing one there would
/// put a second question in the conversation for a turn the user only asked once.
#[test]
fn a_request_carrying_tool_results_stores_no_question() {
    let mut request = request_with_task("task-1");
    request.input = Some(api::request::Input {
        r#type: Some(api::request::input::Type::UserInputs(
            api::request::input::UserInputs {
                inputs: vec![api::request::input::user_inputs::UserInput {
                    input: Some(
                        api::request::input::user_inputs::user_input::Input::ToolCallResult(
                            Default::default(),
                        ),
                    ),
                }],
            },
        )),
        ..Default::default()
    });

    let mut emitter = Emitter::new(&request);
    assert!(stored_queries(&actions_of(&emitter.start())).is_empty());
}

#[test]
fn a_request_with_no_input_stores_no_question() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    assert!(stored_queries(&actions_of(&emitter.start())).is_empty());
}

#[test]
fn an_empty_question_is_not_stored() {
    let mut emitter = Emitter::new(&request_with_query("task-1", ""));
    assert!(stored_queries(&actions_of(&emitter.start())).is_empty());
}

/// `start` is called once per reply, so the question must not be repeated if it is called again.
#[test]
fn the_question_is_stored_once() {
    let mut emitter = Emitter::new(&request_with_query("task-1", "hello"));
    let first = actions_of(&emitter.start());
    let second = actions_of(&emitter.start());

    assert_eq!(stored_queries(&first), vec!["hello"]);
    assert!(stored_queries(&second).is_empty());
}

fn request_with_input_type(task_id: &str, r#type: api::request::input::Type) -> api::Request {
    let mut request = request_with_task(task_id);
    request.input = Some(api::request::Input {
        r#type: Some(r#type),
        ..Default::default()
    });
    request
}

/// The messages that `start` adds to the task, in order.
fn stored_messages(events: &[api::ResponseEvent]) -> Vec<api::message::Message> {
    actions_of(events)
        .into_iter()
        .filter_map(|action| match action {
            Action::AddMessagesToTask(add) => Some(add.messages),
            _ => None,
        })
        .flatten()
        .filter_map(|message| message.message)
        .collect()
}

#[test]
fn compact_is_stored_as_a_system_query() {
    let request = request_with_input_type(
        "task-1",
        api::request::input::Type::SummarizeConversation(
            api::request::input::SummarizeConversation {
                prompt: "focus on tests".to_string(),
                ..Default::default()
            },
        ),
    );
    let stored = stored_messages(&Emitter::new(&request).start());

    let api::message::Message::SystemQuery(query) = &stored[0] else {
        panic!("expected a system query, got {:?}", stored[0]);
    };
    let Some(api::message::system_query::Type::SummarizeConversation(summarize)) = &query.r#type
    else {
        panic!("expected a summarize query");
    };
    assert_eq!(summarize.prompt, "focus on tests");
}

#[test]
fn a_summary_request_adds_an_unfinished_summary_message() {
    let request = request_with_input_type(
        "task-1",
        api::request::input::Type::SummarizeConversation(Default::default()),
    );
    let stored = stored_messages(&Emitter::new(&request).start());

    let Some(api::message::Message::Summarization(summary)) = stored.get(1) else {
        panic!("expected a summarization after the query, got {stored:?}");
    };
    assert!(summary.finished_duration.is_none());
}

#[test]
fn summary_text_is_appended_to_the_summary_and_no_agent_message_is_made() {
    let request = request_with_input_type(
        "task-1",
        api::request::input::Type::SummarizeConversation(Default::default()),
    );
    let mut emitter = Emitter::new(&request);
    let _ = emitter.start();

    let actions = actions_of(&emitter.on_delta(Delta::Text("We did X.".to_string())));
    let Action::AppendToMessageContent(append) = &actions[0] else {
        panic!("expected an append, got {:?}", actions[0]);
    };
    assert_eq!(
        append.mask.as_ref().expect("mask").paths,
        vec!["summarization.conversation_summary.summary".to_string()]
    );
    let Some(api::message::Message::Summarization(summary)) =
        append.message.as_ref().and_then(|m| m.message.as_ref())
    else {
        panic!("expected a summarization");
    };
    let Some(api::message::summarization::SummaryType::ConversationSummary(text)) =
        &summary.summary_type
    else {
        panic!("expected a conversation summary");
    };
    assert_eq!(text.summary, "We did X.");
}

#[test]
fn finishing_a_summary_sets_its_duration_and_drops_tool_calls() {
    let request = request_with_input_type(
        "task-1",
        api::request::input::Type::SummarizeConversation(Default::default()),
    );
    let mut emitter = Emitter::new(&request);
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Text("We did X.".to_string()));
    let _ = emitter.on_delta(Delta::ToolCallStart {
        index: 0,
        id: "call-1".to_string(),
        name: "run_shell_command".to_string(),
    });
    let _ = emitter.on_delta(Delta::ToolCallArguments {
        index: 0,
        fragment: r#"{"command":"ls","is_read_only":true}"#.to_string(),
    });

    let actions = actions_of(&emitter.finish(StopReason::EndTurn));
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::AddMessagesToTask(_))),
        "a summary carries no tool call: {actions:?}"
    );
    let Some(Action::UpdateTaskMessage(update)) = actions
        .iter()
        .find(|action| matches!(action, Action::UpdateTaskMessage(_)))
    else {
        panic!("expected the summary to be finished: {actions:?}");
    };
    assert_eq!(
        update.mask.as_ref().expect("mask").paths,
        vec!["summarization.finished_duration".to_string()]
    );
    let Some(api::message::Message::Summarization(summary)) =
        update.message.as_ref().and_then(|m| m.message.as_ref())
    else {
        panic!("expected a summarization");
    };
    assert!(summary.finished_duration.is_some());
    assert!(matches!(actions.last(), Some(Action::CommitTransaction(_))));
}

#[test]
fn a_normal_reply_makes_no_summary() {
    let mut emitter = Emitter::new(&request_with_query("task-1", "hi"));
    let _ = emitter.start();
    let actions = actions_of(&emitter.finish(StopReason::EndTurn));
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::UpdateTaskMessage(_)))
    );
}

#[test]
fn a_skill_and_review_comments_are_stored_as_their_own_messages() {
    let skill = request_with_input_type(
        "task-1",
        api::request::input::Type::InvokeSkill(api::request::input::InvokeSkill {
            skill: Some(api::Skill::default()),
            user_query: Some(api::request::input::UserQuery {
                query: "to staging".to_string(),
                ..Default::default()
            }),
        }),
    );
    let stored = stored_messages(&Emitter::new(&skill).start());
    let api::message::Message::InvokeSkill(invoke) = &stored[0] else {
        panic!("expected a skill, got {:?}", stored[0]);
    };
    assert_eq!(
        invoke.user_query.as_ref().expect("query").query,
        "to staging"
    );

    let review = request_with_input_type(
        "task-1",
        api::request::input::Type::CodeReview(api::request::input::CodeReview {
            operation: Some(
                api::request::input::code_review::Operation::InitialReviewComments(
                    api::request::input::code_review::InitialReviewComments {
                        review_comments: vec![api::ReviewComment {
                            comment: "Rename.".to_string(),
                            ..Default::default()
                        }],
                        diff_set: None,
                    },
                ),
            ),
        }),
    );
    let stored = stored_messages(&Emitter::new(&review).start());
    let api::message::Message::CodeReview(code_review) = &stored[0] else {
        panic!("expected a code review, got {:?}", stored[0]);
    };
    assert_eq!(
        code_review
            .comments
            .as_ref()
            .expect("comments")
            .pending_comments[0]
            .comment,
        "Rename."
    );
}

#[test]
fn init_is_stored_as_a_question_and_a_chip_as_its_own_text() {
    let init = request_with_input_type(
        "task-1",
        api::request::input::Type::InitProjectRules(Default::default()),
    );
    let stored = stored_messages(&Emitter::new(&init).start());
    let api::message::Message::UserQuery(query) = &stored[0] else {
        panic!("expected a question, got {:?}", stored[0]);
    };
    assert_eq!(query.query, inputs::INIT_PROJECT_RULES);

    let chip = request_with_input_type(
        "task-1",
        api::request::input::Type::QueryWithCannedResponse(
            api::request::input::QueryWithCannedResponse {
                query: "Install a package".to_string(),
                ..Default::default()
            },
        ),
    );
    let stored = stored_messages(&Emitter::new(&chip).start());
    let api::message::Message::UserQuery(query) = &stored[0] else {
        panic!("expected a question, got {:?}", stored[0]);
    };
    assert_eq!(query.query, "Install a package");
}

#[test]
fn a_call_to_an_mcp_tool_is_emitted_as_a_call_mcp_tool() {
    let mut request = request_with_task("task-1");
    request.mcp_context = Some(api::request::McpContext {
        servers: vec![api::request::mcp_context::McpServer {
            id: "3f9c2a10-1b2c".to_string(),
            name: "Linear".to_string(),
            tools: vec![api::request::mcp_context::McpTool {
                name: "search".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    });
    let mut emitter = Emitter::new(&request);
    let _ = emitter.start();

    emitter.on_delta(Delta::ToolCallStart {
        index: 0,
        id: "call-1".to_string(),
        name: crate::mcp::wire_name("3f9c2a10-1b2c", "search"),
    });
    emitter.on_delta(Delta::ToolCallArguments {
        index: 0,
        fragment: "{\"query\":\"bug\"}".to_string(),
    });

    let actions = actions_of(&emitter.finish(StopReason::ToolUse));
    let Action::AddMessagesToTask(add) = &actions[0] else {
        panic!("expected an AddMessagesToTask, got {:?}", actions[0]);
    };
    let Some(api::message::Message::ToolCall(call)) = &add.messages[0].message else {
        panic!("expected a tool call message");
    };
    let Some(api::message::tool_call::Tool::CallMcpTool(mcp)) = &call.tool else {
        panic!("expected an MCP call");
    };
    assert_eq!(mcp.name, "search");
    assert_eq!(mcp.server_id, "3f9c2a10-1b2c");
}

fn shell_result_input(id: &str, output: &str) -> api::request::input::ToolCallResult {
    api::request::input::ToolCallResult {
        tool_call_id: id.to_string(),
        result: Some(
            api::request::input::tool_call_result::Result::RunShellCommand(
                api::RunShellCommandResult {
                    result: Some(api::run_shell_command_result::Result::CommandFinished(
                        api::ShellCommandFinished {
                            output: output.to_string(),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                },
            ),
        ),
    }
}

fn request_with_inputs(
    task: api::Task,
    inputs: Vec<api::request::input::user_inputs::user_input::Input>,
) -> api::Request {
    api::Request {
        task_context: Some(api::request::TaskContext { tasks: vec![task] }),
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::UserInputs(
                api::request::input::UserInputs {
                    inputs: inputs
                        .into_iter()
                        .map(|input| api::request::input::user_inputs::UserInput {
                            input: Some(input),
                        })
                        .collect(),
                },
            )),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn result_input(
    result: api::request::input::ToolCallResult,
) -> api::request::input::user_inputs::user_input::Input {
    api::request::input::user_inputs::user_input::Input::ToolCallResult(result)
}

/// The ids of the stored tool results, or `?` followed by the text of a stored question.
fn stored_inputs(events: &[api::ResponseEvent]) -> Vec<String> {
    stored_messages(events)
        .into_iter()
        .filter_map(|message| match message {
            api::message::Message::ToolCallResult(result) => Some(result.tool_call_id),
            api::message::Message::UserQuery(query) => Some(format!("?{}", query.query)),
            _ => None,
        })
        .collect()
}

fn task(id: &str) -> api::Task {
    api::Task {
        id: id.to_string(),
        ..Default::default()
    }
}

/// Without this a later request replays the calls with a placeholder in place of their results.
#[test]
fn tool_results_are_stored_in_input_order_before_the_reply() {
    let request = request_with_inputs(
        task("task-1"),
        vec![
            result_input(shell_result_input("call-2", "second")),
            result_input(shell_result_input("call-1", "first")),
        ],
    );
    let mut emitter = Emitter::new(&request);
    let start = emitter.start();

    let actions = actions_of(&start);
    assert!(matches!(actions[0], Action::BeginTransaction(_)));
    let Action::AddMessagesToTask(add) = &actions[1] else {
        panic!("expected the results to be added, got {:?}", actions[1]);
    };
    assert_eq!(add.task_id, "task-1");
    assert!(
        add.messages
            .iter()
            .all(|message| message.task_id == "task-1")
    );
    assert_eq!(stored_inputs(&start), vec!["call-2", "call-1"]);

    // The reply comes after, in its own message.
    let reply = actions_of(&emitter.on_delta(Delta::Text("done".to_string())));
    let Action::AddMessagesToTask(add_reply) = &reply[0] else {
        panic!("expected the reply to be added");
    };
    assert!(matches!(
        add_reply.messages[0].message,
        Some(api::message::Message::AgentOutput(_))
    ));
}

#[test]
fn results_and_a_question_are_stored_in_input_order() {
    let request = request_with_inputs(
        task("task-1"),
        vec![
            result_input(shell_result_input("call-1", "first")),
            api::request::input::user_inputs::user_input::Input::UserQuery(
                api::request::input::UserQuery {
                    query: "and now?".to_string(),
                    ..Default::default()
                },
            ),
        ],
    );
    let mut emitter = Emitter::new(&request);

    assert_eq!(stored_inputs(&emitter.start()), vec!["call-1", "?and now?"]);
}

/// A request that failed after storing its results is retried with the same results.
#[test]
fn a_resent_result_is_not_stored_twice() {
    let mut history = task("task-1");
    history.messages.push(api::Message {
        id: "stored".to_string(),
        message: Some(api::message::Message::ToolCallResult(
            crate::convert::stored_result(&shell_result_input("call-1", "first")),
        )),
        ..Default::default()
    });
    let request = request_with_inputs(
        history,
        vec![
            result_input(shell_result_input("call-1", "first")),
            result_input(shell_result_input("call-2", "second")),
        ],
    );
    let mut emitter = Emitter::new(&request);

    assert_eq!(stored_inputs(&emitter.start()), vec!["call-2"]);
}

#[test]
fn a_result_without_an_id_is_not_stored() {
    let request = request_with_inputs(
        task("task-1"),
        vec![result_input(shell_result_input("", "orphan"))],
    );
    let mut emitter = Emitter::new(&request);

    assert!(stored_messages(&emitter.start()).is_empty());
}

#[test]
fn a_stored_result_is_truncated() {
    let long = "x".repeat(crate::convert::MAX_RESULT_CHARS * 2);
    let request = request_with_inputs(
        task("task-1"),
        vec![result_input(shell_result_input("call-1", &long))],
    );
    let mut emitter = Emitter::new(&request);

    let stored = stored_messages(&emitter.start());
    let [api::message::Message::ToolCallResult(result)] = stored.as_slice() else {
        panic!("expected one stored tool result, got {stored:?}");
    };
    let result = result.clone();
    let Some(api::message::tool_call_result::Result::RunShellCommand(shell)) = result.result else {
        panic!("expected a shell result");
    };
    let Some(api::run_shell_command_result::Result::CommandFinished(finished)) = shell.result
    else {
        panic!("expected a finished command");
    };
    assert!(finished.output.chars().count() <= crate::convert::MAX_RESULT_CHARS);
}

/// What the emitter stores is exactly the stored form that the model was shown this time, so a
/// later replay shows the same text.
#[test]
fn the_stored_result_is_the_stored_form_of_the_input() {
    let input = shell_result_input("call-1", &"x".repeat(crate::convert::MAX_RESULT_CHARS * 2));
    let request = request_with_inputs(task("task-1"), vec![result_input(input.clone())]);
    let mut emitter = Emitter::new(&request);

    assert_eq!(
        stored_messages(&emitter.start()),
        vec![api::message::Message::ToolCallResult(
            crate::convert::stored_result(&input)
        )]
    );
}

#[test]
fn an_overflow_finishes_as_context_window_exceeded_and_runs_no_tool() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::ToolCallStart {
        index: 0,
        id: "call-1".to_string(),
        name: "run_shell_command".to_string(),
    });
    let _ = emitter.on_delta(Delta::ToolCallArguments {
        index: 0,
        fragment: r#"{"command":"ls"}"#.to_string(),
    });

    let events = emitter.finish(StopReason::ContextWindowExceeded);

    let actions = actions_of(&events);
    assert!(
        matches!(actions.as_slice(), [Action::CommitTransaction(_)]),
        "only the commit, no tool call: {actions:?}"
    );
    assert!(matches!(
        finished_of(&events).reason,
        Some(api::response_event::stream_finished::Reason::ContextWindowExceeded(_))
    ));
}

#[test]
fn an_overflowed_summary_is_rolled_back() {
    let request = request_with_input_type(
        "task-1",
        api::request::input::Type::SummarizeConversation(Default::default()),
    );
    let mut emitter = Emitter::new(&request);
    let _ = emitter.start();

    let actions = actions_of(&emitter.finish(StopReason::ContextWindowExceeded));
    assert!(
        matches!(actions.as_slice(), [Action::RollbackTransaction(_)]),
        "a summary cut off by the window leaves nothing behind: {actions:?}"
    );
}

#[test]
fn an_overflowed_reply_is_committed() {
    let mut emitter = Emitter::new(&request_with_query("task-1", "hi"));
    let _ = emitter.start();

    let actions = actions_of(&emitter.finish(StopReason::ContextWindowExceeded));
    assert!(matches!(actions.last(), Some(Action::CommitTransaction(_))));
}

/// The `(request input, reply kept in the context)` that a finish reports.
fn context_split(events: &[api::ResponseEvent]) -> Option<(u32, u32)> {
    use api::response_event::stream_finished::ContextWindowSegmentType as SegmentType;

    let metadata = finished_of(events).conversation_usage_metadata.as_ref()?;
    let tokens = |segment_type: SegmentType| {
        metadata
            .context_window_segments
            .iter()
            .filter(|segment| segment.segment_type == segment_type as i32)
            .map(|segment| segment.token_count)
            .sum::<u32>()
    };
    assert_eq!(
        tokens(SegmentType::ConversationHistory),
        metadata.total_input_tokens
    );
    Some((metadata.total_input_tokens, tokens(SegmentType::Other)))
}

fn finish_with_usage(emitter: &mut Emitter, usage: TokenUsage) -> Vec<api::ResponseEvent> {
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Usage(usage));
    emitter.finish(StopReason::EndTurn)
}

#[test]
fn reported_reasoning_is_left_out_of_the_context() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let events = finish_with_usage(
        &mut emitter,
        TokenUsage {
            input: 5_000,
            output: 1_200,
            reasoning: 1_000,
            ..Default::default()
        },
    );

    assert_eq!(context_split(&events), Some((5_000, 200)));
    // The billed output still counts the reasoning.
    assert_eq!(finished_of(&events).token_usage[0].output, 1_200);
}

#[test]
fn unreported_reasoning_is_estimated_from_its_text() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Reasoning("x".repeat(400)));
    let _ = emitter.on_delta(Delta::Usage(TokenUsage {
        input: 5_000,
        output: 300,
        ..Default::default()
    }));
    let events = emitter.finish(StopReason::EndTurn);

    assert_eq!(context_split(&events), Some((5_000, 200)));
}

#[test]
fn replayed_reasoning_stays_in_the_context() {
    let mut emitter = Emitter::new(&request_with_task("task-1")).replaying_reasoning(true);
    let events = finish_with_usage(
        &mut emitter,
        TokenUsage {
            input: 5_000,
            output: 1_200,
            reasoning: 1_000,
            ..Default::default()
        },
    );

    assert_eq!(context_split(&events), Some((5_000, 1_200)));
}

#[test]
fn a_reply_without_an_input_count_reports_no_context() {
    let mut emitter = Emitter::new(&request_with_task("task-1"));
    let events = finish_with_usage(
        &mut emitter,
        TokenUsage {
            output: 50,
            ..Default::default()
        },
    );

    assert_eq!(context_split(&events), None);
}

fn compacting_emitter() -> Emitter {
    let request = request_with_input_type(
        "task-1",
        api::request::input::Type::SummarizeConversation(Default::default()),
    );
    Emitter::new(&request).with_compaction(Outcome {
        first_kept_message_id: "kept-1".to_string(),
        read_files: vec!["a.rs".to_string()],
        modified_files: vec!["b.rs".to_string()],
        user_messages: String::new(),
        tokens_before: 180_000,
        summarized_tokens: 160_000,
    })
}

#[test]
fn a_finished_compaction_records_its_boundary_and_files() {
    let mut emitter = compacting_emitter();
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Text("## Goal\nShip it.".to_string()));

    let actions = actions_of(&emitter.finish(StopReason::EndTurn));
    let appended = actions
        .iter()
        .filter_map(|action| match action {
            Action::AppendToMessageContent(append) => append.message.as_ref(),
            _ => None,
        })
        .filter_map(|message| match message.message.as_ref()? {
            api::message::Message::Summarization(summarization) => {
                match summarization.summary_type.as_ref()? {
                    api::message::summarization::SummaryType::ConversationSummary(summary) => {
                        Some(summary.summary.clone())
                    }
                    api::message::summarization::SummaryType::ToolCallResultSummary(_) => None,
                }
            }
            _ => None,
        })
        .collect::<String>();
    assert_eq!(
        appended,
        "\n\n<read-files>\na.rs\n</read-files>\n\n<modified-files>\nb.rs\n</modified-files>"
    );

    let Some(Action::UpdateTaskMessage(update)) = actions
        .iter()
        .find(|action| matches!(action, Action::UpdateTaskMessage(_)))
    else {
        panic!("expected the summary to be finished: {actions:?}");
    };
    let paths = &update.mask.as_ref().expect("mask").paths;
    for path in [
        "summarization.finished_duration",
        "summarization.conversation_summary.first_kept_message_id",
        "summarization.conversation_summary.read_files",
        "summarization.conversation_summary.modified_files",
        "summarization.conversation_summary.tokens_before",
        "summarization.conversation_summary.tokens_after",
    ] {
        assert!(paths.iter().any(|existing| existing == path), "{path}");
    }
    let Some(api::message::Message::Summarization(api::message::Summarization {
        summary_type: Some(api::message::summarization::SummaryType::ConversationSummary(summary)),
        ..
    })) = update.message.as_ref().and_then(|m| m.message.as_ref())
    else {
        panic!("expected a conversation summary");
    };
    assert_eq!(summary.first_kept_message_id, "kept-1");
    assert_eq!(summary.read_files, vec!["a.rs"]);
    assert_eq!(summary.modified_files, vec!["b.rs"]);
    assert_eq!(summary.tokens_before, 180_000);
    assert!(summary.tokens_after > 20_000 && summary.tokens_after < 20_200);
    assert!(matches!(actions.last(), Some(Action::CommitTransaction(_))));
}

#[test]
fn a_plans_finished_message_matches_the_stream() {
    let outcome = Outcome {
        first_kept_message_id: "kept-1".to_string(),
        read_files: vec!["a.rs".to_string()],
        modified_files: vec!["b.rs".to_string()],
        user_messages: String::new(),
        tokens_before: 180_000,
        summarized_tokens: 160_000,
    };
    let plan = crate::compaction::Plan {
        prompt_text: String::new(),
        max_output_tokens: None,
        outcome,
    };
    let message = plan.finished_message("summary-1", "## Goal\nShip it.");
    let Some(api::message::Message::Summarization(api::message::Summarization {
        finished_duration: Some(_),
        summary_type: Some(api::message::summarization::SummaryType::ConversationSummary(stored)),
    })) = message.message
    else {
        panic!("expected a finished conversation summary");
    };
    assert_eq!(
        stored.summary,
        "## Goal\nShip it.\n\n<read-files>\na.rs\n</read-files>\n\n\
         <modified-files>\nb.rs\n</modified-files>"
    );

    let mut emitter = compacting_emitter();
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Text("## Goal\nShip it.".to_string()));
    let streamed = actions_of(&emitter.finish(StopReason::EndTurn))
        .into_iter()
        .find_map(|action| match action {
            Action::UpdateTaskMessage(update) => match update.message?.message? {
                api::message::Message::Summarization(summarization) => summarization.summary_type,
                _ => None,
            },
            _ => None,
        });
    let Some(api::message::summarization::SummaryType::ConversationSummary(mut streamed)) =
        streamed
    else {
        panic!("expected the stream to finish the summary");
    };
    streamed.summary = stored.summary.clone();
    assert_eq!(streamed, stored);
}

#[test]
fn a_finished_compaction_reports_the_compacted_context() {
    let mut emitter = compacting_emitter();
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Text("## Goal\nShip it.".to_string()));
    let _ = emitter.on_delta(Delta::Usage(TokenUsage {
        input: 9_000,
        output: 700,
        ..Default::default()
    }));

    let events = emitter.finish(StopReason::EndTurn);
    let (input, kept) = context_split(&events).expect("a context report");
    assert!(input > 20_000 && input < 20_200, "{input}");
    assert_eq!(kept, 0);
    // The billed usage is the summary request's own.
    assert_eq!(finished_of(&events).token_usage[0].total_input, 9_000);
}

#[test]
fn an_overflowed_compaction_is_still_rolled_back() {
    let mut emitter = compacting_emitter();
    let _ = emitter.start();

    let events = emitter.finish(StopReason::ContextWindowExceeded);
    assert!(matches!(
        actions_of(&events).as_slice(),
        [Action::RollbackTransaction(_)]
    ));
    assert_eq!(context_split(&events), None);
}

#[test]
fn a_summary_streams_no_reasoning_message() {
    let mut emitter = compacting_emitter();
    let _ = emitter.start();
    assert!(
        emitter
            .on_delta(Delta::Reasoning("thinking".to_string()))
            .is_empty()
    );
}

#[test]
fn a_retry_after_compaction_stores_no_second_question() {
    let mut request = request_with_input_type(
        "task-1",
        api::request::input::Type::ResumeConversation(Default::default()),
    );
    request.task_context = Some(api::request::TaskContext {
        tasks: vec![api::Task {
            id: "task-1".to_string(),
            messages: vec![api::Message {
                id: "q1".to_string(),
                message: Some(api::message::Message::UserQuery(api::message::UserQuery {
                    query: "the question".to_string(),
                    ..Default::default()
                })),
                ..Default::default()
            }],
            ..Default::default()
        }],
    });

    let stored = stored_messages(&Emitter::new(&request).start());
    assert!(
        matches!(
            stored.as_slice(),
            [api::message::Message::SystemQuery(
                api::message::SystemQuery {
                    r#type: Some(api::message::system_query::Type::ResumeConversation(_)),
                    ..
                }
            )]
        ),
        "{stored:?}"
    );
}

fn assert_failed_summary(events: &[api::ResponseEvent], expected_message: &str) {
    assert!(
        matches!(
            actions_of(events).as_slice(),
            [Action::RollbackTransaction(_)]
        ),
        "a failed summary leaves nothing behind: {:?}",
        actions_of(events)
    );
    let Some(api::response_event::stream_finished::Reason::InternalError(error)) =
        finished_of(events).reason.as_ref()
    else {
        panic!(
            "expected an internal error, got {:?}",
            finished_of(events).reason
        );
    };
    assert_eq!(error.message, expected_message);
    assert_eq!(context_split(events), None);
}

#[test]
fn a_summary_cut_off_by_the_output_limit_is_rolled_back() {
    let mut emitter = compacting_emitter();
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Text("## Goal\nShip".to_string()));
    assert_failed_summary(
        &emitter.finish(StopReason::MaxTokens),
        "The summary reached its output limit before it was finished.",
    );
}

#[test]
fn an_empty_summary_is_rolled_back() {
    let mut emitter = compacting_emitter();
    let _ = emitter.start();
    let _ = emitter.on_delta(Delta::Text("  \n ".to_string()));
    assert_failed_summary(
        &emitter.finish(StopReason::EndTurn),
        "The model returned an empty summary.",
    );
}

#[test]
fn a_summary_that_stopped_for_another_reason_is_rolled_back() {
    for reason in [StopReason::Other, StopReason::ToolUse] {
        let mut emitter = compacting_emitter();
        let _ = emitter.start();
        let _ = emitter.on_delta(Delta::Text("## Goal".to_string()));
        assert_failed_summary(
            &emitter.finish(reason),
            "The model did not finish the summary.",
        );
    }
}

#[test]
fn results_are_stored_before_the_question() {
    use api::request::input::user_inputs::UserInput;
    use api::request::input::user_inputs::user_input::Input;

    let request = request_with_input_type(
        "task-1",
        api::request::input::Type::UserInputs(api::request::input::UserInputs {
            inputs: vec![
                UserInput {
                    input: Some(Input::UserQuery(api::request::input::UserQuery {
                        query: "use snake_case".to_string(),
                        ..Default::default()
                    })),
                },
                UserInput {
                    input: Some(Input::ToolCallResult(api::request::input::ToolCallResult {
                        tool_call_id: "call-1".to_string(),
                        ..Default::default()
                    })),
                },
            ],
        }),
    );

    let stored = stored_messages(&Emitter::new(&request).start());
    assert!(
        matches!(
            stored.as_slice(),
            [
                api::message::Message::ToolCallResult(_),
                api::message::Message::UserQuery(_)
            ]
        ),
        "{stored:?}"
    );
}
