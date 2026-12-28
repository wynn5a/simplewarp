//! Mission Control: one page listing what the agents in every window are doing.

mod button;
mod card;
mod card_view;
mod describe;
mod merge;
mod view;

use std::collections::HashSet;
use std::path::Path;

pub(crate) use button::render_mission_control_button;
pub use card::{Card, CardSource, CardState, PendingApproval};
use chrono::Local;
use instant::Instant;
pub use view::{MissionControlView, init};
use warpui::windowing::WindowManager;
use warpui::{
    AppContext, Entity, EntityId, ModelContext, ModelHandle, SingletonEntity, ViewHandle, WindowId,
};

use self::merge::{
    CliInput, ConversationCandidate, NativeInput, Origin, PendingAction, RestoredStatus,
    TerminalInput, Tracker,
};
use crate::ai::active_agent_views_model::ActiveAgentViewsModel;
use crate::ai::agent::conversation::{AIConversation, AIConversationId, ConversationStatus};
use crate::ai::agent::{
    AIAgentAction, AIAgentActionType, AIAgentOutputStatus, AIAgentTextSection,
    FinishedAIAgentOutput,
};
use crate::ai::blocklist::{
    BlocklistAIHistoryEvent, BlocklistAIHistoryModel, ConversationStatusUpdate,
};
use crate::ai::mcp::TemplatableMCPServerManager;
use crate::terminal::TerminalView;
use crate::terminal::cli_agent_sessions::{
    CLIAgentSessionStatus, CLIAgentSessionsModel, CLIAgentSessionsModelEvent,
};
use crate::terminal::program_status::{ProgramStatusModel, ProgramStatusModelEvent};
use crate::terminal::view::blocklist_filter;
use crate::workspace::WorkspaceRegistry;

pub enum MissionControlEvent {
    Changed,
}

/// Emits an event to run a rebuild after the current update. Events are delivered once no view is
/// being updated, and only then can the rebuild read every view.
struct RebuildSignal;

impl Entity for RebuildSignal {
    type Event = ();
}

/// Merges the status of native agents, CLI agents and OSC 7501 programs into one card per
/// terminal.
pub struct MissionControlModel {
    cards: Vec<Card>,
    tracker: Tracker,
    /// Conversations whose current status was restored rather than reached while the app ran.
    restored_conversations: HashSet<AIConversationId>,
    rebuild_signal: ModelHandle<RebuildSignal>,
    is_rebuild_pending: bool,
}

impl Entity for MissionControlModel {
    type Event = MissionControlEvent;
}

impl SingletonEntity for MissionControlModel {}

impl MissionControlModel {
    pub fn new(ctx: &mut ModelContext<Self>) -> Self {
        ctx.subscribe_to_model(
            &BlocklistAIHistoryModel::handle(ctx),
            |me, _, event, ctx| {
                me.handle_history_event(event, ctx);
            },
        );
        ctx.subscribe_to_model(&CLIAgentSessionsModel::handle(ctx), |me, _, event, ctx| {
            me.handle_cli_agent_event(event, ctx);
        });
        ctx.subscribe_to_model(&ProgramStatusModel::handle(ctx), |me, _, event, ctx| {
            let ProgramStatusModelEvent::Changed { .. } = event;
            me.refresh(ctx);
        });
        // Notifies when a terminal opens, closes or gains focus, and emits when one enters or leaves
        // a conversation.
        ctx.observe(&ActiveAgentViewsModel::handle(ctx), |me, _, ctx| {
            me.refresh(ctx);
        });
        ctx.subscribe_to_model(&ActiveAgentViewsModel::handle(ctx), |me, _, _, ctx| {
            me.refresh(ctx);
        });
        ctx.subscribe_to_model(&WindowManager::handle(ctx), |me, _, _, ctx| {
            me.refresh(ctx);
        });

        let rebuild_signal = ctx.add_model(|_| RebuildSignal);
        ctx.subscribe_to_model(&rebuild_signal, |me, _, _, ctx| me.rebuild(ctx));

        Self {
            cards: Vec::new(),
            tracker: Tracker::default(),
            restored_conversations: HashSet::new(),
            rebuild_signal,
            is_rebuild_pending: false,
        }
    }

    /// Every card, in display order within its state.
    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// How many terminals are waiting for the user or have failed.
    pub fn needs_you_count(&self) -> usize {
        merge::needs_you_count(&self.cards)
    }

    /// Hides a finished card until the terminal finishes something else.
    pub fn dismiss_finished(&mut self, terminal_view_id: EntityId, ctx: &mut ModelContext<Self>) {
        self.dismiss(terminal_view_id, CardState::Finished, ctx);
    }

    /// Hides a failed card until the terminal fails again: the user has carried on in it.
    pub fn dismiss_failed(&mut self, terminal_view_id: EntityId, ctx: &mut ModelContext<Self>) {
        self.dismiss(terminal_view_id, CardState::Failed, ctx);
    }

    /// Rebuilds the cards after the current update. Safe to call while a view is being updated,
    /// and cheap to call repeatedly.
    pub fn refresh(&mut self, ctx: &mut ModelContext<Self>) {
        if !self.is_rebuild_pending {
            self.is_rebuild_pending = true;
            self.rebuild_signal.update(ctx, |_, ctx| ctx.emit(()));
        }
    }

    fn dismiss(
        &mut self,
        terminal_view_id: EntityId,
        state: CardState,
        ctx: &mut ModelContext<Self>,
    ) {
        if self
            .cards
            .iter()
            .any(|card| card.terminal_view_id == terminal_view_id && card.state == state)
        {
            self.tracker.acknowledge(terminal_view_id, state);
            self.cards
                .retain(|card| card.terminal_view_id != terminal_view_id);
            ctx.emit(MissionControlEvent::Changed);
            self.refresh(ctx);
        }
    }

    fn handle_history_event(
        &mut self,
        event: &BlocklistAIHistoryEvent,
        ctx: &mut ModelContext<Self>,
    ) {
        match event {
            BlocklistAIHistoryEvent::UpdatedConversationStatus {
                conversation_id,
                terminal_view_id,
                update,
                new_status,
            } => {
                match update {
                    ConversationStatusUpdate::Restored => {
                        self.restored_conversations.insert(*conversation_id);
                    }
                    ConversationStatusUpdate::Changed { .. } => {
                        self.restored_conversations.remove(conversation_id);
                    }
                }
                match new_status {
                    ConversationStatus::InProgress | ConversationStatus::TransientError => self
                        .tracker
                        .note_running(*terminal_view_id, Origin::Native(*conversation_id)),
                    ConversationStatus::Success
                    | ConversationStatus::Error
                    | ConversationStatus::Cancelled
                    | ConversationStatus::Blocked { .. } => {}
                }
                self.refresh(ctx);
            }
            BlocklistAIHistoryEvent::RemoveConversation {
                conversation_id, ..
            }
            | BlocklistAIHistoryEvent::DeletedConversation {
                conversation_id, ..
            } => {
                self.restored_conversations.remove(conversation_id);
                self.refresh(ctx);
            }
            BlocklistAIHistoryEvent::StartedNewConversation { .. }
            | BlocklistAIHistoryEvent::AppendedExchange { .. }
            | BlocklistAIHistoryEvent::ReassignedExchange { .. }
            | BlocklistAIHistoryEvent::SetActiveConversation { .. }
            | BlocklistAIHistoryEvent::ClearedActiveConversation { .. }
            | BlocklistAIHistoryEvent::ClearedConversationsForTerminalView { .. }
            | BlocklistAIHistoryEvent::SplitConversation { .. }
            | BlocklistAIHistoryEvent::RestoredConversations { .. }
            | BlocklistAIHistoryEvent::UpdatedConversationTitle { .. }
            | BlocklistAIHistoryEvent::ConversationTransferredBetweenTerminalViews { .. } => {
                self.refresh(ctx);
            }
            // Nothing on a card depends on these, and streaming updates arrive many times a second.
            BlocklistAIHistoryEvent::UpdatedStreamingExchange { .. }
            | BlocklistAIHistoryEvent::CreatedSubtask { .. }
            | BlocklistAIHistoryEvent::UpgradedTask { .. }
            | BlocklistAIHistoryEvent::UpdatedAutoexecuteOverride { .. }
            | BlocklistAIHistoryEvent::UpdatedConversationArtifacts { .. }
            | BlocklistAIHistoryEvent::ConversationServerTokenAssigned { .. } => {}
        }
    }

    fn handle_cli_agent_event(
        &mut self,
        event: &CLIAgentSessionsModelEvent,
        ctx: &mut ModelContext<Self>,
    ) {
        match event {
            CLIAgentSessionsModelEvent::Started { terminal_view_id } => {
                self.tracker
                    .note_running(*terminal_view_id, Origin::CliPlugin);
                // Starting another agent is carrying on after a failure.
                self.tracker
                    .acknowledge(*terminal_view_id, CardState::Failed);
            }
            CLIAgentSessionsModelEvent::StatusChanged {
                terminal_view_id,
                status,
                ..
            } => match status {
                CLIAgentSessionStatus::InProgress => self
                    .tracker
                    .note_running(*terminal_view_id, Origin::CliPlugin),
                CLIAgentSessionStatus::Success
                | CLIAgentSessionStatus::Failed { .. }
                | CLIAgentSessionStatus::Blocked { .. } => {}
            },
            CLIAgentSessionsModelEvent::Ended { .. }
            | CLIAgentSessionsModelEvent::SessionUpdated { .. } => {}
        }
        self.refresh(ctx);
    }

    fn rebuild(&mut self, ctx: &mut ModelContext<Self>) {
        self.is_rebuild_pending = false;
        let inputs = live_terminals(ctx)
            .into_iter()
            .filter_map(|(window_id, terminal)| self.terminal_input(window_id, &terminal, ctx))
            .collect::<Vec<_>>();
        let cards = self.tracker.merge(&inputs, Instant::now());
        if cards != self.cards {
            self.cards = cards;
            ctx.emit(MissionControlEvent::Changed);
        }
    }

    fn terminal_input<'a>(
        &self,
        window_id: WindowId,
        terminal: &ViewHandle<TerminalView>,
        app: &'a AppContext,
    ) -> Option<TerminalInput<'a>> {
        let terminal_view_id = terminal.id();
        let view = terminal.try_as_ref(app)?;
        let cli = CLIAgentSessionsModel::as_ref(app)
            .session(terminal_view_id)
            .map(|session| CliInput {
                agent: session.agent,
                is_plugin_backed: session.supports_rich_status(),
                status: &session.status,
                context: &session.session_context,
            });
        Some(TerminalInput {
            terminal_view_id,
            window_id,
            directory: view
                .pwd()
                .and_then(|pwd| Some(Path::new(&pwd).file_name()?.to_string_lossy().into_owned())),
            native: self.native_input(view, terminal_view_id, app),
            cli,
            program: ProgramStatusModel::as_ref(app).self_reported_status(terminal_view_id),
        })
    }

    fn native_input(
        &self,
        view: &TerminalView,
        terminal_view_id: EntityId,
        app: &AppContext,
    ) -> Option<NativeInput> {
        let history = BlocklistAIHistoryModel::as_ref(app);
        if history.is_terminal_view_conversation_transcript_viewer(terminal_view_id) {
            return None;
        }
        let active_conversation_id = history
            .active_conversation(terminal_view_id)
            .map(AIConversation::id);
        let conversation_id = merge::representative_conversation(
            history
                .all_live_conversations_for_terminal_view(terminal_view_id)
                .filter(|conversation| {
                    !conversation.should_exclude_from_navigation()
                        && blocklist_filter::conversation_would_render_in_blocklist(conversation)
                })
                .map(|conversation| ConversationCandidate {
                    conversation_id: conversation.id(),
                    status: conversation.status(),
                    is_active: active_conversation_id == Some(conversation.id()),
                }),
        )?;
        let conversation = history.conversation(&conversation_id)?;
        let status = conversation.status().clone();
        let outcome = match &status {
            ConversationStatus::Success => last_reply(conversation),
            ConversationStatus::Error => error_message(conversation),
            ConversationStatus::InProgress
            | ConversationStatus::TransientError
            | ConversationStatus::Cancelled
            | ConversationStatus::Blocked { .. } => None,
        };
        let pending_action = if status.is_blocked() {
            view.blocked_agent_action(conversation_id, app)
                .map(|action| PendingAction {
                    id: action.id.clone(),
                    description: describe::describe_action(
                        &action.action,
                        mcp_server_name(action, app).as_deref(),
                    ),
                })
        } else {
            None
        };
        Some(NativeInput {
            conversation_id,
            status,
            restored: self
                .restored_conversations
                .contains(&conversation_id)
                .then(|| RestoredStatus {
                    since: last_modified(conversation),
                    is_selected: view.is_conversation_selected(conversation_id, app),
                }),
            title: conversation
                .latest_user_query()
                .or_else(|| conversation.title()),
            outcome,
            pending_action,
        })
    }
}

fn live_terminals(app: &AppContext) -> Vec<(WindowId, ViewHandle<TerminalView>)> {
    WorkspaceRegistry::as_ref(app)
        .all_workspaces(app)
        .into_iter()
        .filter_map(|(window_id, workspace)| Some((window_id, workspace.try_as_ref(app)?)))
        .flat_map(|(window_id, workspace)| {
            workspace
                .tab_views()
                .filter_map(|pane_group| pane_group.try_as_ref(app))
                .flat_map(|pane_group| pane_group.terminal_views(app))
                .map(move |terminal| (window_id, terminal))
        })
        .collect()
}

fn last_modified(conversation: &AIConversation) -> Instant {
    let now = Instant::now();
    conversation
        .last_modified_at()
        .and_then(|at| (Local::now() - at).to_std().ok())
        .and_then(|age| now.checked_sub(age))
        .unwrap_or(now)
}

fn last_reply(conversation: &AIConversation) -> Option<String> {
    let exchange = conversation.latest_visible_exchange()?;
    match &exchange.output_status {
        AIAgentOutputStatus::Finished {
            finished_output: FinishedAIAgentOutput::Success { output },
        } => output
            .get()
            .text_from_agent_output()
            .last()?
            .sections
            .iter()
            .find_map(|section| match section {
                AIAgentTextSection::PlainText { text } => {
                    (!text.text().trim().is_empty()).then(|| text.text().to_owned())
                }
                AIAgentTextSection::Code { .. }
                | AIAgentTextSection::Table { .. }
                | AIAgentTextSection::Image { .. }
                | AIAgentTextSection::MermaidDiagram { .. } => None,
            }),
        AIAgentOutputStatus::Finished {
            finished_output:
                FinishedAIAgentOutput::Cancelled { .. } | FinishedAIAgentOutput::Error { .. },
        }
        | AIAgentOutputStatus::Streaming { .. } => None,
    }
}

fn error_message(conversation: &AIConversation) -> Option<String> {
    if let Some(error) = conversation.status_error() {
        return Some(error.to_string());
    }
    match &conversation.latest_visible_exchange()?.output_status {
        AIAgentOutputStatus::Finished {
            finished_output: FinishedAIAgentOutput::Error { error, .. },
        } => Some(error.to_string()),
        AIAgentOutputStatus::Finished {
            finished_output:
                FinishedAIAgentOutput::Cancelled { .. } | FinishedAIAgentOutput::Success { .. },
        }
        | AIAgentOutputStatus::Streaming { .. } => None,
    }
}

fn mcp_server_name(action: &AIAgentAction, app: &AppContext) -> Option<String> {
    let AIAgentActionType::CallMCPTool {
        server_id: Some(server_id),
        ..
    } = &action.action
    else {
        return None;
    };
    describe::one_line(&TemplatableMCPServerManager::get_mcp_name(server_id, app)?)
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
