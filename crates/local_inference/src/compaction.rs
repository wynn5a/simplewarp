//! Builds the request that compacts a conversation.
//!
//! A `/compact` request, or one the client sends on its own when the context fills up, asks the
//! model for a summary of the older part of the conversation. The cut, the previous summary to
//! update and the file lists all come from the conversation the request carries, as
//! [`crate::convert`] replays it, so the cut always falls on a turn the replay knows. The rules are
//! [`agent_harness::compaction`]'s; this module maps the proto conversation onto them.

use agent_harness::budget::estimate_tokens;
use agent_harness::compaction::{
    Entry, EntryKind, FileOps, TRANSCRIPT_LIMITS, TranscriptItem, cut_to_share,
    estimate_item_tokens, find_cut_point, format_file_lists, format_user_messages, serialize,
    strip_appendix, summary_request_budget, summary_request_limit, summary_request_text,
};
use serde_json::Value;
use warp_multi_agent_api as api;

use crate::convert::{self, Turn};
use crate::inputs;

/// How often a transcript that exceeds the window even at the tightest limits is cut shorter.
const MAX_WINDOW_CUTS: usize = 8;

/// A summary request, ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The one user turn the summarizing model is shown.
    pub prompt_text: String,
    /// The output cap the client asked for.
    pub max_output_tokens: Option<u32>,
    pub outcome: Outcome,
}

/// What the finished summary records besides its text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The first message kept verbatim, or empty when the summary replaces everything.
    pub first_kept_message_id: String,
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
    /// The user's messages from the summarized part, as the block that follows the summary.
    pub user_messages: String,
    /// The context the conversation used before the compaction.
    pub tokens_before: u64,
    /// The estimated tokens that the summary replaces, the previous summary included.
    pub summarized_tokens: u64,
}

impl Plan {
    /// The stored message that `summary` becomes, as a finished summary stream leaves it.
    pub fn finished_message(&self, id: &str, summary: &str) -> api::Message {
        let text = format!("{summary}{}", self.outcome.appendix());
        let tokens_after = self.outcome.tokens_after(estimate_tokens(&text));
        api::Message {
            id: id.to_string(),
            message: Some(api::message::Message::Summarization(
                api::message::Summarization {
                    finished_duration: Some(prost_types::Duration::default()),
                    summary_type: Some(
                        api::message::summarization::SummaryType::ConversationSummary(
                            self.outcome.recorded_summary(text, tokens_after),
                        ),
                    ),
                },
            )),
            ..Default::default()
        }
    }
}

impl Outcome {
    /// What is appended to the summary's text.
    pub(crate) fn appendix(&self) -> String {
        format!(
            "{}{}",
            self.user_messages,
            format_file_lists(&self.read_files, &self.modified_files)
        )
    }

    /// The estimated context after a summary of `summary_tokens`, appendix included, takes the
    /// place of what it covers.
    pub(crate) fn tokens_after(&self, summary_tokens: u64) -> u64 {
        self.tokens_before.saturating_sub(self.summarized_tokens)
            + summary_tokens
            + estimate_tokens(&inputs::summary_turn(""))
    }

    pub(crate) fn recorded_summary(
        &self,
        summary: String,
        tokens_after: u64,
    ) -> api::message::summarization::ConversationSummary {
        api::message::summarization::ConversationSummary {
            summary,
            first_kept_message_id: self.first_kept_message_id.clone(),
            read_files: self.read_files.clone(),
            modified_files: self.modified_files.clone(),
            tokens_before: self.tokens_before,
            tokens_after,
            ..Default::default()
        }
    }
}

/// The plan for a summary request, or `None` when the request asks for something else.
pub fn plan(request: &api::Request) -> Option<Plan> {
    let Some(api::request::input::Type::SummarizeConversation(summarize)) = request
        .input
        .as_ref()
        .and_then(|input| input.r#type.as_ref())
    else {
        return None;
    };

    let history = convert::history_from_request(request);
    let items = history
        .turns
        .iter()
        .map(transcript_items)
        .collect::<Vec<_>>();
    let tokens = |turn: &Turn| {
        transcript_items(turn)
            .iter()
            .map(estimate_item_tokens)
            .sum::<u64>()
    };
    let full_tokens = history.turns.iter().map(tokens).collect::<Vec<_>>();
    // The cut measures the tail as it will be replayed.
    let mut kept_turns = history.turns.clone();
    convert::shorten_older_results(&mut kept_turns);
    let entries = kept_turns
        .iter()
        .map(|turn| Entry {
            kind: match turn {
                Turn::User(_) => EntryKind::User,
                Turn::Assistant { .. } => EntryKind::Assistant,
                Turn::ToolResults(_) => EntryKind::ToolResults,
            },
            tokens: tokens(turn),
        })
        .collect::<Vec<_>>();

    // An older client asks for no tail, and gets the whole conversation summarized.
    let cut = (summarize.keep_recent_tokens > 0)
        .then(|| find_cut_point(&entries, u64::from(summarize.keep_recent_tokens)))
        .flatten();
    let (history_end, prefix, first_kept_message_id) = match cut {
        Some(cut) => {
            // A split turn with nothing before it has no history apart from its prefix, so the
            // prefix is summarized as the history (pi puts "No prior history." in that place).
            let turn_start = cut.turn_start.filter(|start| *start > 0);
            (
                turn_start.unwrap_or(cut.first_kept),
                turn_start.map(|start| start..cut.first_kept),
                history.openers[cut.first_kept].clone(),
            )
        }
        None => (entries.len(), None, String::new()),
    };
    let summarized_end = prefix.as_ref().map_or(history_end, |prefix| prefix.end);

    let flatten =
        |range: std::ops::Range<usize>| items[range].iter().flatten().cloned().collect::<Vec<_>>();
    let history_items = flatten(0..history_end);
    let prefix_items = prefix.map(flatten);
    let previous_summary = history.summary.as_ref();
    let request_text = |history: &str, prefix: Option<&str>| {
        summary_request_text(
            history,
            prefix,
            previous_summary.map(|previous| strip_appendix(&previous.text)),
            Some(summarize.prompt.as_str()),
        )
    };
    let window_limit = (summarize.context_window > 0)
        .then(|| summary_request_limit(summarize.context_window, summarize.max_output_tokens));
    let budget = summary_request_budget(summarize.context_tokens)
        .into_iter()
        .chain(window_limit)
        .min();
    let mut prompt_text = String::new();
    let mut history_text = String::new();
    let mut prefix_text = None;
    for limits in &TRANSCRIPT_LIMITS {
        history_text = serialize(&history_items, limits);
        prefix_text = prefix_items.as_ref().map(|items| serialize(items, limits));
        prompt_text = request_text(&history_text, prefix_text.as_deref());
        if budget.is_none_or(|budget| estimate_tokens(&prompt_text) <= budget) {
            break;
        }
    }
    // The window is a hard limit, unlike the share of the context: past it there is no summary.
    if let Some(limit) = window_limit.filter(|limit| estimate_tokens(&prompt_text) > *limit) {
        let transcript =
            estimate_tokens(&history_text) + prefix_text.as_deref().map_or(0, estimate_tokens);
        let fixed = estimate_tokens(&prompt_text).saturating_sub(transcript);
        let mut share = limit.saturating_sub(fixed) as f64 / transcript.max(1) as f64;
        // The parts that are kept can be denser than the whole, so one cut may not be enough.
        for _ in 0..MAX_WINDOW_CUTS {
            prompt_text = request_text(
                &cut_to_share(&history_text, share),
                prefix_text
                    .as_deref()
                    .map(|prefix| cut_to_share(prefix, share))
                    .as_deref(),
            );
            if estimate_tokens(&prompt_text) <= limit {
                break;
            }
            share *= 0.8;
        }
    }

    let user_messages = history
        .summarized
        .iter()
        .chain(&history.turns[..summarized_end])
        .filter_map(|turn| match turn {
            Turn::User(text) => Some(text.as_str()),
            Turn::Assistant { .. } | Turn::ToolResults(_) => None,
        })
        .collect::<Vec<_>>();
    let user_messages = format_user_messages(&user_messages, summarize.keep_recent_tokens);

    let mut file_ops = FileOps::default();
    if let Some(previous) = previous_summary {
        previous
            .read_files
            .iter()
            .for_each(|path| file_ops.read(path.as_str()));
        previous
            .modified_files
            .iter()
            .for_each(|path| file_ops.modified(path.as_str()));
    }
    for turn in &history.turns[..summarized_end] {
        if let Turn::Assistant { tool_calls, .. } = turn {
            for call in tool_calls {
                record_file_ops(&call.name, &call.arguments, &mut file_ops);
            }
        }
    }
    let (read_files, modified_files) = file_ops.lists();

    let previous_summary_tokens = previous_summary.map_or(0, |previous| {
        estimate_tokens(&inputs::summary_turn(&previous.text))
    });
    let all_tokens = previous_summary_tokens + full_tokens.iter().sum::<u64>();
    let kept_tokens = entries[summarized_end..]
        .iter()
        .map(|entry| entry.tokens)
        .sum::<u64>();
    let summarized_tokens = all_tokens - kept_tokens;
    let tokens_before = if summarize.context_tokens > 0 {
        summarize.context_tokens
    } else {
        all_tokens
    };

    Some(Plan {
        max_output_tokens: (summarize.max_output_tokens > 0).then_some(summarize.max_output_tokens),
        prompt_text,
        outcome: Outcome {
            first_kept_message_id,
            read_files,
            modified_files,
            user_messages,
            tokens_before,
            summarized_tokens,
        },
    })
}

fn transcript_items(turn: &Turn) -> Vec<TranscriptItem<'_>> {
    match turn {
        Turn::User(text) => vec![TranscriptItem::User(text)],
        Turn::Assistant {
            text,
            reasoning,
            tool_calls,
        } => vec![TranscriptItem::Assistant {
            text,
            reasoning,
            tool_calls: tool_calls
                .iter()
                .map(|call| format_tool_call(&call.name, &call.arguments))
                .collect(),
        }],
        Turn::ToolResults(results) => results
            .iter()
            .map(|result| TranscriptItem::ToolResult(&result.content))
            .collect(),
    }
}

/// A call as `name(key=value, …)`, each value JSON-encoded.
fn format_tool_call(name: &str, arguments: &Value) -> String {
    match arguments {
        Value::Object(fields) => {
            let fields = fields
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{name}({fields})")
        }
        other => format!("{name}({other})"),
    }
}

/// Records the files a built-in tool call reads or changes.
fn record_file_ops(name: &str, arguments: &Value, file_ops: &mut FileOps) {
    let paths = |list: &str, key: &str| {
        arguments[list]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry[key].as_str())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    match name {
        "read_files" => paths("files", "path")
            .into_iter()
            .for_each(|path| file_ops.read(path)),
        "apply_file_diffs" => ["diffs", "new_files", "deleted_files"]
            .into_iter()
            .flat_map(|list| paths(list, "file_path"))
            .for_each(|path| file_ops.modified(path)),
        _ => {}
    }
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;
