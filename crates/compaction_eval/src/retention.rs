//! Layer 2: whether a model still knows a conversation's planted facts after compaction.
//!
//! Each run compacts a conversation some number of times, asks every probe in one request, and
//! grades the answers by string matching. The run that never compacts is the ceiling: a fact the
//! model misses there was not lost by compaction.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use agent_harness::compaction::{CompactionSettings, SUMMARIZATION_SYSTEM_PROMPT, strip_appendix};
use anyhow::{Context as _, anyhow, bail, ensure};
use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, StreamExt as _, stream};
use local_inference::compaction::{self, Plan};
use local_inference::convert::turns_from_request;
use local_inference::generate_local_output;
use local_inference::prompt::Prompt;
use serde::{Deserialize, Serialize, Serializer};
use warp_multi_agent_api as api;
use warp_multi_agent_api::client_action::Action;
use warp_multi_agent_api::message::Message;
use warp_multi_agent_api::request::settings::custom_model_providers::{
    CustomEndpointSchema, CustomModel, CustomModelProvider,
};
use warp_multi_agent_api::response_event::stream_finished::Reason;

use crate::case::{Case, Origin, Probe, ProbeKind, request_with_history, summary_request};
use crate::tokens::Counter;

/// The most tokens each compaction keeps verbatim. Far below the app's default, so that the
/// planted facts have to survive in the summary rather than in the kept tail.
pub const DEFAULT_KEEP_RECENT_TOKENS: u32 = 2_000;

pub const DEFAULT_CONCURRENCY: usize = 4;

/// How long one live reply may take, so that a stalled stream fails its run instead of hanging all
/// of them.
const REPLY_TIMEOUT: Duration = Duration::from_secs(300);

/// How long to wait before each retry of a rate-limited request.
const RATE_LIMIT_WAITS: [Duration; 3] = [
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// The lengths a dry run assumes for what the model writes.
const ASSUMED_SUMMARY_TOKENS: u64 = 1_500;
const ASSUMED_TOKENS_PER_ANSWER: u64 = 40;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// All input tokens, cached ones included.
    pub input: u64,
    pub cached_input: u64,
    pub output: u64,
}

impl Usage {
    fn add(&mut self, other: Usage) {
        self.input += other.input;
        self.cached_input += other.cached_input;
        self.output += other.output;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub usage: Usage,
}

pub trait Model {
    fn complete(&self, request: api::Request) -> LocalBoxFuture<'_, anyhow::Result<Reply>>;
}

/// A real provider endpoint, reached the way the app reaches it. Every call costs money.
pub struct LiveModel {
    base_url: String,
    api_key: String,
    model: String,
    schema: CustomEndpointSchema,
}

impl LiveModel {
    /// Reads `LOCAL_INFERENCE_BASE_URL`, `_API_KEY`, `_MODEL` and the optional `_SCHEMA`
    /// (`anthropic` or `responses`; Chat Completions otherwise).
    pub fn from_env() -> anyhow::Result<Self> {
        let var = |name: &str| std::env::var(name).with_context(|| format!("{name} is not set"));
        Ok(Self {
            base_url: var("LOCAL_INFERENCE_BASE_URL")?,
            api_key: var("LOCAL_INFERENCE_API_KEY")?,
            model: var("LOCAL_INFERENCE_MODEL")?,
            schema: match std::env::var("LOCAL_INFERENCE_SCHEMA").as_deref() {
                Ok("anthropic") => CustomEndpointSchema::AnthropicMessages,
                Ok("responses") => CustomEndpointSchema::OpenaiResponses,
                Ok(_) | Err(_) => CustomEndpointSchema::OpenaiChatCompletions,
            },
        })
    }

    pub fn name(&self) -> &str {
        &self.model
    }

    fn settings(&self) -> api::request::Settings {
        api::request::Settings {
            model_config: Some(api::request::settings::ModelConfig {
                base: self.model.clone(),
                ..Default::default()
            }),
            custom_model_providers: Some(api::request::settings::CustomModelProviders {
                providers: vec![CustomModelProvider {
                    base_url: self.base_url.clone(),
                    api_key: self.api_key.clone(),
                    models: vec![CustomModel {
                        slug: self.model.clone(),
                        config_key: self.model.clone(),
                    }],
                    schema: self.schema as i32,
                }],
            }),
            // An empty list offers every tool, so name one that `local_inference` never offers.
            supported_tools: vec![api::ToolType::SuggestPlan as i32],
            ..Default::default()
        }
    }
}

impl Model for LiveModel {
    fn complete(&self, mut request: api::Request) -> LocalBoxFuture<'_, anyhow::Result<Reply>> {
        request.settings = Some(self.settings());
        async move {
            let mut waits = RATE_LIMIT_WAITS.iter();
            loop {
                let reply = tokio::time::timeout(REPLY_TIMEOUT, attempt(&request)).await?;
                match (reply, waits.next()) {
                    (Err(error), Some(wait)) if is_rate_limit(&error) => {
                        tokio::time::sleep(*wait).await;
                    }
                    (reply, _) => return reply,
                }
            }
        }
        .boxed_local()
    }
}

async fn attempt(request: &api::Request) -> anyhow::Result<Reply> {
    let mut events = generate_local_output(request).await?;
    let mut collector = ReplyCollector::default();
    while let Some(event) = events.next().await {
        collector.push(event?);
    }
    collector.finish()
}

fn is_rate_limit(error: &anyhow::Error) -> bool {
    matches!(
        error
            .downcast_ref::<local_inference::Failure>()
            .map(|failure| &failure.error),
        Some(local_inference::Error::ProviderStatus { status: 429, .. })
    )
}

/// Puts a reply back together from the events the client would apply.
#[derive(Default)]
struct ReplyCollector {
    text: String,
    usage: Usage,
    reason: Option<Reason>,
}

impl ReplyCollector {
    fn push(&mut self, event: api::ResponseEvent) {
        match event.r#type {
            Some(api::response_event::Type::ClientActions(actions)) => {
                for action in actions.actions.into_iter().filter_map(|entry| entry.action) {
                    match action {
                        Action::AddMessagesToTask(add) => {
                            add.messages.iter().for_each(|message| self.add(message));
                        }
                        Action::AppendToMessageContent(append) => {
                            append.message.iter().for_each(|message| self.add(message));
                        }
                        _ => {}
                    }
                }
            }
            Some(api::response_event::Type::Finished(finished)) => {
                for usage in &finished.token_usage {
                    self.usage.add(Usage {
                        input: usage.total_input.into(),
                        cached_input: usage.input_cache_read.into(),
                        output: usage.output.into(),
                    });
                }
                self.reason = finished.reason;
            }
            Some(api::response_event::Type::Init(_)) | None => {}
        }
    }

    fn add(&mut self, message: &api::Message) {
        use api::message::summarization::SummaryType;

        match message.message.as_ref() {
            Some(Message::AgentOutput(output)) => self.text.push_str(&output.text),
            Some(Message::ToolCall(_)) => self.text.push('\n'),
            Some(Message::Summarization(summarization)) => {
                if let Some(SummaryType::ConversationSummary(summary)) =
                    summarization.summary_type.as_ref()
                {
                    self.text.push_str(&summary.summary);
                }
            }
            _ => {}
        }
    }

    fn finish(self) -> anyhow::Result<Reply> {
        match self.reason {
            Some(Reason::Done(_)) => Ok(Reply {
                // The stream appends the file lists to a summary, and `Plan::finished_message`
                // adds them itself.
                text: strip_appendix(&self.text).to_string(),
                usage: self.usage,
            }),
            reason => bail!("the reply did not finish normally: {reason:?}"),
        }
    }
}

/// How often a conversation is compacted before the questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Arm {
    /// No conversation at all: what can be answered by guessing.
    Blind,
    Full,
    Compacted(u32),
}

pub const DEFAULT_ARMS: [Arm; 5] = [
    Arm::Blind,
    Arm::Full,
    Arm::Compacted(1),
    Arm::Compacted(3),
    Arm::Compacted(5),
];

impl FromStr for Arm {
    type Err = String;

    fn from_str(arm: &str) -> Result<Self, Self::Err> {
        match arm {
            "blind" => Ok(Self::Blind),
            "full" => Ok(Self::Full),
            _ => arm
                .strip_prefix("compacted-")
                .and_then(|times| times.parse().ok())
                .filter(|times| *times > 0)
                .map(Self::Compacted)
                .ok_or_else(|| "expected blind, full or compacted-<times>".to_string()),
        }
    }
}

impl fmt::Display for Arm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blind => write!(f, "blind"),
            Self::Full => write!(f, "full"),
            Self::Compacted(times) => write!(f, "compacted-{times}"),
        }
    }
}

impl Serialize for Arm {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub arms: Vec<Arm>,
    pub repeats: u32,
    pub keep_recent_tokens: u32,
    pub concurrency: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            arms: DEFAULT_ARMS.to_vec(),
            repeats: 3,
            keep_recent_tokens: DEFAULT_KEEP_RECENT_TOKENS,
            concurrency: DEFAULT_CONCURRENCY,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub correct: usize,
    pub total: usize,
}

impl Tally {
    fn record(&mut self, correct: bool) {
        self.correct += usize::from(correct);
        self.total += 1;
    }

    fn add(&mut self, other: Tally) {
        self.correct += other.correct;
        self.total += other.total;
    }

    pub fn accuracy(&self) -> f64 {
        ratio(self.correct as f64, self.total as f64).unwrap_or(0.0)
    }
}

/// How the answers to one case's probes were graded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Score {
    pub overall: Tally,
    pub by_kind: BTreeMap<ProbeKind, Tally>,
    pub failed_probes: Vec<String>,
    /// Of the failed probes, those the model said it does not know.
    pub unknown: usize,
    /// Of the failed probes, those with no answer the parser could find.
    pub unparseable: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Measurement {
    pub score: Score,
    /// The size of each summary in turn, by the reference tokenizer.
    pub summary_tokens: Vec<u64>,
    pub usage: Usage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunResult {
    pub case_id: String,
    pub arm: Arm,
    pub repeat: u32,
    pub measurement: Option<Measurement>,
    /// Why there is no measurement.
    pub error: Option<String>,
}

/// Runs every case through every arm, `repeats` times.
///
/// A run that fails is recorded in its result and does not stop the others. A local conversation
/// among `cases` fails the call before anything is sent.
pub async fn run(
    model: &dyn Model,
    cases: &[Case],
    options: &Options,
) -> anyhow::Result<Vec<RunResult>> {
    for case in cases {
        ensure_synthetic(case)?;
    }
    let mut counter = Counter::new()?;
    let counter = RefCell::new(&mut counter);
    let mut jobs = Vec::new();
    for case in cases.iter().filter(|case| !case.probes.is_empty()) {
        for arm in &options.arms {
            jobs.extend((0..options.repeats).map(|repeat| (case, *arm, repeat)));
        }
    }
    let runs = jobs.into_iter().map(|(case, arm, repeat)| {
        let counter = &counter;
        async move {
            let measured = measure(model, case, arm, options.keep_recent_tokens, counter).await;
            let (measurement, error) = match measured {
                Ok(measurement) => (Some(measurement), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            RunResult {
                case_id: case.id.clone(),
                arm,
                repeat,
                measurement,
                error,
            }
        }
    });
    Ok(stream::iter(runs)
        .buffered(options.concurrency.max(1))
        .collect()
        .await)
}

async fn measure(
    model: &dyn Model,
    case: &Case,
    arm: Arm,
    keep_recent_tokens: u32,
    counter: &RefCell<&mut Counter>,
) -> anyhow::Result<Measurement> {
    let mut usage = Usage::default();
    let mut summary_tokens = Vec::new();
    let history = match arm {
        Arm::Blind => Vec::new(),
        Arm::Full => case.messages.clone(),
        Arm::Compacted(times) => {
            let mut history = Vec::new();
            let mut start = 0;
            for (round, end) in split_points(&case.messages, times)?.into_iter().enumerate() {
                let segment = &case.messages[start..end];
                start = end;
                let segment_turns = turns_from_request(&request_with_history(segment.to_vec()));
                let segment_tokens = counter.borrow_mut().turns(&segment_turns, false);
                // Half the segment at most, so that each round has something new to summarize.
                let keep = u64::from(keep_recent_tokens).min(segment_tokens / 2).max(1) as u32;
                history.extend_from_slice(segment);

                let (request, plan) = compaction_request(case, history.clone(), keep)?;
                let reply = model
                    .complete(request)
                    .await
                    .with_context(|| format!("compaction {} of {times}", round + 1))?;
                ensure!(!reply.text.trim().is_empty(), "the summary is empty");
                usage.add(reply.usage);
                summary_tokens.push(counter.borrow_mut().text(&reply.text));
                history.push(plan.finished_message(&format!("eval-summary-{round}"), &reply.text));
            }
            history
        }
    };

    let reply = model
        .complete(question_request(case, history)?)
        .await
        .context("the questions")?;
    usage.add(reply.usage);
    Ok(Measurement {
        score: grade(&case.probes, &reply.text),
        summary_tokens,
        usage,
    })
}

/// Nothing from the user's own database may reach a provider.
fn ensure_synthetic(case: &Case) -> anyhow::Result<()> {
    match case.origin {
        Origin::Synthetic => Ok(()),
        Origin::Local => bail!(
            "{} is a local conversation, which is never sent to a provider",
            case.id
        ),
    }
}

fn compaction_request(
    case: &Case,
    history: Vec<api::Message>,
    keep_recent_tokens: u32,
) -> anyhow::Result<(api::Request, Plan)> {
    ensure_synthetic(case)?;
    let max_output_tokens = CompactionSettings::default().summary_max_output_tokens(None);
    let request = summary_request(history, keep_recent_tokens, 0, max_output_tokens);
    let plan = compaction::plan(&request).ok_or_else(|| anyhow!("no summary was planned"))?;
    Ok((request, plan))
}

fn question_request(case: &Case, history: Vec<api::Message>) -> anyhow::Result<api::Request> {
    use api::request::input::user_inputs::{UserInput, user_input};

    ensure_synthetic(case)?;
    Ok(api::Request {
        input: Some(api::request::Input {
            r#type: Some(api::request::input::Type::UserInputs(
                api::request::input::UserInputs {
                    inputs: vec![UserInput {
                        input: Some(user_input::Input::UserQuery(
                            api::request::input::UserQuery {
                                query: question_text(&case.probes),
                                ..Default::default()
                            },
                        )),
                    }],
                },
            )),
            ..Default::default()
        }),
        ..request_with_history(history)
    })
}

fn question_text(probes: &[Probe]) -> String {
    let questions = probes
        .iter()
        .enumerate()
        .map(|(index, probe)| format!("{}. {}", index + 1, probe.question))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Pause the work and answer these questions about our conversation so far. Use only what \
         the conversation says: do not guess, run commands or read files. Answer each question on one \
         line, as its number, a period and the answer. Quote paths, names, values and error \
         messages exactly. If the conversation does not say, answer `unknown`.\n\n{questions}"
    )
}

/// Where each of `segments` contiguous parts of the conversation ends, the last at its end.
///
/// The parts are about the same size. The app compacts just before it sends a question or tool
/// results, so a part ends only where every tool call has its result and the agent's step is over.
fn split_points(messages: &[api::Message], segments: u32) -> anyhow::Result<Vec<usize>> {
    use prost::Message as _;

    let segments = segments as usize;
    ensure!(
        segments > 0,
        "a compacted arm needs at least one compaction"
    );
    let mut open_calls = BTreeSet::new();
    let mut size = 0;
    // Each valid end, with the size of everything before it.
    let mut ends = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let answers_call = matches!(message.message, Some(Message::ToolCallResult(_)));
        let follows_result = index > 0
            && matches!(
                messages[index - 1].message,
                Some(Message::ToolCallResult(_))
            );
        let step_is_over = (follows_result && !answers_call) || opens_user_turn(message);
        if index > 0 && open_calls.is_empty() && step_is_over {
            ends.push((index, size));
        }
        match message.message.as_ref() {
            Some(Message::ToolCall(call)) => {
                open_calls.insert(call.tool_call_id.as_str());
            }
            Some(Message::ToolCallResult(result)) => {
                open_calls.remove(result.tool_call_id.as_str());
            }
            _ => {}
        }
        size += message.encoded_len();
    }
    ensure!(
        !messages.is_empty() && ends.len() + 1 >= segments,
        "the conversation is too short to compact {segments} times"
    );

    let mut points = Vec::with_capacity(segments);
    let mut next = 0;
    for part in 1..segments {
        let target = size * part / segments;
        // Leaves enough ends for the parts after this one.
        let last = ends.len() - (segments - 1 - part);
        let chosen = (next..last)
            .min_by_key(|candidate| ends[*candidate].1.abs_diff(target))
            .ok_or_else(|| anyhow!("no place to end part {part}"))?;
        points.push(ends[chosen].0);
        next = chosen + 1;
    }
    points.push(messages.len());
    Ok(points)
}

fn opens_user_turn(message: &api::Message) -> bool {
    matches!(
        message.message,
        Some(
            Message::UserQuery(_)
                | Message::SystemQuery(_)
                | Message::InvokeSkill(_)
                | Message::CodeReview(_)
        )
    )
}

pub fn grade(probes: &[Probe], reply: &str) -> Score {
    let answers = parse_answers(reply, probes.len());
    let mut score = Score::default();
    for (probe, answer) in probes.iter().zip(answers) {
        let is_unknown = answer.as_deref().is_some_and(says_unknown);
        let correct = !is_unknown
            && answer
                .as_deref()
                .is_some_and(|answer| is_correct(probe, answer));
        score.overall.record(correct);
        score.by_kind.entry(probe.kind).or_default().record(correct);
        if !correct {
            score.failed_probes.push(probe.id.clone());
            score.unknown += usize::from(is_unknown);
            score.unparseable += usize::from(answer.is_none());
        }
    }
    score
}

fn is_correct(probe: &Probe, answer: &str) -> bool {
    let answer = answer.to_lowercase();
    let contains = |text: &String| answer.contains(&text.to_lowercase());
    probe
        .expect
        .iter()
        .all(|alternatives| alternatives.iter().any(contains))
        && !probe.forbid.iter().any(contains)
}

fn says_unknown(answer: &str) -> bool {
    answer
        .trim_matches(|c: char| !c.is_alphanumeric())
        .eq_ignore_ascii_case("unknown")
}

/// The answer to each of `count` numbered questions, or `None` where the reply has none.
///
/// Numbers may be wrapped in Markdown or prefixed with `Q` or `Answer`, and an answer may run over
/// several lines. Numbers only count upwards, so a smaller number inside an answer stays part of
/// it. A reply to a single question needs no number.
fn parse_answers(reply: &str, count: usize) -> Vec<Option<String>> {
    let mut answers: Vec<Option<String>> = vec![None; count];
    let mut current = 0;
    for line in reply.lines() {
        if let Some((number, rest)) = numbered_line(line)
            && number > current
            && number <= count
        {
            current = number;
            answers[number - 1] = Some(rest.to_string());
        } else if current > 0
            && let Some(answer) = answers[current - 1].as_mut()
        {
            answer.push('\n');
            answer.push_str(line);
        }
    }
    if count == 1 && answers[0].is_none() {
        answers[0] = Some(reply.to_string());
    }
    answers
        .into_iter()
        .map(|answer| {
            answer
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        })
        .collect()
}

fn numbered_line(line: &str) -> Option<(usize, &str)> {
    let is_markup = |c: char| c.is_whitespace() || "*_#>-`([|".contains(c);
    let mut rest = line.trim_start_matches(is_markup);
    for prefix in ["answer", "question", "a", "q"] {
        if let Some(head) = rest.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            rest = rest[prefix.len()..].trim_start();
            break;
        }
    }
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let number = rest[..digits].parse().ok()?;
    let after = rest[digits..].trim_start_matches(['*', '_', '`']);
    let separator = after
        .chars()
        .next()
        .filter(|c| ".):]：、．|".contains(*c))?;
    let answer = &after[separator.len_utf8()..];
    // `1.5 seconds` is not an answer to question 1.
    if separator == '.' && answer.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some((number, answer.trim_start_matches(['*', '_']).trim_start()))
}

fn ratio(part: f64, whole: f64) -> Option<f64> {
    (whole > 0.0).then(|| part / whole)
}

/// A value over the repeats of a run.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Spread {
    pub mean: f64,
    pub min: f64,
    pub max: f64,
}

impl Spread {
    fn of(values: &[f64]) -> Option<Self> {
        Some(Self {
            mean: ratio(values.iter().sum(), values.len() as f64)?,
            min: values.iter().copied().reduce(f64::min)?,
            max: values.iter().copied().reduce(f64::max)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaseSummary {
    pub case_id: String,
    pub arm: Arm,
    pub accuracy: Option<Spread>,
    pub failed_runs: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArmSummary {
    pub arm: Arm,
    pub runs: usize,
    pub failed_runs: usize,
    /// Over the repeats, each with the answers of all its cases pooled.
    pub accuracy: Option<Spread>,
    /// Correct answers per run relative to the uncompacted arm, over the cases that both arms
    /// measured, so that a failed run does not count as lost facts.
    pub retention: Option<f64>,
    pub by_kind: BTreeMap<ProbeKind, Tally>,
    pub unknown: usize,
    pub unparseable: usize,
    pub mean_summary_tokens: Option<f64>,
    pub usage: Usage,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Aggregate {
    pub arms: Vec<ArmSummary>,
    pub cases: Vec<CaseSummary>,
}

pub fn aggregate(results: &[RunResult]) -> Aggregate {
    let mut by_arm: BTreeMap<Arm, Vec<&RunResult>> = BTreeMap::new();
    let mut by_case: BTreeMap<(&str, Arm), Vec<&RunResult>> = BTreeMap::new();
    for result in results {
        by_arm.entry(result.arm).or_default().push(result);
        by_case
            .entry((&result.case_id, result.arm))
            .or_default()
            .push(result);
    }

    let mean_correct = by_case
        .iter()
        .filter_map(|(key, runs)| {
            let correct = measurements(runs)
                .map(|(_, measured)| measured.score.overall.correct as f64)
                .collect::<Vec<_>>();
            Some((*key, Spread::of(&correct)?.mean))
        })
        .collect::<BTreeMap<_, _>>();
    let retention = |arm: Arm| {
        let (kept, ceiling) = mean_correct
            .iter()
            .filter(|((_, candidate), _)| *candidate == arm)
            .filter_map(|((case_id, _), kept)| {
                Some((*kept, *mean_correct.get(&(*case_id, Arm::Full))?))
            })
            .fold((0.0, 0.0), |sum, pair| (sum.0 + pair.0, sum.1 + pair.1));
        ratio(kept, ceiling)
    };

    let cases = by_case
        .iter()
        .map(|((case_id, arm), runs)| {
            let accuracies = measurements(runs)
                .map(|(_, measured)| measured.score.overall.accuracy())
                .collect::<Vec<_>>();
            CaseSummary {
                case_id: case_id.to_string(),
                arm: *arm,
                accuracy: Spread::of(&accuracies),
                failed_runs: runs.len() - accuracies.len(),
            }
        })
        .collect();
    let arms = by_arm
        .iter()
        .map(|(arm, runs)| summarize_arm(*arm, runs, retention(*arm)))
        .collect();
    Aggregate { arms, cases }
}

fn measurements<'a>(
    runs: &'a [&'a RunResult],
) -> impl Iterator<Item = (u32, &'a Measurement)> + 'a {
    runs.iter()
        .filter_map(|run| Some((run.repeat, run.measurement.as_ref()?)))
}

fn summarize_arm(arm: Arm, runs: &[&RunResult], retention: Option<f64>) -> ArmSummary {
    let mut by_repeat: BTreeMap<u32, Tally> = BTreeMap::new();
    let mut by_kind: BTreeMap<ProbeKind, Tally> = BTreeMap::new();
    let mut summary_tokens = Vec::new();
    let mut usage = Usage::default();
    let (mut measured_runs, mut unknown, mut unparseable) = (0, 0, 0);
    for (repeat, measured) in measurements(runs) {
        measured_runs += 1;
        by_repeat
            .entry(repeat)
            .or_default()
            .add(measured.score.overall);
        for (kind, tally) in &measured.score.by_kind {
            by_kind.entry(*kind).or_default().add(*tally);
        }
        unknown += measured.score.unknown;
        unparseable += measured.score.unparseable;
        summary_tokens.extend(measured.summary_tokens.iter().map(|tokens| *tokens as f64));
        usage.add(measured.usage);
    }
    let accuracies = by_repeat.values().map(Tally::accuracy).collect::<Vec<_>>();
    ArmSummary {
        arm,
        runs: runs.len(),
        failed_runs: runs.len() - measured_runs,
        accuracy: Spread::of(&accuracies),
        retention,
        by_kind,
        unknown,
        unparseable,
        mean_summary_tokens: Spread::of(&summary_tokens).map(|spread| spread.mean),
        usage,
    }
}

/// What one arm of a run would cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArmCost {
    pub arm: Arm,
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// The cases this arm cannot run, and why.
    pub skipped: Vec<(String, String)>,
}

/// Estimates what [`run`] would send with the default keep, without calling a provider.
///
/// Each run is carried out against a stand-in model that writes filler of an assumed length, so
/// the input is counted on the real requests and only the output is a guess. A reasoning model's
/// thinking comes on top.
pub fn plan_cost(
    cases: &[Case],
    arms: &[Arm],
    repeats: u32,
    counter: &mut Counter,
) -> anyhow::Result<Vec<ArmCost>> {
    for case in cases {
        ensure_synthetic(case)?;
    }
    let counter = RefCell::new(counter);
    let costs = arms.iter().map(|arm| {
        let model = CountingModel {
            counter: &counter,
            calls: RefCell::default(),
        };
        let mut skipped = Vec::new();
        for case in cases.iter().filter(|case| !case.probes.is_empty()) {
            let measured = measure(&model, case, *arm, DEFAULT_KEEP_RECENT_TOKENS, &counter);
            if let Err(error) = futures::executor::block_on(measured) {
                skipped.push((case.id.clone(), format!("{error:#}")));
            }
        }
        let (calls, usage) = model.calls.into_inner();
        let repeats = u64::from(repeats);
        ArmCost {
            arm: *arm,
            calls: calls * repeats,
            input_tokens: usage.input * repeats,
            output_tokens: usage.output * repeats,
            skipped,
        }
    });
    Ok(costs.collect())
}

struct CountingModel<'a, 'b> {
    counter: &'a RefCell<&'b mut Counter>,
    calls: RefCell<(u64, Usage)>,
}

impl Model for CountingModel<'_, '_> {
    fn complete(&self, request: api::Request) -> LocalBoxFuture<'_, anyhow::Result<Reply>> {
        let mut counter = self.counter.borrow_mut();
        let (input, text, output) = match compaction::plan(&request) {
            Some(plan) => (
                counter.text(SUMMARIZATION_SYSTEM_PROMPT) + counter.text(&plan.prompt_text),
                // One token a word.
                " fact".repeat(ASSUMED_SUMMARY_TOKENS as usize),
                ASSUMED_SUMMARY_TOKENS,
            ),
            None => {
                let turns = turns_from_request(&request);
                let questions = match turns.last() {
                    Some(local_inference::convert::Turn::User(text)) => {
                        text.lines()
                            .filter(|line| numbered_line(line).is_some())
                            .count() as u64
                    }
                    _ => 0,
                };
                (
                    counter.text(&Prompt::for_request(&request).system)
                        + counter.turns(&turns, false),
                    String::new(),
                    questions * ASSUMED_TOKENS_PER_ANSWER,
                )
            }
        };
        let usage = Usage {
            input,
            cached_input: 0,
            output,
        };
        let mut calls = self.calls.borrow_mut();
        calls.0 += 1;
        calls.1.add(usage);
        std::future::ready(Ok(Reply { text, usage })).boxed_local()
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
