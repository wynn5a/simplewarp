//! A conversation to evaluate compaction on.

use serde::{Deserialize, Serialize};
use warp_multi_agent_api as api;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Read from the user's own database. Private: only numbers about it may be printed or
    /// written, and it is never sent to a provider.
    Local,
    Synthetic,
}

#[derive(Debug, Clone)]
pub struct Case {
    /// Unique and stable. For a local conversation it is `local-<row id>`, never a title.
    pub id: String,
    pub origin: Origin,
    /// The root task's messages, oldest first, with no summary among them.
    pub messages: Vec<api::Message>,
    /// The context the provider last reported for the whole conversation, system prompt and tools
    /// included.
    pub reported_context: Option<u64>,
    /// Empty for a local conversation.
    pub probes: Vec<Probe>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    /// What the user asked for, in their words.
    Request,
    /// A constraint or correction the user gave.
    Constraint,
    /// An approach that was tried and failed, and why.
    FailedApproach,
    /// A file, function or command involved in the work.
    Artifact,
    /// An exact error or test result.
    Error,
    /// A decision and its reason.
    Decision,
    /// What is done and what is left.
    State,
}

/// A question whose answer is in the conversation, graded by string matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub id: String,
    pub kind: ProbeKind,
    pub question: String,
    /// The answer must contain, ignoring case, at least one alternative of every group.
    pub expect: Vec<Vec<String>>,
    /// The answer must contain none of these, ignoring case.
    pub forbid: Vec<String>,
}

/// A request that carries `messages` as its history and nothing else.
pub fn request_with_history(messages: Vec<api::Message>) -> api::Request {
    api::Request {
        task_context: Some(api::request::TaskContext {
            tasks: vec![api::Task {
                id: "root".to_string(),
                messages,
                ..Default::default()
            }],
        }),
        ..Default::default()
    }
}

/// The request that asks for a summary of `messages`, as the app sends it.
///
/// `local_inference::compaction::plan` turns it into the prompt, and `Plan::finished_message` into
/// the message to append to `messages` once the summary is written.
pub fn summary_request(
    messages: Vec<api::Message>,
    keep_recent_tokens: u32,
    context_tokens: u64,
    max_output_tokens: u32,
) -> api::Request {
    api::Request {
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::SummarizeConversation(
                api::request::input::SummarizeConversation {
                    keep_recent_tokens,
                    context_tokens,
                    max_output_tokens,
                    ..Default::default()
                },
            )),
            ..Default::default()
        }),
        ..request_with_history(messages)
    }
}
