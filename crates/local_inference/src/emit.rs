//! Turns a stream of provider [`Delta`]s into the [`api::ResponseEvent`]s that the client
//! applies.
//!
//! The client owns the conversation state. Before it sends a request it has already made the
//! task and the exchange that this reply belongs to, so the normal path only adds messages to
//! that task. A `CreateTask` goes out only when the request carried no task at all.
//!
//! The event order for one reply is:
//!
//! ```text
//! Init
//! CreateTask               (only when the request carried no task, outside the transaction)
//! BeginTransaction
//!   AddMessagesToTask        (the tool results and the question that the request carried)
//!   AddMessagesToTask        (the first piece of text, which makes the message)
//!   AppendToMessageContent   (every later piece, appended to the same message)
//!   AddMessagesToTask        (one message per tool call, once the arguments are whole)
//! CommitTransaction
//! Finished(Done)
//! ```
//!
//! A request the provider rejects for not fitting in the context window ends the same way, with
//! `Finished(ContextWindowExceeded)` in place of `Finished(Done)`, so the client can react to it
//! rather than to a bare HTTP error.

use std::collections::{BTreeMap, HashSet};

use agent_harness::budget::TokenEstimate;
use serde_json::Value;
use uuid::Uuid;
use warp_multi_agent_api as api;
use warp_multi_agent_api::client_action::Action;

use crate::compaction::Outcome;
use crate::convert::{ToolResult, ToolUse, Turn};
use crate::mcp::McpCatalog;
use crate::provider::{Delta, StopReason, TokenUsage};
use crate::recall::{self, Archive};
use crate::{convert, inputs, tools};

/// Builds the response events for one reply.
pub struct Emitter {
    conversation_id: String,
    request_id: String,
    task_id: String,
    /// True when the request carried no task, so the client has nothing to add messages to.
    needs_create_task: bool,
    /// The message that streamed text is appended to, once it exists.
    text_message_id: Option<String>,
    /// The message that streamed reasoning is appended to, once it exists.
    reasoning_message_id: Option<String>,
    /// The input this reply answers, in the form that the task keeps: the tool results that the
    /// request carried, then its question.
    ///
    /// The client sends these in `Request::input` and keeps its own copy for the blocks it draws,
    /// but it never puts them in the task. Warp's server did that, and everything that reads a
    /// conversation back still expects them to be there. See [`Self::start`].
    stored_inputs: Vec<api::message::Message>,
    /// The message that holds a conversation summary, when this reply is one.
    ///
    /// A `/compact` request is answered with a `Summarization` message, not with agent text. The
    /// client shows it as a summary, and a later request reads it back as the start of the
    /// conversation. See [`crate::convert`].
    summary_message_id: Option<String>,
    /// What a compacting summary records when it finishes. See [`crate::compaction`].
    compaction: Option<Outcome>,
    /// The summary streamed so far.
    summary_estimate: TokenEstimate,
    /// Whether the streamed summary holds anything but whitespace.
    summary_has_text: bool,
    /// When the reply began, for the duration that a finished summary carries.
    started_at: chrono::DateTime<chrono::Utc>,
    /// Tool calls being assembled, keyed by the index in the reply.
    pending_tools: BTreeMap<usize, PendingTool>,
    /// The MCP tools this reply may call.
    mcp: McpCatalog,
    /// The model that the request names, reported with the token usage.
    model_id: String,
    /// The usage of the provider request that is being answered.
    usage: TokenUsage,
    /// The usage of the requests before it, when the reply took more than one.
    earlier_usage: Vec<api::response_event::stream_finished::TokenUsage>,
    /// What `recall_history` searches, when this reply is offered it.
    archive: Option<Archive>,
    /// The text and the reasoning of the current provider request.
    round_text: String,
    round_reasoning: String,
    /// True when later requests send this reply's reasoning back, so it stays in the context.
    replays_reasoning: bool,
    /// The reasoning streamed so far, for a provider that does not count it.
    reasoning_estimate: TokenEstimate,
}

struct PendingTool {
    id: String,
    name: String,
    /// The JSON arguments, which arrive in fragments.
    arguments: String,
}

impl Emitter {
    /// Reads the conversation and task identity out of the request.
    ///
    /// The proto no longer carries an active task id, so the last task is taken as the active
    /// one. That matches the client, which registers exactly one exchange for each request and
    /// appends the newest task last.
    pub fn new(request: &api::Request) -> Self {
        let conversation_id = request
            .metadata
            .as_ref()
            .map(|metadata| metadata.conversation_id.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(new_id);

        let existing_task_id = request
            .task_context
            .as_ref()
            .and_then(|context| context.tasks.last())
            .map(|task| task.id.clone())
            .filter(|id| !id.is_empty());

        let needs_create_task = existing_task_id.is_none();

        Self {
            conversation_id,
            request_id: new_id(),
            task_id: existing_task_id.unwrap_or_else(new_id),
            needs_create_task,
            text_message_id: None,
            reasoning_message_id: None,
            stored_inputs: stored_inputs_from_request(request),
            summary_message_id: is_summarize_request(request).then(new_id),
            compaction: None,
            summary_estimate: TokenEstimate::default(),
            summary_has_text: false,
            started_at: chrono::Utc::now(),
            pending_tools: BTreeMap::new(),
            mcp: McpCatalog::from_request(request),
            model_id: request
                .settings
                .as_ref()
                .and_then(|settings| settings.model_config.as_ref())
                .map(|config| config.base.clone())
                .unwrap_or_default(),
            usage: TokenUsage::default(),
            earlier_usage: Vec::new(),
            archive: None,
            round_text: String::new(),
            round_reasoning: String::new(),
            replays_reasoning: false,
            reasoning_estimate: TokenEstimate::default(),
        }
    }

    /// Records whether later requests send this reply's reasoning back. See
    /// [`crate::ProviderTarget::replays_reasoning`].
    pub fn replaying_reasoning(mut self, replays_reasoning: bool) -> Self {
        self.replays_reasoning = replays_reasoning;
        self
    }

    /// Lets the reply call `recall_history`, which searches `archive`.
    pub(crate) fn with_archive(mut self, archive: Option<Archive>) -> Self {
        self.archive = archive;
        self
    }

    /// Records the cut, files and token counts that a summary request's summary finishes with.
    pub(crate) fn with_compaction(mut self, outcome: Outcome) -> Self {
        self.compaction = Some(outcome);
        self
    }

    /// The events that open the reply.
    pub fn start(&mut self) -> Vec<api::ResponseEvent> {
        let mut events = vec![event(api::response_event::Type::Init(
            api::response_event::StreamInit {
                conversation_id: self.conversation_id.clone(),
                request_id: self.request_id.clone(),
                run_id: String::new(),
            },
        ))];

        // The task is created outside the transaction: rolling back a failed attempt must not take
        // the conversation's root task with it, since the retry adds to that task.
        if self.needs_create_task {
            events.push(actions_event(vec![Action::CreateTask(
                api::client_action::CreateTask {
                    task: Some(api::Task {
                        id: self.task_id.clone(),
                        ..Default::default()
                    }),
                },
            )]));
        }
        let mut actions = vec![Action::BeginTransaction(Default::default())];

        // Store the input before the reply to it.
        //
        // The client sends the question and the tool results in `Request::input`, not as
        // messages, and Warp's server was what echoed them back so the client could keep them.
        // Without that echo the task holds the reply and the tool calls but not what prompted them
        // or what they returned, which breaks two things at once:
        //
        // - The history panel drops the conversation. `AgentConversationSummary` reads its
        //   `initial_query` by looking for a `UserQuery` in the root task, finds none, and logs
        //   `missing an initial query`.
        // - A later request replays the task to the model, so the model is shown its own past
        //   replies and tool calls without the questions that prompted them or the results they
        //   returned.
        //
        // This does not double up in the UI. A stored question or tool result has no client
        // output representation, so `Task::add_messages` only adds it to the task's message
        // list, which is what gets persisted and replayed; the exchange the client made for this
        // request already holds its own copy.
        let stored_inputs = std::mem::take(&mut self.stored_inputs);
        if !stored_inputs.is_empty() {
            actions.push(Action::AddMessagesToTask(
                api::client_action::AddMessagesToTask {
                    task_id: self.task_id.clone(),
                    messages: stored_inputs
                        .into_iter()
                        .map(|inner| api::Message {
                            id: new_id(),
                            task_id: self.task_id.clone(),
                            message: Some(inner),
                            ..Default::default()
                        })
                        .collect(),
                },
            ));
        }

        // The summary starts out empty and unfinished, which is how the client knows that a
        // summary is being written. The text is appended as it streams.
        if let Some(id) = self.summary_message_id.as_ref() {
            actions.push(add_action(
                &self.task_id,
                id,
                api::message::Message::Summarization(summarization(String::new(), None)),
            ));
        }

        events.push(actions_event(actions));
        events
    }

    /// The events for one piece of the reply. A piece often produces nothing, because tool
    /// arguments are only sent once they are whole.
    pub fn on_delta(&mut self, delta: Delta) -> Vec<api::ResponseEvent> {
        let actions = match delta {
            Delta::Text(text) => self.on_text(text),
            Delta::Reasoning(text) => self.on_reasoning(text),
            Delta::ToolCallStart { index, id, name } => {
                self.pending_tools.insert(
                    index,
                    PendingTool {
                        id,
                        name,
                        arguments: String::new(),
                    },
                );
                Vec::new()
            }
            Delta::ToolCallArguments { index, fragment } => {
                if let Some(pending) = self.pending_tools.get_mut(&index) {
                    pending.arguments.push_str(&fragment);
                }
                Vec::new()
            }
            // The caller ends the reply with `finish`, so that a stop from the provider and a
            // stream that simply closes take the same path. An error ends the stream instead.
            Delta::Stop(_) | Delta::Error { .. } => Vec::new(),
            Delta::Usage(usage) => {
                self.usage.merge(usage);
                Vec::new()
            }
        };

        if actions.is_empty() {
            Vec::new()
        } else {
            vec![actions_event(actions)]
        }
    }

    /// The event that undoes everything the reply stored, for a request that failed before the
    /// provider replied and is not to be kept.
    pub fn rollback(&self) -> api::ResponseEvent {
        actions_event(vec![Action::RollbackTransaction(Default::default())])
    }

    /// The model that the request names.
    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// How much of the context the conversation takes up once this reply is in it, when the
    /// provider reported its input.
    ///
    /// The proto has no field for this, so it rides on `ConversationUsageMetadata`, whose
    /// `total_input_tokens` is the input of the latest call: that field holds this request's input,
    /// and the context segments split the total into the request ([`SegmentType::ConversationHistory`])
    /// and the part of the reply that later requests carry ([`SegmentType::Other`]). That part is
    /// the output less the reasoning, unless the reasoning is sent back. Where the provider does not
    /// count reasoning (Anthropic), it is estimated from the reasoning text that streamed; thinking
    /// that streams no text is counted as kept, an overestimate the next request corrects.
    fn context_usage(
        &self,
    ) -> Option<api::response_event::stream_finished::ConversationUsageMetadata> {
        use api::response_event::stream_finished::{
            ContextWindowSegment, ContextWindowSegmentType as SegmentType,
        };

        if self.usage.input == 0 {
            return None;
        }
        let reasoning = if self.replays_reasoning {
            0
        } else if self.usage.reasoning > 0 {
            u64::from(self.usage.reasoning)
        } else {
            self.reasoning_estimate.tokens()
        };
        let kept_output = u64::from(self.usage.output).saturating_sub(reasoning);
        let segment = |segment_type: SegmentType, tokens: u64| ContextWindowSegment {
            segment_type: segment_type as i32,
            token_count: u32::try_from(tokens).unwrap_or(u32::MAX),
        };
        Some(
            api::response_event::stream_finished::ConversationUsageMetadata {
                total_input_tokens: self.usage.input,
                context_window_segments: vec![
                    segment(
                        SegmentType::ConversationHistory,
                        u64::from(self.usage.input),
                    ),
                    segment(SegmentType::Other, kept_output),
                ],
                ..Default::default()
            },
        )
    }

    /// The usage the provider reported, if it reported any.
    fn token_usage(&self) -> Option<api::response_event::stream_finished::TokenUsage> {
        (self.usage != TokenUsage::default()).then(|| {
            api::response_event::stream_finished::TokenUsage {
                model_id: self.model_id.clone(),
                total_input: self.usage.input,
                output: self.usage.output,
                input_cache_read: self.usage.cache_read,
                input_cache_write: self.usage.cache_write,
                ..Default::default()
            }
        })
    }

    /// Answers a round of the reply in which the model only called `recall_history`: the events
    /// that store the calls and their results, and the turns that the next provider request adds.
    ///
    /// `None` when the round called nothing or a tool that the client runs. [`Self::finish`] then
    /// ends the reply.
    pub(crate) fn answer_recalls(&mut self) -> Option<(Vec<api::ResponseEvent>, [Turn; 2])> {
        self.archive.as_ref()?;
        if self.pending_tools.is_empty()
            || !self
                .pending_tools
                .values()
                .all(|pending| pending.name == recall::NAME)
        {
            return None;
        }
        let pending = std::mem::take(&mut self.pending_tools);
        let mut tool_calls = Vec::new();
        let mut results = Vec::new();
        let mut call_messages = Vec::new();
        let mut result_messages = Vec::new();
        for call in pending.into_values() {
            let arguments = parse_arguments(&call.arguments);
            let content = self.recall(&arguments);
            call_messages.push(message(api::message::Message::ToolCall(
                recall::call_to_proto(&call.id, &arguments),
            )));
            result_messages.push(message(api::message::Message::ToolCallResult(
                recall::result_to_proto(&call.id, &content),
            )));
            tool_calls.push(ToolUse {
                id: call.id.clone(),
                name: call.name,
                arguments,
            });
            results.push(ToolResult {
                id: call.id,
                content,
                is_error: false,
            });
        }
        call_messages.append(&mut result_messages);
        let events = vec![actions_event(vec![Action::AddMessagesToTask(
            api::client_action::AddMessagesToTask {
                task_id: self.task_id.clone(),
                messages: call_messages,
            },
        )])];

        // What follows is a new message after the results, and is counted on its own.
        self.earlier_usage.extend(self.token_usage());
        self.usage = TokenUsage::default();
        self.reasoning_estimate = TokenEstimate::default();
        self.text_message_id = None;
        self.reasoning_message_id = None;
        let turns = [
            Turn::Assistant {
                text: std::mem::take(&mut self.round_text),
                reasoning: std::mem::take(&mut self.round_reasoning),
                tool_calls,
            },
            Turn::ToolResults(results),
        ];
        Some((events, turns))
    }

    fn recall(&self, arguments: &Value) -> String {
        self.archive
            .as_ref()
            .map(|archive| archive.answer(arguments))
            .unwrap_or_default()
    }

    /// The events that close the reply: the tool calls, then the commit and the finish.
    pub fn finish(&mut self, reason: StopReason) -> Vec<api::ResponseEvent> {
        if self.usage != TokenUsage::default() {
            log::debug!(
                "{} reported usage: {} input ({} read from cache, {} written to cache), {} output",
                self.model_id,
                self.usage.input,
                self.usage.cache_read,
                self.usage.cache_write,
                self.usage.output
            );
        }
        let mut actions = Vec::new();
        // A reply cut off by the context window is not run or kept as a finished summary: its tool
        // arguments may be incomplete, and the summary may be partial.
        let overflowed = reason == StopReason::ContextWindowExceeded;

        // A summary is text only. A tool call that came with it has nothing to run it.
        let pending_tools = std::mem::take(&mut self.pending_tools);
        let pending_tools = if self.summary_message_id.is_some() || overflowed {
            BTreeMap::new()
        } else {
            pending_tools
        };
        let mut recalled = Vec::new();
        let mut tool_messages = pending_tools
            .into_values()
            .filter_map(|pending| {
                let arguments = parse_arguments(&pending.arguments);
                // Called along with a tool that the client runs: the next request shows the model
                // both results.
                if pending.name == recall::NAME && self.archive.is_some() {
                    let content = self.recall(&arguments);
                    recalled.push(message(api::message::Message::ToolCallResult(
                        recall::result_to_proto(&pending.id, &content),
                    )));
                    return Some(message(api::message::Message::ToolCall(
                        recall::call_to_proto(&pending.id, &arguments),
                    )));
                }
                let call = tools::to_proto(&pending.id, &pending.name, &arguments)
                    .or_else(|| self.mcp.to_proto(&pending.id, &pending.name, &arguments))?;
                Some(message(api::message::Message::ToolCall(call)))
            })
            .collect::<Vec<_>>();
        tool_messages.append(&mut recalled);

        if !tool_messages.is_empty() {
            actions.push(Action::AddMessagesToTask(
                api::client_action::AddMessagesToTask {
                    task_id: self.task_id.clone(),
                    messages: tool_messages,
                },
            ));
        }

        // A summary only counts when the model ended it on its own and wrote something: one cut
        // off (by the window or the output limit) or empty would stand in for the conversation
        // with less than it held.
        let summary_failure = self
            .summary_message_id
            .is_some()
            .then(|| summary_failure(reason, self.summary_has_text))
            .flatten();

        let mut compacted_context = None;
        if let Some(id) = self
            .summary_message_id
            .clone()
            .filter(|_| summary_failure.is_none())
        {
            let (finished, paths, tokens_after) = self.finished_summary(&id, &mut actions);
            compacted_context = tokens_after;
            actions.push(Action::UpdateTaskMessage(
                api::client_action::UpdateTaskMessage {
                    task_id: self.task_id.clone(),
                    message: Some(api::Message {
                        id,
                        task_id: self.task_id.clone(),
                        message: Some(api::message::Message::Summarization(finished)),
                        ..Default::default()
                    }),
                    mask: Some(prost_types::FieldMask { paths }),
                },
            ));
        }

        // A failed summary is undone, so the task holds no summary that never finishes or that
        // stands in for the conversation with too little; anything else keeps what it stored, as
        // a failed request does.
        if summary_failure.is_some() {
            actions.push(Action::RollbackTransaction(Default::default()));
        } else {
            actions.push(Action::CommitTransaction(Default::default()));
        }
        let finish = summary_failure.unwrap_or_else(|| finish_reason(reason));
        // A summary request's own input is not the conversation, so only a finished compaction
        // reports how full the context is.
        let conversation_usage_metadata = match (compacted_context, &self.summary_message_id) {
            (Some(tokens), _) => Some(compacted_context_usage(tokens)),
            (None, Some(_)) => None,
            (None, None) => self.context_usage(),
        };

        vec![
            actions_event(actions),
            event(api::response_event::Type::Finished(
                api::response_event::StreamFinished {
                    reason: Some(finish),
                    token_usage: std::mem::take(&mut self.earlier_usage)
                        .into_iter()
                        .chain(self.token_usage())
                        .collect(),
                    conversation_usage_metadata,
                    ..Default::default()
                },
            )),
        ]
    }

    /// The finished form of the summary, the mask paths that set it, and the context the
    /// conversation uses after it when it compacted the conversation. A compacting summary's file
    /// lists are appended to its text first, so a later request shows them to the model too.
    fn finished_summary(
        &self,
        id: &str,
        actions: &mut Vec<Action>,
    ) -> (api::message::Summarization, Vec<String>, Option<u64>) {
        let elapsed = prost_types::Duration {
            seconds: (chrono::Utc::now() - self.started_at).num_seconds().max(0),
            nanos: 0,
        };
        let mut finished = summarization(String::new(), Some(elapsed));
        let mut paths = vec!["summarization.finished_duration".to_string()];
        let Some(outcome) = self.compaction.as_ref() else {
            return (finished, paths, None);
        };

        let appendix = outcome.appendix();
        if !appendix.is_empty() {
            actions.push(append_action(
                &self.task_id,
                id,
                api::message::Message::Summarization(summarization(appendix.clone(), None)),
                "summarization.conversation_summary.summary",
            ));
        }
        let mut estimate = self.summary_estimate;
        estimate.add(&appendix);
        let tokens_after = outcome.tokens_after(estimate.tokens());

        // The text is already in the message, and the mask leaves it alone.
        finished.summary_type = Some(
            api::message::summarization::SummaryType::ConversationSummary(
                outcome.recorded_summary(String::new(), tokens_after),
            ),
        );
        paths.extend(
            [
                "first_kept_message_id",
                "read_files",
                "modified_files",
                "tokens_before",
                "tokens_after",
            ]
            .map(|field| format!("summarization.conversation_summary.{field}")),
        );
        (finished, paths, Some(tokens_after))
    }

    fn on_text(&mut self, text: String) -> Vec<Action> {
        if let Some(id) = self.summary_message_id.as_ref() {
            self.summary_estimate.add(&text);
            self.summary_has_text |= !text.trim().is_empty();
            return vec![append_action(
                &self.task_id,
                id,
                api::message::Message::Summarization(summarization(text, None)),
                "summarization.conversation_summary.summary",
            )];
        }
        if self.archive.is_some() {
            self.round_text.push_str(&text);
        }
        match self.text_message_id.clone() {
            Some(id) => vec![append_action(
                &self.task_id,
                &id,
                api::message::Message::AgentOutput(api::message::AgentOutput { text }),
                "agent_output.text",
            )],
            None => {
                let id = new_id();
                self.text_message_id = Some(id.clone());
                vec![add_action(
                    &self.task_id,
                    &id,
                    api::message::Message::AgentOutput(api::message::AgentOutput { text }),
                )]
            }
        }
    }

    fn on_reasoning(&mut self, reasoning: String) -> Vec<Action> {
        self.reasoning_estimate.add(&reasoning);
        // A summary's reasoning would replay as an empty reply after the summary.
        if self.summary_message_id.is_some() {
            return Vec::new();
        }
        if self.archive.is_some() {
            self.round_reasoning.push_str(&reasoning);
        }
        match self.reasoning_message_id.clone() {
            Some(id) => vec![append_action(
                &self.task_id,
                &id,
                api::message::Message::AgentReasoning(api::message::AgentReasoning {
                    reasoning,
                    ..Default::default()
                }),
                "agent_reasoning.reasoning",
            )],
            None => {
                let id = new_id();
                self.reasoning_message_id = Some(id.clone());
                vec![add_action(
                    &self.task_id,
                    &id,
                    api::message::Message::AgentReasoning(api::message::AgentReasoning {
                        reasoning,
                        ..Default::default()
                    }),
                )]
            }
        }
    }
}

/// Reads the input that this request answers, in the form that the client stores in a task, in
/// the order that [`crate::convert`] shows it to the model.
///
/// Tool results are stored with [`convert::stored_result`], so a replay shows the model what it
/// saw this time. A result without a call id cannot answer a call, and a result that the task
/// already holds is one that a failed request stored before this retry, so neither is stored.
fn stored_inputs_from_request(request: &api::Request) -> Vec<api::message::Message> {
    use api::request::input::Type;
    use api::request::input::user_inputs::user_input::Input as UserInput;

    let stored_ids = request
        .task_context
        .iter()
        .flat_map(|context| &context.tasks)
        .flat_map(|task| &task.messages)
        .filter_map(|message| match message.message.as_ref()? {
            api::message::Message::ToolCallResult(result) => Some(result.tool_call_id.as_str()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let stored_result = |result: &api::request::input::ToolCallResult| {
        (!result.tool_call_id.is_empty() && !stored_ids.contains(result.tool_call_id.as_str()))
            .then(|| api::message::Message::ToolCallResult(convert::stored_result(result)))
    };

    #[allow(deprecated)]
    match request
        .input
        .as_ref()
        .and_then(|input| input.r#type.as_ref())
    {
        // The results answer the calls that end the stored conversation, so they come first; a
        // question sent with them (a steer) follows, whatever order the request listed them in.
        Some(Type::UserInputs(inputs)) => inputs
            .inputs
            .iter()
            .filter_map(|entry| match entry.input.as_ref()? {
                UserInput::ToolCallResult(result) => stored_result(result),
                UserInput::UserQuery(_)
                | UserInput::CliAgentUserQuery(_)
                | UserInput::MessagesReceivedFromAgents(_)
                | UserInput::EventsFromAgents(_)
                | UserInput::PassiveSuggestionResult(_)
                | UserInput::OrchestrationConfigUpdate(_)
                | UserInput::ConversationHandoff(_) => None,
            })
            .chain(stored_input_from_request(request))
            .collect(),
        Some(Type::ToolCallResult(result)) => stored_result(result).into_iter().collect(),
        _ => stored_input_from_request(request).into_iter().collect(),
    }
}

/// Reads the input other than tool results that this request answers, in the form that the
/// client stores in a task.
///
/// A request whose input is a set of tool results — the next step of an agent loop — carries no
/// question, and must not be given one. Only the first request of a turn has it.
///
/// Most inputs are stored as the question they stand for. The ones that are not a question have
/// their own stored message, which is what Warp's server stored for them, and which the client
/// already knows to leave out of the blocks it draws: a system query for `/compact`, `/continue`,
/// new projects and clones; `InvokeSkill` for a skill; `CodeReview` for review comments.
/// `/init` has no stored form of its own, so its prompt is stored as a question. [`crate::convert`]
/// reads each of them back into the same text that the input produced.
///
/// The deprecated `UserQuery` input variant is still read, because a conversation that an older
/// client started can carry it.
#[allow(deprecated)]
fn stored_input_from_request(request: &api::Request) -> Option<api::message::Message> {
    use api::message::system_query::Type as SystemQuery;
    use api::request::input::Type;
    use api::request::input::user_inputs::user_input::Input as UserInput;

    let user_query = |query: String| {
        // An empty question is not one. Storing it would leave the history panel with a blank
        // title and tell the model nothing.
        (!query.is_empty()).then(|| {
            api::message::Message::UserQuery(api::message::UserQuery {
                query,
                ..Default::default()
            })
        })
    };
    let system_query = |inner: SystemQuery| {
        Some(api::message::Message::SystemQuery(
            api::message::SystemQuery {
                r#type: Some(inner),
                ..Default::default()
            },
        ))
    };

    match request.input.as_ref()?.r#type.as_ref()? {
        Type::UserInputs(inputs) => inputs.inputs.iter().find_map(|entry| {
            let UserInput::UserQuery(query) = entry.input.as_ref()? else {
                return None;
            };
            if query.query.is_empty() {
                return None;
            }
            // `Attachment` and `UserQueryMode` are the same types on both messages, so the extra
            // fields carry over as they are. `context` has no counterpart on the input, so a
            // stored query has none either.
            Some(api::message::Message::UserQuery(api::message::UserQuery {
                query: query.query.clone(),
                referenced_attachments: query.referenced_attachments.clone(),
                mode: query.mode,
                intended_agent: query.intended_agent,
                ..Default::default()
            }))
        }),
        Type::UserQuery(query) => user_query(query.query.clone()),
        Type::QueryWithCannedResponse(canned) => user_query(canned.query.clone()),
        Type::InitProjectRules(_) => user_query(inputs::INIT_PROJECT_RULES.to_string()),
        Type::SummarizeConversation(summarize) => system_query(SystemQuery::SummarizeConversation(
            api::message::SummarizeConversation {
                prompt: summarize.prompt.clone(),
            },
        )),
        Type::ResumeConversation(_) => system_query(SystemQuery::ResumeConversation(
            api::message::ResumeConversation {},
        )),
        Type::CreateNewProject(project) => system_query(SystemQuery::CreateNewProject(
            api::message::CreateNewProject {
                query: project.query.clone(),
            },
        )),
        Type::CloneRepository(clone) => system_query(SystemQuery::CloneRepository(
            api::message::CloneRepository {
                url: clone.url.clone(),
            },
        )),
        Type::InvokeSkill(invoke) => Some(api::message::Message::InvokeSkill(
            api::message::InvokeSkill {
                skill: invoke.skill.clone(),
                user_query: invoke
                    .user_query
                    .as_ref()
                    .map(|query| api::message::UserQuery {
                        query: query.query.clone(),
                        referenced_attachments: query.referenced_attachments.clone(),
                        mode: query.mode,
                        intended_agent: query.intended_agent,
                        ..Default::default()
                    }),
            },
        )),
        Type::CodeReview(review) => {
            let Some(api::request::input::code_review::Operation::InitialReviewComments(initial)) =
                review.operation.as_ref()
            else {
                return None;
            };
            Some(api::message::Message::CodeReview(
                api::message::CodeReview {
                    comments: Some(api::ReviewComments {
                        pending_comments: initial.review_comments.clone(),
                        completed_comments: Vec::new(),
                        diff_set: initial.diff_set.clone(),
                    }),
                },
            ))
        }
        _ => None,
    }
}

/// True when the request asks for a conversation summary.
fn is_summarize_request(request: &api::Request) -> bool {
    matches!(
        request
            .input
            .as_ref()
            .and_then(|input| input.r#type.as_ref()),
        Some(api::request::input::Type::SummarizeConversation(_))
    )
}

/// How full the context is after a compaction: the summary request's own input is not the
/// conversation, so the compacted estimate is reported in its place.
fn compacted_context_usage(
    tokens: u64,
) -> api::response_event::stream_finished::ConversationUsageMetadata {
    use api::response_event::stream_finished::{
        ContextWindowSegment, ContextWindowSegmentType as SegmentType,
    };

    let tokens = u32::try_from(tokens).unwrap_or(u32::MAX);
    api::response_event::stream_finished::ConversationUsageMetadata {
        total_input_tokens: tokens,
        context_window_segments: [
            (SegmentType::ConversationHistory, tokens),
            (SegmentType::Other, 0),
        ]
        .map(|(segment_type, token_count)| ContextWindowSegment {
            segment_type: segment_type as i32,
            token_count,
        })
        .to_vec(),
        ..Default::default()
    }
}

/// A conversation summary message, with `finished_duration` set once the summary is done.
fn summarization(
    text: String,
    finished: Option<prost_types::Duration>,
) -> api::message::Summarization {
    api::message::Summarization {
        finished_duration: finished,
        summary_type: Some(
            api::message::summarization::SummaryType::ConversationSummary(
                api::message::summarization::ConversationSummary {
                    summary: text,
                    ..Default::default()
                },
            ),
        ),
    }
}

/// Reads the collected argument fragments.
///
/// A model that calls a tool with no arguments sends nothing, and a model that is cut off part
/// way sends a fragment that is not valid JSON. Both become an empty object, so that the tool
/// converter can decide whether the call is usable.
fn parse_arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return Value::Object(Default::default());
    }
    serde_json::from_str(raw).unwrap_or_else(|_| Value::Object(Default::default()))
}

fn add_action(task_id: &str, message_id: &str, inner: api::message::Message) -> Action {
    Action::AddMessagesToTask(api::client_action::AddMessagesToTask {
        task_id: task_id.to_string(),
        messages: vec![api::Message {
            id: message_id.to_string(),
            task_id: task_id.to_string(),
            message: Some(inner),
            ..Default::default()
        }],
    })
}

fn append_action(
    task_id: &str,
    message_id: &str,
    inner: api::message::Message,
    mask_path: &str,
) -> Action {
    Action::AppendToMessageContent(api::client_action::AppendToMessageContent {
        task_id: task_id.to_string(),
        message: Some(api::Message {
            id: message_id.to_string(),
            task_id: task_id.to_string(),
            message: Some(inner),
            ..Default::default()
        }),
        mask: Some(prost_types::FieldMask {
            paths: vec![mask_path.to_string()],
        }),
    })
}

fn message(inner: api::message::Message) -> api::Message {
    api::Message {
        id: new_id(),
        message: Some(inner),
        ..Default::default()
    }
}

fn event(r#type: api::response_event::Type) -> api::ResponseEvent {
    api::ResponseEvent {
        r#type: Some(r#type),
    }
}

fn actions_event(actions: Vec<Action>) -> api::ResponseEvent {
    event(api::response_event::Type::ClientActions(
        api::response_event::ClientActions {
            actions: actions
                .into_iter()
                .map(|action| api::ClientAction {
                    action: Some(action),
                })
                .collect(),
        },
    ))
}

/// Why a summary that stopped for `reason` failed, as the finish reason the client gets, or
/// `None` when it finished.
fn summary_failure(
    reason: StopReason,
    has_text: bool,
) -> Option<api::response_event::stream_finished::Reason> {
    use api::response_event::stream_finished::{InternalError, Reason};

    let message = match reason {
        StopReason::EndTurn if has_text => return None,
        StopReason::ContextWindowExceeded => return Some(finish_reason(reason)),
        StopReason::EndTurn => "The model returned an empty summary.",
        StopReason::MaxTokens => "The summary reached its output limit before it was finished.",
        StopReason::ToolUse | StopReason::Other => "The model did not finish the summary.",
    };
    Some(Reason::InternalError(InternalError {
        message: message.to_string(),
    }))
}

fn finish_reason(reason: StopReason) -> api::response_event::stream_finished::Reason {
    use api::response_event::stream_finished::Reason;

    match reason {
        StopReason::MaxTokens => Reason::MaxTokenLimit(Default::default()),
        StopReason::ContextWindowExceeded => Reason::ContextWindowExceeded(Default::default()),
        // A tool-use stop is a normal end of the reply: the client runs the tools and sends the
        // results back in the next request.
        StopReason::EndTurn | StopReason::ToolUse => Reason::Done(Default::default()),
        StopReason::Other => Reason::Other(Default::default()),
    }
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

#[cfg(test)]
#[path = "emit_tests.rs"]
mod tests;
