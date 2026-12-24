use instant::Instant;
use warpui::{EntityId, WindowId};

use crate::ai::agent::AIAgentActionId;
use crate::ai::agent::conversation::AIConversationId;
use crate::terminal::CLIAgent;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardState {
    Blocked,
    Failed,
    Working,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardSource {
    NativeAgent { conversation_id: AIConversationId },
    CliAgent { agent: CLIAgent },
    Program,
}

/// The action a card offers to approve or deny. The id is checked again before anything runs, so
/// that a click never approves an action that has replaced the one on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    pub conversation_id: AIConversationId,
    pub action_id: AIAgentActionId,
    /// False when the card cannot show everything the user would be approving.
    pub can_approve: bool,
}

/// One terminal's entry in Mission Control.
#[derive(Clone, PartialEq, Eq)]
pub struct Card {
    pub terminal_view_id: EntityId,
    pub window_id: WindowId,
    pub source: CardSource,
    pub state: CardState,
    pub title: String,
    /// Who is working, such as `Claude Code`.
    pub source_name: String,
    pub message: Option<String>,
    /// Monospace text: the command to run or the files to edit.
    pub detail: Option<String>,
    pub approval: Option<PendingApproval>,
    /// When the terminal entered `state`.
    pub since: Instant,
}
