//! Layer 1: replays a conversation the way the app would and measures every compaction.
//!
//! No model is called. Each summary is [`stand_in_summary`], a fixed text of realistic length, so
//! these numbers say what compaction frees, keeps and costs, and nothing about how good a real
//! summary is. The [`crate::retention`] layer measures that.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use agent_harness::budget::{ContextUsage, estimate_tokens};
use agent_harness::compaction::{CompactionSettings, SUMMARIZATION_SYSTEM_PROMPT, should_compact};
use local_inference::compaction::plan;
use local_inference::convert::{Turn, turns_from_request};
use local_inference::prompt::Prompt;
use local_inference::{inputs, tools};
use serde::{Deserialize, Serialize};
use warp_multi_agent_api as api;
use warp_multi_agent_api::message::Message;
use warp_multi_agent_api::message::summarization::SummaryType;

use crate::case::{Case, Origin, request_with_history};
use crate::tokens::Counter;

/// Relative prices of input tokens: read from the prompt cache, and written to it.
const CACHE_READ_COST: f64 = 0.1;
const CACHE_WRITE_COST: f64 = 1.25;

/// How `local_inference` introduces a result whose call went into the summary.
const ORPHAN_PREFIX: &str = "Result of a tool call made before the summary";

const MAX_THREADS: usize = 6;

/// The metrics of every case at every window, by case id and then window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub cases: BTreeMap<String, BTreeMap<u32, CaseMetrics>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseMetrics {
    pub origin: Origin,
    /// Whether the provider is sent reasoning back, see [`replays_reasoning`].
    pub replays_reasoning: bool,
    pub requests: u32,
    /// Reference tokens of the context once the conversation ended, overhead included.
    pub final_context: u64,
    /// The largest context any request was sent with.
    pub peak_context: u64,
    /// The production estimate over the reference count, for the whole conversation as sent.
    pub estimator_ratio: f64,
    /// The same for the tokens the cut counts, which include reasoning even when it is not sent.
    pub cut_estimator_ratio: f64,
    /// Requests that were larger than the window when first sent.
    pub overflows: u32,
    /// Overflows that a compaction did not bring back under the window: the user sees an error.
    pub dead_ends: u32,
    /// Input cost in token units, with cached and uncached input weighted by price.
    pub input_cost: f64,
    pub violations: Violations,
    pub compactions: Vec<CompactionMetrics>,
}

/// Replay rules that must always hold. Anything but zero is a bug.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violations {
    /// Tool calls not answered directly after the turn that made them.
    pub unanswered_calls: u32,
    /// Tool results that answer no call, or that lost their call to a summary.
    pub orphan_results: u32,
    /// Replays of the same history that differ.
    pub unstable_replays: u32,
    /// Requests that changed what the one before sent, with no compaction in between.
    pub broken_prefixes: u32,
}

impl Violations {
    pub fn total(&self) -> u32 {
        self.unanswered_calls + self.orphan_results + self.unstable_replays + self.broken_prefixes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Threshold,
    Overflow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionMetrics {
    pub trigger: Trigger,
    /// The summary request itself exceeded the window, so nothing was compacted.
    pub failed: bool,
    /// Reference tokens of the context around the compaction, overhead included.
    pub before: u64,
    pub after: u64,
    /// The context after the compaction as the app reports it.
    pub reported_after: u64,
    /// Reference tokens kept verbatim, and how many the settings asked for.
    pub kept_tail: u64,
    pub kept_target: u64,
    /// Reference tokens of the summary request.
    pub summary_prompt: u64,
    /// Whether the summary request and its output cap fit in the window together.
    pub summary_fits: bool,
    pub still_over_threshold: bool,
    /// The share of the user's messages so far that are still in the context word for word.
    pub user_messages_verbatim: f64,
}

/// Runs every case at every window, on a few threads.
pub fn run(cases: &[Case], windows: &[u32]) -> anyhow::Result<Report> {
    let threads = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_THREADS)
        .min(cases.len());
    let next = AtomicUsize::new(0);
    let report = Mutex::new(Report::default());
    thread::scope(|scope| {
        let workers = (0..threads)
            .map(|_| {
                scope.spawn(|| -> anyhow::Result<()> {
                    let mut counter = Counter::new()?;
                    while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let by_window = windows
                            .iter()
                            .map(|window| (*window, simulate(case, *window, &mut counter)))
                            .collect();
                        report
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .cases
                            .insert(case.id.clone(), by_window);
                    }
                    Ok(())
                })
            })
            .collect::<Vec<_>>();
        workers.into_iter().try_for_each(|worker| {
            worker
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("a simulation panicked")))
        })
    })?;
    Ok(report.into_inner().unwrap_or_else(PoisonError::into_inner))
}

/// Replays `case` in a context window of `window` tokens.
pub fn simulate(case: &Case, window: u32, counter: &mut Counter) -> CaseMetrics {
    let turns = turns_from_request(&request_with_history(case.messages.clone()));
    let overhead = overhead(counter);
    let replays_reasoning = replays_reasoning(case, &turns, overhead, counter);
    let reference = counter.turns(&turns, replays_reasoning);
    let mut simulation = Simulation {
        settings: CompactionSettings::default(),
        window,
        overhead,
        replays_reasoning,
        counter,
        history: Vec::new(),
        user_messages: Vec::new(),
        usage: ContextUsage::default(),
        last_compacted_to: None,
        previous: Sent::default(),
        metrics: CaseMetrics {
            origin: case.origin,
            replays_reasoning,
            requests: 0,
            final_context: 0,
            peak_context: 0,
            estimator_ratio: ratio(estimate_turns(&turns, replays_reasoning), reference),
            cut_estimator_ratio: ratio(cut_estimate(&case.messages), reference),
            overflows: 0,
            dead_ends: 0,
            input_cost: 0.0,
            violations: Violations::default(),
            compactions: Vec::new(),
        },
    };

    let mut rest = case.messages.as_slice();
    while !rest.is_empty() {
        let input_end = rest
            .iter()
            .position(|message| role(message) == Role::Reply)
            .unwrap_or(rest.len());
        let (input, after_input) = rest.split_at(input_end);
        let reply_end = after_input
            .iter()
            .position(|message| role(message) == Role::Input)
            .unwrap_or(after_input.len());
        let (reply, after_reply) = after_input.split_at(reply_end);
        simulation.request(input, reply);
        rest = after_reply;
    }
    simulation.finish()
}

/// Whether the provider behind `case` was sent reasoning back, as a custom Chat Completions
/// endpoint is: its report then only adds up with the reasoning in. The endpoint is not stored
/// with the conversation. Without a report the answer is no, as for the first-party providers.
fn replays_reasoning(case: &Case, turns: &[Turn], overhead: u64, counter: &mut Counter) -> bool {
    let Some(reported) = case.reported_context else {
        return false;
    };
    let with = overhead + counter.turns(turns, true);
    let without = overhead + counter.turns(turns, false);
    reported.abs_diff(with) < reported.abs_diff(without)
}

/// Reference tokens of the system prompt and the tool schemas. The user's rules, skills and
/// environment are not in the stored conversation, so a real overhead is larger.
pub fn overhead(counter: &mut Counter) -> u64 {
    let system = Prompt::for_request(&api::Request::default()).system;
    let schemas = tools::schemas_for(&[])
        .iter()
        .map(|tool| {
            counter.text(&tool.name)
                + counter.text(&tool.description)
                + counter.text(&tool.input_schema.to_string())
        })
        .sum::<u64>();
    counter.text(&system) + schemas
}

/// A summary of about 1,200 tokens in the production format, the same for every conversation.
pub fn stand_in_summary() -> String {
    let item = "Placeholder entry that takes the room of one concrete fact, such as a path, a \
                command, a function name or an error message with its cause.";
    let list = |bullet: &str, count: usize| {
        (0..count)
            .map(|index| format!("{bullet} {item} (#{index})"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "## Goal\n{item}\n\n## Constraints & Preferences\n{}\n\n## Progress\n### Done\n{}\n\n\
         ### In Progress\n{}\n\n### Blocked\n{}\n\n## Key Decisions\n{}\n\n## Next Steps\n{}\n\n\
         ## Critical Context\n{}",
        list("-", 5),
        list("- [x]", 10),
        list("- [ ]", 2),
        list("-", 1),
        list("- **Decision**:", 5),
        list("1.", 4),
        list("-", 6),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// What the client sends: a question or the results of tool calls.
    Input,
    /// What the model streams back.
    Reply,
    /// Not shown to the model.
    Silent,
}

fn role(message: &api::Message) -> Role {
    match message.message.as_ref() {
        Some(
            Message::UserQuery(_)
            | Message::ToolCallResult(_)
            | Message::SystemQuery(_)
            | Message::InvokeSkill(_)
            | Message::CodeReview(_),
        ) => Role::Input,
        Some(Message::AgentOutput(_) | Message::ToolCall(_) | Message::AgentReasoning(_)) => {
            Role::Reply
        }
        _ => Role::Silent,
    }
}

/// The turns of a request and their reference tokens.
#[derive(Default)]
struct Sent {
    turns: Vec<Turn>,
    tokens: Vec<u64>,
}

impl Sent {
    fn total(&self) -> u64 {
        self.tokens.iter().sum()
    }
}

struct Simulation<'a> {
    settings: CompactionSettings,
    window: u32,
    overhead: u64,
    replays_reasoning: bool,
    counter: &'a mut Counter,
    /// The task's stored messages, summaries included.
    history: Vec<api::Message>,
    user_messages: Vec<String>,
    usage: ContextUsage,
    last_compacted_to: Option<u64>,
    /// The newest request, which the provider's cache holds.
    previous: Sent,
    metrics: CaseMetrics,
}

impl Simulation<'_> {
    fn request(&mut self, input: &[api::Message], reply: &[api::Message]) {
        let compactions_before = self.metrics.compactions.len();
        // As the controller does before each request: the newest report plus an estimate of what
        // the request adds. The held-back input is not in the history that gets summarized.
        if self.usage.has_report() {
            let mut usage = self.usage;
            let added = turns_from_request(&request_with_history(input.to_vec()));
            usage.set_estimate(estimate_turns(&added, self.replays_reasoning));
            if should_compact(
                usage.used_tokens(),
                self.window,
                &self.settings,
                self.last_compacted_to,
            ) {
                self.compact(Trigger::Threshold);
            }
        }

        self.history.extend_from_slice(input);
        self.user_messages.extend(input.iter().filter_map(
            |message| match message.message.as_ref() {
                Some(Message::UserQuery(query)) if !query.query.is_empty() => {
                    Some(query.query.clone())
                }
                _ => None,
            },
        ));

        let mut sent = self.replay();
        if self.overhead + sent.total() > u64::from(self.window) {
            self.metrics.overflows += 1;
            self.compact(Trigger::Overflow);
            sent = self.replay();
            if self.overhead + sent.total() > u64::from(self.window) {
                self.metrics.dead_ends += 1;
            }
        }
        let compacted = self.metrics.compactions.len() > compactions_before;

        self.check_pairs(&sent.turns);
        if !compacted && !extends(&self.previous.turns, &sent.turns) {
            self.metrics.violations.broken_prefixes += 1;
        }
        let shared = common_prefix(&self.previous.turns, &sent.turns);
        let cached = if self.metrics.requests == 0 {
            0
        } else {
            self.overhead + sent.tokens[..shared].iter().sum::<u64>()
        };
        let context = self.overhead + sent.total();
        self.metrics.input_cost +=
            cached as f64 * CACHE_READ_COST + (context - cached) as f64 * CACHE_WRITE_COST;
        self.metrics.requests += 1;
        self.metrics.peak_context = self.metrics.peak_context.max(context);

        let output = turns_from_request(&request_with_history(
            reply
                .iter()
                .filter(|message| role(message) == Role::Reply)
                .cloned()
                .collect(),
        ))
        .iter()
        .map(|turn| match turn {
            Turn::Assistant { .. } => self.counter.turn(turn, self.replays_reasoning),
            // The placeholders that stand in for results still to come.
            Turn::User(_) | Turn::ToolResults(_) => 0,
        })
        .sum::<u64>();
        self.usage.record_report(context, output);
        self.history.extend_from_slice(reply);
        self.previous = sent;
    }

    /// Asks for a summary, or records that the summary request did not fit.
    fn compact(&mut self, trigger: Trigger) {
        let keep_recent_tokens = self.settings.keep_recent_for(self.window);
        let max_output_tokens = self.settings.summary_max_output_tokens(Some(self.window));
        let mut request = request_with_history(self.history.clone());
        request.input = Some(api::request::Input {
            r#type: Some(api::request::input::Type::SummarizeConversation(
                api::request::input::SummarizeConversation {
                    keep_recent_tokens,
                    context_tokens: self.usage.used_tokens(),
                    max_output_tokens,
                    context_window: self.window,
                    ..Default::default()
                },
            )),
            ..Default::default()
        });
        let Some(plan) = plan(&request) else {
            return;
        };

        let summary_prompt =
            self.counter.text(SUMMARIZATION_SYSTEM_PROMPT) + self.counter.text(&plan.prompt_text);
        let before = self.overhead + self.replay().total();
        let failed = summary_prompt > u64::from(self.window);
        let mut after = before;
        let mut kept_tail = before - self.overhead;
        let mut reported_after = self.usage.used_tokens();
        if !failed {
            self.metrics.input_cost += summary_prompt as f64;
            let id = format!("summary-{}", self.metrics.compactions.len());
            let message = plan.finished_message(&id, &stand_in_summary());
            let recorded = match message.message.as_ref() {
                Some(Message::Summarization(summarization)) => {
                    match summarization.summary_type.as_ref() {
                        Some(SummaryType::ConversationSummary(summary)) => Some(summary.clone()),
                        Some(SummaryType::ToolCallResultSummary(_)) | None => None,
                    }
                }
                _ => None,
            }
            .unwrap_or_default();
            self.history.push(message);
            let replayed = self.replay().total();
            after = self.overhead + replayed;
            kept_tail = replayed
                .saturating_sub(self.counter.text(&inputs::summary_turn(&recorded.summary)));
            reported_after = recorded.tokens_after;
            self.usage.record_report(reported_after, 0);
        }
        self.last_compacted_to = Some(self.usage.used_tokens());

        let turns = self.replay().turns;
        self.metrics.compactions.push(CompactionMetrics {
            trigger,
            failed,
            before,
            after,
            reported_after,
            kept_tail,
            kept_target: u64::from(keep_recent_tokens),
            summary_prompt,
            summary_fits: summary_prompt + u64::from(max_output_tokens) <= u64::from(self.window),
            still_over_threshold: after > self.settings.threshold(self.window),
            user_messages_verbatim: verbatim_share(&self.user_messages, &turns),
        });
        self.check_stability();
    }

    /// The history as turns. Counts only turns that the newest request did not hold.
    fn replay(&mut self) -> Sent {
        let turns = turns_from_request(&request_with_history(self.history.clone()));
        let shared = common_prefix(&self.previous.turns, &turns);
        let mut tokens = self.previous.tokens[..shared].to_vec();
        for turn in &turns[shared..] {
            tokens.push(self.counter.turn(turn, self.replays_reasoning));
        }
        Sent { turns, tokens }
    }

    fn check_stability(&mut self) {
        let request = request_with_history(self.history.clone());
        if turns_from_request(&request) != turns_from_request(&request) {
            self.metrics.violations.unstable_replays += 1;
        }
    }

    fn check_pairs(&mut self, turns: &[Turn]) {
        let (unanswered, orphans) = unpaired(turns);
        self.metrics.violations.unanswered_calls += unanswered;
        self.metrics.violations.orphan_results += orphans;
    }

    fn finish(mut self) -> CaseMetrics {
        self.check_stability();
        self.metrics.final_context = self.overhead + self.replay().total();
        self.metrics.input_cost = self.metrics.input_cost.round();
        self.metrics
    }
}

/// The calls not answered by the next turn, and the results that answer no call.
fn unpaired(turns: &[Turn]) -> (u32, u32) {
    let mut unanswered = 0;
    let mut orphans = 0;
    let mut open = HashSet::new();
    for turn in turns {
        match turn {
            Turn::ToolResults(results) => {
                for result in results {
                    if !open.remove(result.id.as_str()) {
                        orphans += 1;
                    }
                }
                unanswered += open.len() as u32;
                open.clear();
            }
            Turn::User(text) => {
                orphans += text.matches(ORPHAN_PREFIX).count() as u32;
                unanswered += open.len() as u32;
                open.clear();
            }
            Turn::Assistant { tool_calls, .. } => {
                unanswered += open.len() as u32;
                open = tool_calls.iter().map(|call| call.id.as_str()).collect();
            }
        }
    }
    (unanswered + open.len() as u32, orphans)
}

fn common_prefix(earlier: &[Turn], later: &[Turn]) -> usize {
    earlier
        .iter()
        .zip(later)
        .take_while(|(earlier, later)| earlier == later)
        .count()
}

/// Whether `later` only adds to `earlier`. The last turn may have grown, since adjacent messages
/// from the user are merged.
fn extends(earlier: &[Turn], later: &[Turn]) -> bool {
    let shared = common_prefix(earlier, later);
    match &earlier[shared..] {
        [] => true,
        [last] => match (last, later.get(shared)) {
            (Turn::User(last), Some(Turn::User(grown))) => grown.starts_with(last),
            (Turn::ToolResults(last), Some(Turn::ToolResults(grown))) => grown.starts_with(last),
            _ => false,
        },
        [_, _, ..] => false,
    }
}

fn verbatim_share(user_messages: &[String], turns: &[Turn]) -> f64 {
    let kept = user_messages
        .iter()
        .filter(|message| {
            turns.iter().any(|turn| match turn {
                Turn::User(text) => text.contains(message.as_str()),
                Turn::Assistant { .. } | Turn::ToolResults(_) => false,
            })
        })
        .count();
    if user_messages.is_empty() {
        return 1.0;
    }
    round(kept as f64 / user_messages.len() as f64)
}

/// The production estimate of the text that [`Counter::turns`] counts.
pub(crate) fn estimate_turns(turns: &[Turn], replays_reasoning: bool) -> u64 {
    turns
        .iter()
        .map(|turn| match turn {
            Turn::User(text) => estimate_tokens(text),
            Turn::Assistant {
                text,
                reasoning,
                tool_calls,
            } => {
                let reasoning = if replays_reasoning {
                    estimate_tokens(reasoning)
                } else {
                    0
                };
                estimate_tokens(text)
                    + reasoning
                    + tool_calls
                        .iter()
                        .map(|call| {
                            estimate_tokens(&call.name)
                                + estimate_tokens(&call.arguments.to_string())
                        })
                        .sum::<u64>()
            }
            Turn::ToolResults(results) => results
                .iter()
                .map(|result| estimate_tokens(&result.content))
                .sum(),
        })
        .sum()
}

/// The conversation's tokens as the cut counts them, read off a plan that summarizes all of it.
fn cut_estimate(messages: &[api::Message]) -> u64 {
    let mut request = request_with_history(messages.to_vec());
    request.input = Some(api::request::Input {
        r#type: Some(api::request::input::Type::SummarizeConversation(
            Default::default(),
        )),
        ..Default::default()
    });
    plan(&request).map_or(0, |plan| plan.outcome.summarized_tokens)
}

pub(crate) fn ratio(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 1.0;
    }
    round(part as f64 / whole as f64)
}

fn round(value: f64) -> f64 {
    (value * 1_000.0).round() / 1_000.0
}

#[cfg(test)]
#[path = "simulate_tests.rs"]
mod tests;
