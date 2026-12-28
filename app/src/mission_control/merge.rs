//! Decides which cards exist, what they say and in which order, from plain data.

use std::cmp::Reverse;
use std::collections::HashMap;

use instant::Instant;
use warpui::{EntityId, WindowId};

use super::describe::{self, ActionDescription};
use super::{Card, CardSource, CardState, PendingApproval};
use crate::ai::agent::AIAgentActionId;
use crate::ai::agent::conversation::{AIConversationId, ConversationStatus};
use crate::terminal::CLIAgent;
use crate::terminal::cli_agent_sessions::{CLIAgentSessionContext, CLIAgentSessionStatus};
use crate::terminal::program_status::{BlockedKind, ProgramState, ProgramStatusRecord};

const NATIVE_AGENT_NAME: &str = "SimpleWarp agent";

/// Everything known about one live terminal.
pub(super) struct TerminalInput<'a> {
    pub terminal_view_id: EntityId,
    pub window_id: WindowId,
    pub directory: Option<String>,
    pub native: Option<NativeInput>,
    pub cli: Option<CliInput<'a>>,
    pub program: Option<&'a ProgramStatusRecord>,
}

pub(super) struct NativeInput {
    pub conversation_id: AIConversationId,
    pub status: ConversationStatus,
    /// Set if the status was loaded with the conversation instead of being reached while the app
    /// ran.
    pub restored: Option<RestoredStatus>,
    pub title: Option<String>,
    /// The error or the last reply, depending on `status`.
    pub outcome: Option<String>,
    pub pending_action: Option<PendingAction>,
}

pub(super) struct RestoredStatus {
    /// When the conversation last ran.
    pub since: Instant,
    /// Whether the terminal shows this conversation, ready for the next prompt.
    pub is_selected: bool,
}

pub(super) struct PendingAction {
    pub id: AIAgentActionId,
    pub description: ActionDescription,
}

#[derive(Clone, Copy)]
pub(super) struct CliInput<'a> {
    pub agent: CLIAgent,
    pub is_plugin_backed: bool,
    pub status: &'a CLIAgentSessionStatus,
    pub context: &'a CLIAgentSessionContext,
}

/// A conversation that could speak for its terminal.
pub(super) struct ConversationCandidate<'a> {
    pub conversation_id: AIConversationId,
    pub status: &'a ConversationStatus,
    /// Whether it is the one the terminal streamed most recently.
    pub is_active: bool,
}

/// The conversation that represents a terminal: the active one, unless only another one is still
/// running or waiting. Outcomes of conversations the user has moved on from do not count.
pub(super) fn representative_conversation<'a>(
    candidates: impl IntoIterator<Item = ConversationCandidate<'a>>,
) -> Option<AIConversationId> {
    candidates
        .into_iter()
        .filter_map(|candidate| {
            let rank = match (native_state(candidate.status), candidate.is_active) {
                (Some(CardState::Blocked), true) => 4,
                (Some(CardState::Working), true) => 3,
                (Some(CardState::Blocked), false) => 2,
                (Some(CardState::Working), false) => 1,
                (Some(CardState::Failed | CardState::Finished) | None, true) => 0,
                (Some(CardState::Failed | CardState::Finished) | None, false) => return None,
            };
            Some((rank, candidate.conversation_id))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, conversation_id)| conversation_id)
}

/// Which report a state came from. Finer than [`CardSource`], so that one source's history never
/// answers for another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Origin {
    Native(AIConversationId),
    CliPlugin,
    Program,
    CliCommand,
}

struct Tracked {
    state: CardState,
    since: Instant,
    is_acknowledged: bool,
}

/// Remembers when each source entered its state and whether the user has dealt with the outcome.
#[derive(Default)]
pub(super) struct Tracker {
    entries: HashMap<(EntityId, Origin), Tracked>,
}

impl Tracker {
    /// Records that `origin` is running, so that its next outcome counts as a new one even if the
    /// cards were not rebuilt in between.
    pub fn note_running(&mut self, terminal_view_id: EntityId, origin: Origin) {
        let key = (terminal_view_id, origin);
        if self
            .entries
            .get(&key)
            .is_some_and(|tracked| tracked.state != CardState::Working)
        {
            self.entries.remove(&key);
        }
    }

    /// Hides every source of the terminal that is in `state` until it enters it again.
    pub fn acknowledge(&mut self, terminal_view_id: EntityId, state: CardState) {
        for ((id, _), tracked) in &mut self.entries {
            if *id == terminal_view_id && tracked.state == state {
                tracked.is_acknowledged = true;
            }
        }
    }

    /// Builds the cards in display order.
    pub fn merge(&mut self, inputs: &[TerminalInput], now: Instant) -> Vec<Card> {
        let mut seen: HashMap<EntityId, Vec<Origin>> = HashMap::new();
        let mut cards = Vec::new();
        for input in inputs {
            let reports = reports(input);
            for (origin, state) in &reports {
                self.observe(input, *origin, *state, now);
            }
            seen.insert(
                input.terminal_view_id,
                reports.iter().map(|(origin, _)| *origin).collect(),
            );
            cards.extend(self.card(input, &reports));
        }
        // An acknowledged outcome is kept while its terminal is closed, because reopening the
        // terminal brings the same outcome back.
        self.entries.retain(|(terminal_view_id, origin), tracked| {
            match seen.get(terminal_view_id) {
                Some(origins) => origins.contains(origin),
                None => tracked.is_acknowledged,
            }
        });
        sort_cards(&mut cards);
        cards
    }

    fn observe(&mut self, input: &TerminalInput, origin: Origin, state: CardState, now: Instant) {
        let key = (input.terminal_view_id, origin);
        if self
            .entries
            .get(&key)
            .is_some_and(|tracked| tracked.state == state)
        {
            return;
        }
        let restored = match origin {
            Origin::Native(_) => input
                .native
                .as_ref()
                .and_then(|native| native.restored.as_ref()),
            Origin::CliPlugin | Origin::Program | Origin::CliCommand => None,
        };
        self.entries.insert(
            key,
            Tracked {
                state,
                since: restored.map_or(now, |restored| restored.since),
                is_acknowledged: false,
            },
        );
    }

    fn card(&self, input: &TerminalInput, reports: &[(Origin, CardState)]) -> Option<Card> {
        let tracked = |origin| self.entries.get(&(input.terminal_view_id, origin));
        let (origin, state) = reports.iter().copied().find(|(origin, _)| match origin {
            // Whatever the user did after a native failure takes the terminal over.
            Origin::Native(_) => tracked(*origin).is_some_and(|tracked| !tracked.is_acknowledged),
            Origin::CliPlugin | Origin::Program | Origin::CliCommand => true,
        })?;
        let tracked = tracked(origin)?;
        if tracked.is_acknowledged {
            return None;
        }

        let CardText {
            source,
            source_name,
            title,
            message,
            detail,
            approval,
        } = match origin {
            Origin::Native(_) => native_text(input.native.as_ref()?, state),
            Origin::CliPlugin => cli_plugin_text(input.cli?),
            Origin::Program => program_text(input.program?, input.cli),
            Origin::CliCommand => cli_command_text(input.cli?),
        };
        let title = title
            .or_else(|| input.directory.as_deref().and_then(describe::one_line))
            .unwrap_or_else(|| source_name.clone());
        Some(Card {
            terminal_view_id: input.terminal_view_id,
            window_id: input.window_id,
            source,
            state,
            title,
            source_name,
            message,
            detail,
            approval,
            since: tracked.since,
        })
    }
}

/// What each source of a terminal says, the one that speaks for the terminal first.
fn reports(input: &TerminalInput) -> Vec<(Origin, CardState)> {
    let native = input.native.as_ref().and_then(|native| {
        let state = native_state(&native.status)?;
        let has_card = match (&native.restored, state) {
            (Some(restored), CardState::Finished) => restored.is_selected,
            (Some(_), CardState::Failed) => false,
            (Some(_), CardState::Blocked | CardState::Working) | (None, _) => true,
        };
        has_card.then_some((Origin::Native(native.conversation_id), state))
    });
    let (native_finished, native_ongoing) = match native {
        Some((origin, CardState::Finished)) => (Some((origin, CardState::Finished)), None),
        ongoing => (None, ongoing),
    };
    let cli = input.cli.map(|cli| {
        if cli.is_plugin_backed {
            (Origin::CliPlugin, cli_state(cli.status))
        } else {
            (Origin::CliCommand, CardState::Working)
        }
    });
    let (cli_plugin, cli_command) = match cli {
        Some((Origin::CliPlugin, _)) => (cli, None),
        Some((Origin::Native(_) | Origin::Program | Origin::CliCommand, _)) | None => (None, cli),
    };
    let program = input
        .program
        .and_then(|record| Some((Origin::Program, program_state(record.state)?)));

    [
        native_ongoing,
        cli_plugin,
        program,
        cli_command,
        native_finished,
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn native_state(status: &ConversationStatus) -> Option<CardState> {
    match status {
        ConversationStatus::InProgress | ConversationStatus::TransientError => {
            Some(CardState::Working)
        }
        ConversationStatus::Blocked { .. } => Some(CardState::Blocked),
        ConversationStatus::Error => Some(CardState::Failed),
        ConversationStatus::Success => Some(CardState::Finished),
        ConversationStatus::Cancelled => None,
    }
}

fn cli_state(status: &CLIAgentSessionStatus) -> CardState {
    match status {
        CLIAgentSessionStatus::InProgress => CardState::Working,
        CLIAgentSessionStatus::Success => CardState::Finished,
        CLIAgentSessionStatus::Failed { .. } => CardState::Failed,
        CLIAgentSessionStatus::Blocked { .. } => CardState::Blocked,
    }
}

fn program_state(state: ProgramState) -> Option<CardState> {
    match state {
        ProgramState::Idle => None,
        ProgramState::Working => Some(CardState::Working),
        ProgramState::Done => Some(CardState::Finished),
        ProgramState::Blocked => Some(CardState::Blocked),
        ProgramState::Error => Some(CardState::Failed),
    }
}

struct CardText {
    source: CardSource,
    source_name: String,
    title: Option<String>,
    message: Option<String>,
    detail: Option<String>,
    approval: Option<PendingApproval>,
}

fn native_text(native: &NativeInput, state: CardState) -> CardText {
    let pending_action = match state {
        CardState::Blocked => native.pending_action.as_ref(),
        CardState::Failed | CardState::Working | CardState::Finished => None,
    };
    let outcome = native.outcome.as_deref().and_then(describe::first_line);
    let message = match state {
        CardState::Blocked => Some(match pending_action {
            Some(action) => action.description.message.clone(),
            None => "Needs your confirmation to continue".to_owned(),
        }),
        CardState::Failed => Some(outcome.unwrap_or_else(|| "Something went wrong".to_owned())),
        CardState::Finished => outcome,
        CardState::Working => native
            .status
            .is_transient_error()
            .then(|| "Reconnecting…".to_owned()),
    };
    CardText {
        source: CardSource::NativeAgent {
            conversation_id: native.conversation_id,
        },
        source_name: NATIVE_AGENT_NAME.to_owned(),
        title: native.title.as_deref().and_then(describe::one_line),
        message,
        detail: pending_action.and_then(|action| action.description.detail.clone()),
        approval: pending_action.map(|action| PendingApproval {
            conversation_id: native.conversation_id,
            action_id: action.id.clone(),
            can_approve: action.description.is_complete,
        }),
    }
}

fn cli_plugin_text(cli: CliInput) -> CardText {
    let context = cli.context;
    let (message, detail) = match cli.status {
        CLIAgentSessionStatus::InProgress => (None, None),
        CLIAgentSessionStatus::Success => (
            context.response.as_deref().and_then(describe::first_line),
            None,
        ),
        CLIAgentSessionStatus::Failed {
            error_type,
            message,
        } => (
            message
                .as_deref()
                .and_then(describe::first_line)
                .or_else(|| error_type.as_deref().and_then(describe::first_line))
                .or_else(|| Some("Something went wrong".to_owned())),
            None,
        ),
        CLIAgentSessionStatus::Blocked { message } => (
            message
                .as_deref()
                .and_then(describe::one_line)
                .or_else(|| {
                    let tool = describe::one_line(context.tool_name.as_deref()?)?;
                    Some(format!("Wants to use {tool}"))
                })
                .or_else(|| Some("Waiting for input".to_owned())),
            context
                .tool_input_preview
                .as_deref()
                .and_then(describe::preview),
        ),
    };
    CardText {
        message,
        detail,
        ..cli_command_text(cli)
    }
}

fn cli_command_text(cli: CliInput) -> CardText {
    let title = [
        cli.context.latest_user_prompt(),
        // While the agent waits, the summary is the request itself, which the message shows.
        match cli.status {
            CLIAgentSessionStatus::Blocked { .. } => None,
            CLIAgentSessionStatus::InProgress
            | CLIAgentSessionStatus::Success
            | CLIAgentSessionStatus::Failed { .. } => cli.context.title_like_text(),
        },
        cli.context.project.clone(),
    ]
    .into_iter()
    .flatten()
    .find_map(|title| describe::one_line(&title));
    CardText {
        source: CardSource::CliAgent { agent: cli.agent },
        source_name: cli.agent.display_name().to_owned(),
        title,
        message: Some("Running".to_owned()),
        detail: None,
        approval: None,
    }
}

/// `cli` is the agent running in the same terminal, which is then the program reporting.
fn program_text(record: &ProgramStatusRecord, cli: Option<CliInput>) -> CardText {
    let app = record.app.as_deref().and_then(describe::one_line);
    let (source, source_name) = match cli {
        Some(cli) => (
            CardSource::CliAgent { agent: cli.agent },
            cli.agent.display_name().to_owned(),
        ),
        None => (
            CardSource::Program,
            app.unwrap_or_else(|| "Program".to_owned()),
        ),
    };
    let fallback = match record.state {
        ProgramState::Blocked => Some(match record.kind {
            Some(BlockedKind::Permission) => "Waiting for permission",
            Some(BlockedKind::Question) => "Waiting for an answer",
            Some(BlockedKind::Auth) => "Waiting for sign-in",
            None => "Waiting for input",
        }),
        ProgramState::Error => Some("Something went wrong"),
        ProgramState::Idle | ProgramState::Working | ProgramState::Done => None,
    };
    CardText {
        source,
        source_name,
        title: record.title.as_deref().and_then(describe::one_line),
        message: record
            .message
            .as_deref()
            .and_then(describe::one_line)
            .or_else(|| fallback.map(str::to_owned)),
        detail: None,
        approval: None,
    }
}

fn sort_cards(cards: &mut [Card]) {
    cards.sort_by_key(|card| {
        let (column, oldest_first, newest_first) = match card.state {
            CardState::Blocked => (0, Some(card.since), None),
            CardState::Failed => (1, Some(card.since), None),
            CardState::Working => (2, Some(card.since), None),
            CardState::Finished => (3, None, Some(Reverse(card.since))),
        };
        (column, oldest_first, newest_first, card.terminal_view_id)
    });
}

pub(super) fn needs_you_count(cards: &[Card]) -> usize {
    cards
        .iter()
        .filter(|card| match card.state {
            CardState::Blocked | CardState::Failed => true,
            CardState::Working | CardState::Finished => false,
        })
        .count()
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
