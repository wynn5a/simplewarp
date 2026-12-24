//! Turns untrusted text and agent actions into what a card shows.

use itertools::Itertools as _;

use crate::ai::agent::{AIAgentActionType, FileEdit};
use crate::util::truncation::truncate_from_end;

const MAX_LINE_CHARS: usize = 300;
const MAX_DETAIL_CHARS: usize = 4_000;
/// Past this size a command stops being something a person can review on a card.
const MAX_APPROVAL_CHARS: usize = 20_000;

/// What an agent is asking to do.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ActionDescription {
    pub message: String,
    pub detail: Option<String>,
    /// Whether `detail` shows everything the action would do.
    pub is_complete: bool,
}

/// Collapses `text` to one capped line, or `None` if nothing visible is left.
pub(super) fn one_line(text: &str) -> Option<String> {
    // Bounds the work for huge inputs. Collapsing can only shorten the text further.
    let line = text
        .chars()
        .take(MAX_LINE_CHARS * 8)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !is_deceptive(*c))
        .collect::<String>()
        .split_whitespace()
        .join(" ");
    (!line.is_empty()).then(|| truncate_from_end(&line, MAX_LINE_CHARS))
}

/// The first line of `text` that has something to show.
pub(super) fn first_line(text: &str) -> Option<String> {
    text.lines().find_map(one_line)
}

/// Caps multi-line `text` that nobody approves from the card.
pub(super) fn preview(text: &str) -> Option<String> {
    let text = text
        .chars()
        .filter(|c| !is_deceptive(*c))
        .take(MAX_DETAIL_CHARS + 1)
        .collect::<String>();
    let text = text.trim();
    (!text.is_empty()).then(|| truncate_from_end(text, MAX_DETAIL_CHARS))
}

/// Characters that are invisible or reorder their neighbours, so the text on screen would not be
/// the text that runs.
fn is_deceptive(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// `mcp_server` is the name of the server that an MCP call goes to, if it is known.
pub(super) fn describe_action(
    action: &AIAgentActionType,
    mcp_server: Option<&str>,
) -> ActionDescription {
    match action {
        AIAgentActionType::RequestCommandOutput { command, .. } => {
            approvable("Wants to run".to_owned(), command.clone())
        }
        AIAgentActionType::CallMCPTool {
            server_id,
            name,
            input,
        } => {
            let tool = one_line(name).unwrap_or_else(|| "an MCP tool".to_owned());
            let message = match mcp_server {
                Some(server) => format!("Wants to use {tool} on {server}"),
                None => format!("Wants to use {tool}"),
            };
            let arguments = if input.is_null() {
                String::new()
            } else {
                format!("\n{input:#}")
            };
            let mut description = approvable(message, format!("{name}{arguments}"));
            description.is_complete &= server_id.is_none() || mcp_server.is_some();
            description
        }
        AIAgentActionType::RequestFileEdits { file_edits, .. } => partial(
            "Wants to edit",
            &file_edits
                .iter()
                .filter_map(FileEdit::file)
                .unique()
                .join("\n"),
        ),
        AIAgentActionType::WriteToLongRunningShellCommand { input, .. } => partial(
            "Wants to type into the running command",
            &String::from_utf8_lossy(input),
        ),
        AIAgentActionType::ReadFiles(request) => partial(
            "Wants to read",
            &request
                .locations
                .iter()
                .map(|location| location.name.as_str())
                .unique()
                .join("\n"),
        ),
        AIAgentActionType::Grep { queries, path } => partial(
            "Wants to search files",
            &format!("{}\nin {path}", queries.join("\n")),
        ),
        AIAgentActionType::FileGlob { patterns, path }
        | AIAgentActionType::FileGlobV2 {
            patterns,
            search_dir: path,
        } => partial(
            "Wants to find files",
            &format!(
                "{}\nin {}",
                patterns.join("\n"),
                path.as_deref().unwrap_or(".")
            ),
        ),
        AIAgentActionType::ReadMCPResource { name, uri, .. } => partial(
            "Wants to read an MCP resource",
            uri.as_deref().unwrap_or(name),
        ),
        AIAgentActionType::ReadShellCommandOutput { .. } => {
            partial("Wants to read the running command's output", "")
        }
        AIAgentActionType::InsertCodeReviewComments { comments, .. } => partial(
            "Wants to add review comments",
            &comments
                .iter()
                .filter_map(|comment| comment.comment_location.as_ref())
                .map(|location| location.relative_file_path.as_str())
                .unique()
                .join("\n"),
        ),
        AIAgentActionType::TransferShellCommandControlToUser { reason } => ActionDescription {
            message: one_line(reason)
                .unwrap_or_else(|| "Wants you to take over the running command".to_owned()),
            detail: None,
            is_complete: false,
        },
        AIAgentActionType::Remember { content, .. } => partial("Wants to remember", content),
    }
}

fn approvable(message: String, detail: String) -> ActionDescription {
    let is_reviewable = !detail.trim().is_empty()
        && !detail.chars().any(is_deceptive)
        && detail.chars().nth(MAX_APPROVAL_CHARS).is_none();
    let detail = if is_reviewable {
        Some(detail)
    } else {
        make_visible(&detail)
    };
    ActionDescription {
        message,
        detail,
        is_complete: is_reviewable,
    }
}

/// Escapes what the eye would miss, so that the reason for not offering Approve is on screen.
fn make_visible(text: &str) -> Option<String> {
    let mut visible = String::new();
    for c in text.chars().take(MAX_APPROVAL_CHARS) {
        if is_deceptive(c) {
            visible.extend(c.escape_unicode());
        } else {
            visible.push(c);
        }
    }
    (!visible.trim().is_empty()).then_some(visible)
}

fn partial(message: &str, detail: &str) -> ActionDescription {
    ActionDescription {
        message: message.to_owned(),
        detail: preview(detail),
        is_complete: false,
    }
}

#[cfg(test)]
#[path = "describe_tests.rs"]
mod tests;
