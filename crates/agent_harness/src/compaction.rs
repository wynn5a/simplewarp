//! Compaction: replacing the older part of a conversation with a structured summary so the rest
//! fits in the model's context window.
//!
//! Ported from pi's compaction (`@mariozechner/pi-coding-agent` 0.73.1, `docs/compaction.md`):
//! compact once the context is within `reserve_tokens` of the window, keep roughly the newest
//! `keep_recent_tokens` verbatim, and summarize everything before that in a fixed Markdown
//! structure, updating the previous summary instead of starting over.
//!
//! Beyond pi: the user's own messages survive word for word next to the summary, older tool results
//! in the kept tail are shortened, and the summary request is itself kept within the window.

use std::collections::BTreeSet;

use crate::budget::{TokenEstimate, estimate_tokens};

/// Tokens left free below the window before compaction triggers.
pub const DEFAULT_RESERVE_TOKENS: u32 = 16_384;

/// Estimated tokens at the end of the conversation kept verbatim.
pub const DEFAULT_KEEP_RECENT_TOKENS: u32 = 20_000;

/// The range a token-count setting is clamped to.
pub const MIN_TOKEN_SETTING: u32 = 1_000;
pub const MAX_TOKEN_SETTING: u32 = 1_000_000;

/// The smallest output cap a summary request gets.
const MIN_SUMMARY_OUTPUT_TOKENS: u32 = 1_024;

/// The estimated tokens of the user's messages kept word for word when no tail is kept.
const MIN_USER_MESSAGE_TOKENS: u64 = 1_000;

/// When and how much to compact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionSettings {
    /// Whether the agent compacts on its own; `/compact` works either way.
    pub enabled: bool,
    /// The window auto-compaction works with when the model's own is larger. `None` uses the
    /// model's.
    pub context_window: Option<u32>,
    pub reserve_tokens: u32,
    pub keep_recent_tokens: u32,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            context_window: None,
            reserve_tokens: DEFAULT_RESERVE_TOKENS,
            keep_recent_tokens: DEFAULT_KEEP_RECENT_TOKENS,
        }
    }
}

impl CompactionSettings {
    /// The settings with each token count clamped to [`MIN_TOKEN_SETTING`]..=[`MAX_TOKEN_SETTING`],
    /// so a hand-edited settings file cannot turn compaction into nonsense. The window is kept above
    /// the reserve, since a reserve that fills it turns auto-compaction off.
    pub fn clamped(self) -> Self {
        let clamp = |tokens: u32| tokens.clamp(MIN_TOKEN_SETTING, MAX_TOKEN_SETTING);
        let reserve_tokens = clamp(self.reserve_tokens);
        Self {
            context_window: self
                .context_window
                .map(|window| window.max(reserve_tokens + MIN_TOKEN_SETTING)),
            reserve_tokens,
            keep_recent_tokens: clamp(self.keep_recent_tokens),
            ..self
        }
    }

    /// The window that compaction works with for a model with `window`.
    pub fn compaction_window(&self, window: u32) -> u32 {
        self.context_window.map_or(window, |own| own.min(window))
    }

    /// The usage above which a conversation is compacted.
    pub fn threshold(&self, window: u32) -> u64 {
        u64::from(
            self.compaction_window(window)
                .saturating_sub(self.reserve_tokens),
        )
    }

    /// The tokens to keep verbatim in a window of this size.
    ///
    /// Capped at two fifths of the threshold, so that one compaction brings a small window well
    /// under it, with room for the summary and the user's messages: a 32k window with the default
    /// reserve has a threshold of 16,384, below the default keep.
    /// 0 when the reserve is as large as the window: nothing is kept, and a summary replaces the
    /// whole conversation.
    pub fn keep_recent_for(&self, window: u32) -> u32 {
        let most = u32::try_from(self.threshold(window) / 5 * 2).unwrap_or(u32::MAX);
        self.keep_recent_tokens.min(most)
    }

    /// The output cap of a summary request: four fifths of the reserve (pi's rule, so the summary
    /// fits in the room the reserve keeps), and no more than a quarter of the window when it is
    /// known, so a small model's input and output still fit together.
    pub fn summary_max_output_tokens(&self, window: Option<u32>) -> u32 {
        let from_reserve = self.reserve_tokens / 5 * 4;
        let cap = window.map_or(from_reserve, |window| from_reserve.min(window / 4));
        cap.max(MIN_SUMMARY_OUTPUT_TOKENS)
    }
}

/// Whether a conversation using `used` tokens of `window` should be compacted before its next
/// request.
///
/// `last_compacted_to` is the usage the previous compaction left, if there was one. When that was
/// still above the threshold, the kept tail alone is too big, and compacting again only helps
/// once another `keep_recent` worth of new content can move the cut past it.
pub fn should_compact(
    used: u64,
    window: u32,
    settings: &CompactionSettings,
    last_compacted_to: Option<u64>,
) -> bool {
    let threshold = settings.threshold(window);
    // A reserve as large as the window would compact before every request.
    if !settings.enabled || threshold == 0 || used <= threshold {
        return false;
    }
    match last_compacted_to {
        Some(after) if after > threshold => {
            used >= after.saturating_add(u64::from(settings.keep_recent_for(window)))
        }
        Some(_) | None => true,
    }
}

/// What a conversation entry is, as far as cutting is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    User,
    /// A reply, with any tool calls it made.
    Assistant,
    /// The results of the tool calls in the entry before.
    ToolResults,
}

/// One entry of the conversation, oldest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub kind: EntryKind,
    /// Estimated tokens.
    pub tokens: u64,
}

/// Where to cut a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutPoint {
    /// The first entry kept verbatim. Everything before it is summarized.
    pub first_kept: usize,
    /// When the cut falls inside a turn, the user entry that opened it. The entries from there to
    /// the cut are summarized as that turn's prefix, separately from the history before it.
    pub turn_start: Option<usize>,
}

/// Picks the cut that keeps about `keep_recent_tokens` of the newest entries.
///
/// Walking back from the newest entry, the cut is the first user or assistant entry at or after
/// the one where the budget is reached. Tool results are never a cut, so a call and its results
/// stay on the same side. When large results push the cut so far that less than half the budget
/// is kept, it goes back to their call instead, if that keeps at most half as much again as the
/// budget. When the whole conversation is within the budget the newer half of it is kept, so that
/// compacting always makes progress. `None` when nothing would be summarized.
pub fn find_cut_point(entries: &[Entry], keep_recent_tokens: u64) -> Option<CutPoint> {
    let is_cut_point = |index: usize| match entries[index].kind {
        EntryKind::User | EntryKind::Assistant => true,
        EntryKind::ToolResults => false,
    };
    let newest_cut_point = (0..entries.len())
        .rev()
        .find(|index| is_cut_point(*index))?;

    let total = entries.iter().map(|entry| entry.tokens).sum::<u64>();
    let keep_recent_tokens = keep_recent_tokens.min(total / 2);
    let mut accumulated = 0_u64;
    let mut cut = newest_cut_point;
    for index in (0..entries.len()).rev() {
        accumulated = accumulated.saturating_add(entries[index].tokens);
        if accumulated >= keep_recent_tokens {
            cut = (index..entries.len())
                .find(|candidate| is_cut_point(*candidate))
                .unwrap_or(newest_cut_point);
            let kept_from = |start: usize| {
                entries[start..]
                    .iter()
                    .map(|entry| entry.tokens)
                    .sum::<u64>()
            };
            if kept_from(cut) < keep_recent_tokens / 2
                && let Some(call) = (0..=index).rev().find(|index| is_cut_point(*index))
                && kept_from(call) <= keep_recent_tokens.saturating_add(keep_recent_tokens / 2)
            {
                cut = call;
            }
            break;
        }
    }

    // The first entry alone goes over the budget: summarize just that one, rather than everything.
    if cut == 0 {
        cut = (1..entries.len()).find(|candidate| is_cut_point(*candidate))?;
    }
    let turn_start = match entries[cut].kind {
        EntryKind::User => None,
        EntryKind::Assistant | EntryKind::ToolResults => (0..cut)
            .rev()
            .find(|index| entries[*index].kind == EntryKind::User),
    };
    Some(CutPoint {
        first_kept: cut,
        turn_start,
    })
}

/// The files a conversation read and modified, gathered from its tool calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileOps {
    read: BTreeSet<String>,
    modified: BTreeSet<String>,
}

impl FileOps {
    pub fn read(&mut self, path: impl Into<String>) {
        self.read.insert(path.into());
    }

    pub fn modified(&mut self, path: impl Into<String>) {
        self.modified.insert(path.into());
    }

    /// The files only read, and the files modified, each sorted.
    pub fn lists(&self) -> (Vec<String>, Vec<String>) {
        let read = self
            .read
            .iter()
            .filter(|path| !self.modified.contains(*path))
            .cloned()
            .collect();
        (read, self.modified.iter().cloned().collect())
    }
}

const READ_FILES_OPEN: &str = "<read-files>";
const READ_FILES_CLOSE: &str = "</read-files>";
const MODIFIED_FILES_OPEN: &str = "<modified-files>";
const MODIFIED_FILES_CLOSE: &str = "</modified-files>";

/// The file lists as the tagged blocks that end a summary, or nothing when both are empty.
pub fn format_file_lists(read: &[String], modified: &[String]) -> String {
    let mut sections = Vec::new();
    if !read.is_empty() {
        sections.push(format!(
            "{READ_FILES_OPEN}\n{}\n{READ_FILES_CLOSE}",
            read.join("\n")
        ));
    }
    if !modified.is_empty() {
        sections.push(format!(
            "{MODIFIED_FILES_OPEN}\n{}\n{MODIFIED_FILES_CLOSE}",
            modified.join("\n")
        ));
    }
    if sections.is_empty() {
        return String::new();
    }
    format!("\n\n{}", sections.join("\n\n"))
}

const USER_MESSAGES_OPEN: &str = "<user-messages>";
const USER_MESSAGES_CLOSE: &str = "</user-messages>";

/// The user's summarized `messages`, oldest first, as a tagged block to append to the summary, or
/// nothing when there are none.
///
/// Takes up to a quarter of `keep_recent_tokens`, on top of them. The first message, which usually
/// states the task, goes in first and then the newest ones; a message longer than half the budget
/// loses its middle.
pub fn format_user_messages(messages: &[&str], keep_recent_tokens: u32) -> String {
    let budget = (u64::from(keep_recent_tokens) / 4).max(MIN_USER_MESSAGE_TOKENS);
    let shorten = |message: &str| {
        let tokens = estimate_tokens(message).max(1);
        let chars = message.chars().count() as u64;
        cut_middle(
            message,
            usize::try_from(chars * (budget / 2) / tokens).unwrap_or(usize::MAX),
            "characters cut",
        )
    };
    let Some((first, rest)) = messages.split_first() else {
        return String::new();
    };
    let first = shorten(first);
    let mut used = estimate_tokens(&first);
    let mut newest = Vec::new();
    for message in rest.iter().rev() {
        let message = shorten(message);
        used += estimate_tokens(&message);
        if used > budget {
            break;
        }
        newest.push(message);
    }
    let omitted = rest.len() - newest.len();
    let mut blocks = vec![first];
    if omitted > 0 {
        blocks.push(format!("[... {omitted} messages left out ...]"));
    }
    blocks.extend(newest.into_iter().rev());
    format!(
        "\n\n{USER_MESSAGES_OPEN}\nThe user's messages from the summarized part, word for word, \
         oldest first. Later ones override earlier ones, and they may already be done.\n\n{}\n\
         {USER_MESSAGES_CLOSE}",
        blocks.join("\n\n---\n\n")
    )
}

/// A summary without the blocks that [`format_user_messages`] and [`format_file_lists`] appended to
/// it, in that order.
pub fn strip_appendix(summary: &str) -> &str {
    let block = |tag: &str| format!("\n\n{tag}\n");
    let start = summary.find(&block(USER_MESSAGES_OPEN)).or_else(|| {
        [READ_FILES_OPEN, MODIFIED_FILES_OPEN]
            .iter()
            .filter_map(|tag| summary.rfind(&block(tag)))
            .min()
    });
    match start {
        Some(start) => summary[..start].trim_end(),
        None => summary,
    }
}

/// One message of the conversation to summarize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptItem<'a> {
    User(&'a str),
    Assistant {
        text: &'a str,
        reasoning: &'a str,
        /// Each call as `name(key=value, …)`, values JSON-encoded.
        tool_calls: Vec<String>,
    },
    ToolResult(&'a str),
}

/// The longest text of each kind, in characters, that a summary request shows in full. Longer text
/// loses its middle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptLimits {
    pub user: usize,
    pub reply: usize,
    /// 0 leaves reasoning out.
    pub reasoning: usize,
    /// Per tool call, its name included.
    pub tool_call: usize,
    pub tool_result: usize,
}

/// The limits to try in turn until a summary request fits its budget.
pub const TRANSCRIPT_LIMITS: [TranscriptLimits; 3] = [
    TranscriptLimits {
        user: 8_000,
        reply: 8_000,
        reasoning: 1_000,
        tool_call: 1_500,
        tool_result: 2_000,
    },
    TranscriptLimits {
        user: 4_000,
        reply: 3_000,
        reasoning: 0,
        tool_call: 400,
        tool_result: 600,
    },
    TranscriptLimits {
        user: 1_500,
        reply: 800,
        reasoning: 0,
        tool_call: 150,
        tool_result: 150,
    },
];

/// The most a summary request should hold, for a conversation of `context_tokens`: it fitted the
/// window, so three quarters of it leave room for the summary. `None` when the size is unknown.
pub fn summary_request_budget(context_tokens: u64) -> Option<u64> {
    (context_tokens > 0).then_some(context_tokens / 4 * 3)
}

/// The most a summary request may hold for the summarizing model's `window`, which can be smaller
/// than the conversation after a switch of models.
///
/// The summary's `max_output_tokens` are set aside, and a fifth of the rest covers the error of
/// the token estimate.
pub fn summary_request_limit(window: u32, max_output_tokens: u32) -> u64 {
    u64::from(window.saturating_sub(max_output_tokens)) / 5 * 4
}

/// `text` with its middle cut out, down to `share` of its characters.
pub fn cut_to_share(text: &str, share: f64) -> String {
    let chars = text.chars().count() as f64 * share.clamp(0., 1.);
    cut_middle(text, chars as usize, "characters cut")
}

/// The conversation as labelled text.
///
/// The model is asked to summarize text rather than shown the messages themselves, so that it
/// does not carry on the conversation.
pub fn serialize(items: &[TranscriptItem], limits: &TranscriptLimits) -> String {
    let mut parts = Vec::new();
    let mut push = |label: &str, text: &str, max_chars: usize| {
        if !text.is_empty() && max_chars > 0 {
            parts.push(format!(
                "[{label}]: {}",
                cut_middle(text, max_chars, "characters cut")
            ));
        }
    };
    for item in items {
        match item {
            TranscriptItem::User(text) => push("User", text, limits.user),
            TranscriptItem::Assistant {
                text,
                reasoning,
                tool_calls,
            } => {
                push("Assistant thinking", reasoning, limits.reasoning);
                push("Assistant", text, limits.reply);
                let calls = tool_calls
                    .iter()
                    .map(|call| cut_middle(call, limits.tool_call, "characters cut"))
                    .collect::<Vec<_>>()
                    .join("; ");
                push("Assistant tool calls", &calls, usize::MAX);
            }
            TranscriptItem::ToolResult(content) => {
                let content = cut_output(content, limits.tool_result, "characters cut");
                push("Tool result", &content, usize::MAX);
            }
        }
    }
    parts.join("\n\n")
}

/// Estimated tokens of a transcript item, as [`find_cut_point`] counts them.
pub fn estimate_item_tokens(item: &TranscriptItem) -> u64 {
    let mut estimate = TokenEstimate::default();
    match item {
        TranscriptItem::User(text) | TranscriptItem::ToolResult(text) => estimate.add(text),
        TranscriptItem::Assistant {
            text,
            reasoning,
            tool_calls,
        } => {
            estimate.add(text);
            estimate.add(reasoning);
            tool_calls.iter().for_each(|call| estimate.add(call));
        }
    }
    estimate.tokens()
}

/// `text`, or its first two thirds and last third of `max_chars` around a note that counts the
/// characters between them and ends in `note`. The end is kept because output tends to finish with
/// what matters, such as the error.
fn cut_middle(text: &str, max_chars: usize, note: &str) -> String {
    let chars = text.chars().count();
    if chars <= max_chars {
        return text.to_string();
    }
    let tail = max_chars / 3;
    let head = max_chars - tail;
    let byte = |index: usize| {
        text.char_indices()
            .nth(index)
            .map_or(text.len(), |(byte, _)| byte)
    };
    format!(
        "{}\n[... {} {note} ...]\n{}",
        &text[..byte(head)],
        chars - max_chars,
        &text[byte(chars - tail)..]
    )
}

/// The start of a line, after any indentation and in lower case, that reports a failure.
const FAILURE_PREFIXES: [&str; 9] = [
    "error",
    "fatal",
    "fail",
    "panic",
    "assert",
    "exception",
    "traceback",
    "thread '",
    "caused by",
];

/// Tool output cut like [`cut_middle`], with the lines that report a failure picked out of the
/// middle, for up to half as many characters again.
fn cut_output(text: &str, max_chars: usize, note: &str) -> String {
    let cut = cut_middle(text, max_chars, note);
    let chars = text.chars().count();
    if chars <= max_chars {
        return cut;
    }
    let tail = max_chars / 3;
    let middle = text
        .chars()
        .skip(max_chars - tail)
        .take(chars - max_chars)
        .collect::<String>();
    let mut room = max_chars / 2;
    let mut failures = Vec::new();
    for line in middle.lines().map(str::trim) {
        let start = line.chars().take(16).collect::<String>().to_lowercase();
        if !FAILURE_PREFIXES
            .iter()
            .any(|prefix| start.starts_with(prefix))
        {
            continue;
        }
        let line = line.chars().take(300).collect::<String>();
        let Some(left) = room.checked_sub(line.chars().count()) else {
            break;
        };
        room = left;
        failures.push(line);
    }
    if failures.is_empty() {
        return cut;
    }
    format!(
        "{cut}\n[failures in the part that was cut:]\n{}",
        failures.join("\n")
    )
}

/// The newest turns of tool results that a compaction keeps whole in the tail.
pub const WHOLE_RESULT_TURNS: usize = 2;

/// The longest older tool result, in characters, that a compaction keeps whole in the tail.
const KEPT_RESULT_MAX_CHARS: usize = 4_000;

/// An older tool result as the kept tail replays it. The compaction rewrites the prompt anyway, so
/// shortening it then costs no extra cache miss.
pub fn shorten_kept_result(content: &str) -> String {
    cut_output(
        content,
        KEPT_RESULT_MAX_CHARS,
        "characters cut to save context; run the tool again if you need them",
    )
}

/// The system prompt of a summary request.
pub const SUMMARIZATION_SYSTEM_PROMPT: &str = "You are a context summarization assistant. Your \
task is to read a conversation between a user and an AI coding assistant, then produce a \
structured summary following the exact format specified.

Do NOT continue the conversation. Do NOT respond to any questions in the conversation. ONLY \
output the structured summary.";

const SUMMARIZATION_PROMPT: &str = "The messages above are a conversation to summarize. Create a \
structured context checkpoint summary that another LLM will use to continue the work.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned by user]
- [Or \"(none)\" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue]
- [Or \"(none)\" if not applicable]

Keep each section concise. Preserve exact file paths, function names, and error messages.";

const UPDATE_SUMMARIZATION_PROMPT: &str = "The messages above are NEW conversation messages to \
incorporate into the existing summary provided in <previous-summary> tags.

Update the existing structured summary with new information. RULES:
- PRESERVE all existing information from the previous summary
- ADD new progress, decisions, and context from the new messages
- UPDATE the Progress section: move items from \"In Progress\" to \"Done\" when completed
- UPDATE \"Next Steps\" based on what was accomplished
- PRESERVE exact file paths, function names, and error messages
- If something is no longer relevant, you may remove it

Use this EXACT format:

## Goal
[Preserve existing goals, add new ones if the task expanded]

## Constraints & Preferences
- [Preserve existing, add new ones discovered]

## Progress
### Done
- [x] [Include previously done items AND newly completed items]

### In Progress
- [ ] [Current work - update based on progress]

### Blocked
- [Current blockers - remove if resolved]

## Key Decisions
- **[Decision]**: [Brief rationale] (preserve all previous, add new)

## Next Steps
1. [Update based on current state]

## Critical Context
- [Preserve important context, add new if needed]

Keep each section concise. Preserve exact file paths, function names, and error messages.";

/// pi summarizes a split turn's prefix in a second request; here one request asks for both
/// summaries, so the streamed summary stays a single message.
const TURN_PREFIX_PROMPT: &str = "The messages in <turn-prefix> tags are the PREFIX of a turn \
that was too large to keep. The SUFFIX (recent work) is retained and not shown here.

After the summary above, add a line with `---`, then a line `**Turn Context (split turn):**`, \
then summarize the prefix to provide context for the retained suffix:

## Original Request
[What did the user ask for in this turn?]

## Early Progress
- [Key decisions and work done in the prefix]

## Context for Suffix
- [Information needed to understand the retained recent work]

Be concise. Focus on what's needed to understand the kept suffix.";

/// The text of a summary request: the serialized `history`, the split turn's `turn_prefix`, the
/// `previous_summary` to update, and the user's `/compact` `instructions`.
pub fn summary_request_text(
    history: &str,
    turn_prefix: Option<&str>,
    previous_summary: Option<&str>,
    instructions: Option<&str>,
) -> String {
    let mut text = format!("<conversation>\n{history}\n</conversation>\n\n");
    if let Some(prefix) = turn_prefix {
        text.push_str(&format!("<turn-prefix>\n{prefix}\n</turn-prefix>\n\n"));
    }
    match previous_summary {
        Some(previous) => {
            text.push_str(&format!(
                "<previous-summary>\n{previous}\n</previous-summary>\n\n"
            ));
            text.push_str(UPDATE_SUMMARIZATION_PROMPT);
        }
        None => text.push_str(SUMMARIZATION_PROMPT),
    }
    if turn_prefix.is_some() {
        text.push_str("\n\n");
        text.push_str(TURN_PREFIX_PROMPT);
    }
    if let Some(instructions) = instructions.map(str::trim).filter(|text| !text.is_empty()) {
        text.push_str(&format!("\n\nAdditional focus: {instructions}"));
    }
    text
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod tests;
