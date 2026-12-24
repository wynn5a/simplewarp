//! The `recall_history` tool: a search over what a compaction took out of the conversation.
//!
//! A compaction replaces the older messages with a summary, but the request still carries them, so
//! the model can look up a detail the summary left out. Nothing outside the request is read, so the
//! search runs here, inside the reply, and the client never sees a tool to run. The call and its
//! result are stored as the proto's `Server` tool call, which the client keeps and does not show.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use warp_multi_agent_api::message::{self, tool_call, tool_call_result};

use crate::convert::{MAX_RESULT_CHARS, ToolUse, Turn};
use crate::tools::ToolSchema;

pub(crate) const NAME: &str = "recall_history";

const MAX_QUERIES: usize = 8;
const MATCHES_PER_QUERY: usize = 3;
/// A long message is searched in pieces of about this many characters.
const PASSAGE_CHARS: usize = 700;

pub(crate) fn schema() -> ToolSchema {
    ToolSchema {
        name: NAME.into(),
        description: "Search the earlier part of this conversation that the summary replaced. It \
            returns the passages that match best, word for word, from the user's messages, your \
            replies, tool calls and tool output. Use it when you need an exact detail that the \
            summary does not give, such as a value, an error message or what the user said, \
            before you run a command again, ask the user again or say that you do not know."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "queries": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_QUERIES,
                    "description": "One entry for each thing to find. Matching is by words, not by \
                        meaning, so use words the passage is likely to contain: names, file \
                        paths, commands, parts of an error message.",
                },
            },
            "required": ["queries"],
        }),
    }
}

/// The stored form of a call.
pub(crate) fn call_to_proto(id: &str, arguments: &Value) -> message::ToolCall {
    message::ToolCall {
        tool_call_id: id.to_string(),
        tool: Some(tool_call::Tool::Server(tool_call::Server {
            payload: json!({ NAME: arguments }).to_string(),
        })),
    }
}

/// The arguments of a stored call, or `None` when another tool made it.
pub(crate) fn call_from_proto(server: &tool_call::Server) -> Option<Value> {
    serde_json::from_str::<Value>(&server.payload)
        .ok()?
        .get(NAME)
        .cloned()
}

/// The stored form of a result.
pub(crate) fn result_to_proto(id: &str, content: &str) -> message::ToolCallResult {
    message::ToolCallResult {
        tool_call_id: id.to_string(),
        context: None,
        result: Some(tool_call_result::Result::Server(
            message::tool_call_result::ServerResult {
                serialized_result: json!({ NAME: content }).to_string(),
            },
        )),
    }
}

/// The text of a stored result, or `None` when another tool made it.
pub(crate) fn result_from_proto(
    server: &message::tool_call_result::ServerResult,
) -> Option<String> {
    serde_json::from_str::<Value>(&server.serialized_result)
        .ok()?
        .get(NAME)?
        .as_str()
        .map(str::to_string)
}

/// The conversation text that the model is no longer shown in full.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Archive {
    passages: Vec<Passage>,
}

#[derive(Debug, Clone, PartialEq)]
struct Passage {
    /// What the passage is from, such as `the user` or a tool call.
    source: String,
    text: String,
    words: HashSet<String>,
}

impl Archive {
    /// Collects `turns`, oldest first. Earlier recalls are left out, since they only repeat it.
    pub fn new<'a>(turns: impl IntoIterator<Item = &'a Turn>) -> Self {
        let mut archive = Self::default();
        let mut calls = HashMap::new();
        for turn in turns {
            match turn {
                Turn::User(text) => archive.add("the user", text),
                Turn::Assistant {
                    text, tool_calls, ..
                } => {
                    archive.add("you", text);
                    for call in tool_calls {
                        let summary = describe(call);
                        if call.name != NAME {
                            archive.add(
                                "your tool call",
                                &format!("{} {}", call.name, call.arguments),
                            );
                        }
                        calls.insert(call.id.clone(), (call.name == NAME, summary));
                    }
                }
                Turn::ToolResults(results) => {
                    for result in results {
                        match calls.get(&result.id) {
                            Some((true, _)) => {}
                            Some((false, call)) => {
                                archive.add(&format!("the result of {call}"), &result.content);
                            }
                            None => archive.add("a tool result", &result.content),
                        }
                    }
                }
            }
        }
        archive
    }

    fn add(&mut self, source: &str, text: &str) {
        self.passages
            .extend(split_passages(text).into_iter().map(|text| Passage {
                source: source.to_string(),
                words: words(&format!("{source} {text}")).into_iter().collect(),
                text,
            }));
    }

    /// Answers a call with the best passages for each query, in the order asked.
    pub fn answer(&self, arguments: &Value) -> String {
        let queries = queries(arguments);
        if queries.is_empty() {
            return "No query was given. Pass `queries`, a list of texts to look for.".to_string();
        }
        let budget = MAX_RESULT_CHARS / queries.len();
        queries
            .iter()
            .map(|query| self.search(query, budget))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    fn search(&self, query: &str, max_chars: usize) -> String {
        let mut wanted = words(query);
        wanted.sort_unstable();
        wanted.dedup();
        // A word that few passages hold says more about where the answer is than a common one.
        let weights = wanted
            .iter()
            .filter_map(|word| {
                let holding = self
                    .passages
                    .iter()
                    .filter(|passage| passage.words.contains(word))
                    .count();
                (holding > 0).then(|| {
                    (
                        word,
                        (1.0 + self.passages.len() as f64 / holding as f64).ln(),
                    )
                })
            })
            .collect::<Vec<_>>();
        let mut ranked = self
            .passages
            .iter()
            .map(|passage| {
                let score = weights
                    .iter()
                    .filter(|(word, _)| passage.words.contains(*word))
                    .map(|(_, weight)| weight)
                    .sum::<f64>();
                (score, passage)
            })
            .filter(|(score, _)| *score > 0.0)
            .collect::<Vec<_>>();
        // The sort is stable, so of equal matches the newest comes first.
        ranked.reverse();
        ranked.sort_by(|(a, _), (b, _)| b.total_cmp(a));

        let mut out = format!("Matches for \"{query}\":");
        let mut room = max_chars.saturating_sub(out.chars().count());
        for (_, passage) in ranked.into_iter().take(MATCHES_PER_QUERY) {
            let entry = format!("\n[from {}]\n{}", passage.source, passage.text);
            let Some(left) = room.checked_sub(entry.chars().count()) else {
                break;
            };
            room = left;
            out.push_str(&entry);
        }
        if weights.is_empty() {
            out.push_str(" none.");
        }
        out
    }
}

/// The queries of a call. A model can also send the one query as a string.
fn queries(arguments: &Value) -> Vec<String> {
    let given = match &arguments["queries"] {
        Value::Array(queries) => queries.iter().filter_map(Value::as_str).collect(),
        Value::String(query) => vec![query.as_str()],
        _ => arguments["query"].as_str().into_iter().collect(),
    };
    given
        .into_iter()
        .map(|query| query.trim().chars().take(300).collect::<String>())
        .filter(|query| !query.is_empty())
        .take(MAX_QUERIES)
        .collect()
}

fn describe(call: &ToolUse) -> String {
    let arguments = call.arguments.to_string();
    let mut shown = arguments.chars().take(160).collect::<String>();
    if shown.len() < arguments.len() {
        shown.push('…');
    }
    format!("{} {shown}", call.name)
}

/// Splits a text at line ends into pieces of about [`PASSAGE_CHARS`]. A longer line is split too.
fn split_passages(text: &str) -> Vec<String> {
    let mut passages = Vec::new();
    let mut current = String::new();
    let mut length = 0;
    for line in text.lines() {
        let line = line.chars().collect::<Vec<_>>();
        for piece in line.chunks(PASSAGE_CHARS) {
            if length > 0 && length + piece.len() > PASSAGE_CHARS {
                passages.push(std::mem::take(&mut current));
                length = 0;
            }
            if length > 0 {
                current.push('\n');
            }
            current.extend(piece);
            length += piece.len() + 1;
        }
    }
    passages.push(current);
    passages.retain(|passage| !passage.trim().is_empty());
    passages
}

/// The words a text is matched by, in lower case. Chinese and Japanese put no spaces between
/// words, so each pair of neighbouring characters counts as one.
fn words(text: &str) -> Vec<String> {
    let is_cjk = |c: char| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}');
    let mut words = Vec::new();
    for run in text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|run| !run.is_empty())
    {
        let characters = run.chars().collect::<Vec<_>>();
        for part in characters.chunk_by(|a, b| is_cjk(*a) == is_cjk(*b)) {
            if is_cjk(part[0]) && part.len() > 1 {
                words.extend(part.windows(2).map(|pair| pair.iter().collect::<String>()));
            } else {
                words.push(part.iter().collect());
            }
        }
    }
    words
}

#[cfg(test)]
#[path = "recall_tests.rs"]
mod tests;
