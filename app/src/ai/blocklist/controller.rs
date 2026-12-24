//! This module contains core business logic for Agent Mode, primarily sending input to an AI
//! model and receiving output.
//!
//! The `BlocklistAIController` orchestrates state updates and service calls to power the
//! Agent Mode UI.
mod compaction;
pub mod input_context;
mod pending_response_streams;
pub mod response_stream;
mod slash_command;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use agent_harness::steering;
use ai::skills::{ParsedSkill, SkillPathOrigin, SkillReference};
use anyhow::anyhow;
use chrono::{DateTime, Local};
use compaction::{Continuation, StreamOutcome};
use input_context::{input_context_for_request, parse_context_attachments};
use itertools::Itertools;
use parking_lot::FairMutex;
use pending_response_streams::PendingResponseStreams;
pub use slash_command::*;
use warp_core::assertions::safe_assert;
use warp_errors::report_error;
use warp_multi_agent_api::{Task, ToolType, message};
use warpui::r#async::SpawnedFutureHandle;
use warpui::{AppContext, Entity, EntityId, ModelContext, ModelHandle, SingletonEntity};

use self::response_stream::{ResponseStream, ResponseStreamEvent, RetryNotice};
use super::action_model::{BlocklistAIActionEvent, BlocklistAIActionModel};
use super::context_model::{BlocklistAIContextModel, PendingAttachment, PendingFile};
use super::conversation_selection::{ConversationSelectionEvent, ConversationSelectionHandle};
use super::history_model::BlocklistAIHistoryModel;
use super::queued_query::{QueuedQuery, QueuedQueryId, QueuedQueryModel};
use super::{BlocklistAIInputModel, ResponseStreamId};
use crate::ai::agent::api::{self, ServerConversationToken};
use crate::ai::agent::conversation::{AIConversation, AIConversationId, ConversationStatus};
use crate::ai::agent::task::TaskId;
use crate::ai::agent::{
    AIAgentActionResult, AIAgentAttachment, AIAgentContext, AIAgentExchangeId, AIAgentInput,
    AIAgentOutputStatus, CancellationOutcome, CancellationReason, EntrypointType,
    FinishedAIAgentOutput, RenderableAIError, RequestMetadata, RunningCommand,
    TransientNetworkErrorKind, UserQueryMode, extract_user_query_mode,
};
use crate::ai::llms::{LLMId, LLMPreferences};
use crate::ai::skills::{ActiveSkillLookupError, SkillManager};
use crate::global_resource_handles::GlobalResourceHandlesProvider;
use crate::network::NetworkStatus;
use crate::persistence::ModelEvent;
use crate::terminal::ShellLaunchData;
use crate::terminal::model::block::{CURSOR_MARKER, formatted_terminal_contents_for_input};
use crate::terminal::model::session::SessionType;
use crate::terminal::model::session::active_session::ActiveSession;
use crate::terminal::model::terminal_model::TerminalModel;

#[derive(Debug, Clone)]
pub struct SessionContext {
    session_type: Option<SessionType>,
    shell: Option<ShellLaunchData>,
    current_working_directory: Option<String>,
}

impl SessionContext {
    pub fn from_session(session: &ActiveSession, app: &AppContext) -> Self {
        SessionContext {
            session_type: session.session_type(app),
            shell: session.shell_launch_data(app),
            current_working_directory: session.current_working_directory().cloned(),
        }
    }

    pub fn session_type(&self) -> &Option<SessionType> {
        &self.session_type
    }

    pub fn shell(&self) -> &Option<ShellLaunchData> {
        &self.shell
    }

    pub fn current_working_directory(&self) -> &Option<String> {
        &self.current_working_directory
    }

    /// Returns `true` if this is a remote session.
    pub fn is_remote(&self) -> bool {
        matches!(self.session_type, Some(SessionType::WarpifiedRemote))
    }

    pub fn skill_path_origin(&self) -> SkillPathOrigin {
        match &self.session_type {
            Some(SessionType::WarpifiedRemote) => SkillPathOrigin::Unavailable,
            Some(SessionType::Local) | None => SkillPathOrigin::Local,
        }
    }

    #[cfg(test)]
    pub fn new_for_test() -> Self {
        SessionContext {
            session_type: None,
            shell: None,
            current_working_directory: None,
        }
    }
}

pub enum BlocklistAIControllerEvent {
    /// Emitted when a request is sent to the AI agent API.
    SentRequest {
        contains_user_query: bool,
        /// True when this request is the first send of a previously queued prompt (e.g.
        /// via `/queue` or the auto-queue toggle) rather than a direct user submission.
        /// Subscribers that perform user-submission side effects (e.g. clearing the input
        /// buffer) should skip those effects when this is true — the user may have typed
        /// new input while the agent was busy and we don't want to wipe it.
        is_queued_prompt: bool,
    },

    /// Emitted when an AI output response is fully received, particularly relevant when output is
    /// being streamed.
    FinishedReceivingOutput { conversation_id: AIConversationId },

    /// A request of the conversation started or stopped waiting to be retried. See
    /// [`BlocklistAIController::pending_retry`].
    RetryStatusChanged { conversation_id: AIConversationId },
}

#[derive(Debug)]
pub struct RequestInput {
    pub conversation_id: AIConversationId,
    pub input_messages: HashMap<TaskId, Vec<AIAgentInput>>,
    pub working_directory: Option<String>,
    pub model_id: LLMId,
    pub coding_model_id: LLMId,
    pub cli_agent_model_id: LLMId,
    pub request_start_ts: DateTime<Local>,
    pub supported_tools_override: Option<Vec<ToolType>>,
}

impl RequestInput {
    fn for_task(
        inputs: Vec<AIAgentInput>,
        task_id: TaskId,
        active_session: &ModelHandle<ActiveSession>,
        conversation_id: AIConversationId,
        terminal_view_id: EntityId,
        app: &AppContext,
    ) -> Self {
        let mut me =
            Self::new_with_common_fields(conversation_id, active_session, terminal_view_id, app);
        me.input_messages.insert(task_id, inputs);
        me
    }

    fn for_actions_results(
        action_results: Vec<AIAgentActionResult>,
        context: Arc<[AIAgentContext]>,
        active_session: &ModelHandle<ActiveSession>,
        conversation_id: AIConversationId,
        terminal_view_id: EntityId,
        app: &AppContext,
    ) -> Self {
        let mut me =
            Self::new_with_common_fields(conversation_id, active_session, terminal_view_id, app);
        for result in action_results.into_iter() {
            me.input_messages
                .entry(result.task_id.clone())
                .or_default()
                .push(AIAgentInput::ActionResult {
                    result,
                    context: context.clone(),
                });
        }
        me
    }

    pub fn all_inputs(&self) -> impl Iterator<Item = &AIAgentInput> {
        self.input_messages.values().flatten()
    }

    fn new_with_common_fields(
        conversation_id: AIConversationId,
        active_session: &ModelHandle<ActiveSession>,
        terminal_view_id: EntityId,
        app: &AppContext,
    ) -> Self {
        let llm_prefs = LLMPreferences::as_ref(app);
        let model_id = llm_prefs
            .get_active_base_model(app, Some(terminal_view_id))
            .id
            .clone();
        let coding_model_id = llm_prefs
            .get_active_coding_model(app, Some(terminal_view_id))
            .id
            .clone();
        let cli_agent_model_id = llm_prefs
            .get_active_cli_agent_model(app, Some(terminal_view_id))
            .id
            .clone();
        let working_directory = active_session
            .as_ref(app)
            .current_working_directory()
            .cloned();

        Self {
            conversation_id,
            input_messages: Default::default(),
            working_directory,
            model_id,
            coding_model_id,
            cli_agent_model_id,
            request_start_ts: Local::now(),
            supported_tools_override: None,
        }
    }
}

/// Controller for Blocklist AI.
///
/// This is responsible for managing and updating blocklist AI state for a single terminal view.
pub struct BlocklistAIController {
    active_session: ModelHandle<ActiveSession>,
    input_model: ModelHandle<BlocklistAIInputModel>,
    context_model: ModelHandle<BlocklistAIContextModel>,
    action_model: ModelHandle<BlocklistAIActionModel>,
    terminal_model: Arc<FairMutex<TerminalModel>>,

    in_flight_response_streams: PendingResponseStreams,

    /// The ID of the terminal view this controller is associated with.
    terminal_view_id: EntityId,

    /// Pending auto-resume tasks that are waiting for network connectivity.
    /// These should be cancelled when a new request is sent for the same conversation.
    pending_auto_resume_handles: HashMap<AIConversationId, SpawnedFutureHandle>,

    /// Summary streams in flight, with what to send when each one ends.
    compactions: HashMap<ResponseStreamId, Continuation>,

    /// Streams that overflowed the context window, compacted once they end.
    compact_after_overflow: HashSet<ResponseStreamId>,

    /// Resumes sent after an overflow was compacted. Another overflow on one is an error.
    overflow_retries: HashSet<ResponseStreamId>,

    /// The automatic retry each conversation's in-flight request is making, if any.
    pending_retries: HashMap<AIConversationId, RetryNotice>,
}

enum InputQueryType {
    /// The user submitted query from the input. This may map to [`AIAgentInput::UserQuery`] but may
    /// map to other `AIAgentInput` types depending on various factors.
    UserSubmittedQueryFromInput {
        query: String,
        running_command: Option<RunningCommand>,
    },
    /// A custom [`AIInputType`].
    AIInputType { ai_input: AIAgentInput },
}

enum WhichTask {
    NewConversation,
    Task {
        conversation_id: AIConversationId,
        task_id: TaskId,
    },
}

struct InputQuery {
    which_task: WhichTask,
    input_query: InputQueryType,
    /// Additional referenced attachments to include in the query
    /// (e.g. file path references from shared session file uploads).
    additional_attachments: HashMap<String, AIAgentAttachment>,
    /// When `Some`, this submission is a fired queued-prompt row; the send path resolves the
    /// row's stored attachments by this id instead of the live input staging.
    queued_query_id: Option<QueuedQueryId>,
}

impl InputQuery {
    fn query(&self) -> String {
        match &self.input_query {
            InputQueryType::UserSubmittedQueryFromInput { query, .. } => query.clone(),
            InputQueryType::AIInputType { ai_input } => {
                ai_input.display_query().unwrap_or_default()
            }
        }
    }
}

impl BlocklistAIController {
    /// Returns the bundled-skill catalog origin for this controller's active session.
    pub fn skill_path_origin(&self, ctx: &AppContext) -> SkillPathOrigin {
        SessionContext::from_session(self.active_session.as_ref(ctx), ctx).skill_path_origin()
    }

    /// Creates a controller for a terminal view.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        input_model: ModelHandle<BlocklistAIInputModel>,
        context_model: ModelHandle<BlocklistAIContextModel>,
        conversation_selection: ConversationSelectionHandle,
        action_model: ModelHandle<BlocklistAIActionModel>,
        active_session: ModelHandle<ActiveSession>,
        terminal_model: Arc<FairMutex<TerminalModel>>,
        terminal_view_id: EntityId,
        ctx: &mut ModelContext<Self>,
    ) -> Self {
        ctx.subscribe_to_model(&action_model, move |me, _, event, ctx| {
            let BlocklistAIActionEvent::FinishedAction {
                conversation_id,
                cancellation_reason,
                ..
            } = event
            else {
                return;
            };
            // `FinalizedExternally` (e.g. shell exit) means the conversation status and message
            // is set elsewhere through a dedicated path, so we must not trigger a follow-up or update conversation status here.
            let cancellation_outcome =
                cancellation_reason.map(|reason| reason.conversation_outcome());
            if matches!(
                cancellation_outcome,
                Some(CancellationOutcome::FinalizedExternally)
            ) {
                return;
            }
            let action_model = me.action_model.as_ref(ctx);
            if action_model.has_unfinished_actions_for_conversation(*conversation_id) {
                return;
            }

            let history_model = BlocklistAIHistoryModel::handle(ctx);
            let Some(finished_action_results) =
                action_model.get_finished_action_results(*conversation_id)
            else {
                return;
            };
            // A `Succeeded` cancellation (e.g. an optimistic long-running-command
            // completion or a revert) is itself the terminal result, so it neither
            // triggers a follow-up nor counts as a cancellation.
            let treat_as_success =
                matches!(cancellation_outcome, Some(CancellationOutcome::Succeeded));
            let should_trigger_follow_up_request = !treat_as_success
                && finished_action_results
                    .iter()
                    .any(|result| result.result.should_trigger_request_upon_completion());
            if !should_trigger_follow_up_request {
                if matches!(
                    cancellation_outcome,
                    Some(CancellationOutcome::KeepInProgress)
                ) {
                    return;
                }
                // We also check if there's an in-flight req, because it's possible that this
                // subscription callback was queued in response to auto-cancelling pending actions
                // in the process of constructing a request. In such cases, we don't want to update
                // conversation status to Cancelled/Success.
                if !me
                    .in_flight_response_streams
                    .has_active_stream_for_conversation(*conversation_id, ctx)
                {
                    // If the completed actions do not trigger a follow-up request, update conversation
                    // status based on the outcome of the actions.
                    //
                    // (It would otherwise remain `InProgress`, which would be correct, since we'd be
                    // immediately triggering a follow-up request).
                    //
                    // If the user follows up later, the status is updated to `InProgress` again.
                    let updated_conversation_status = if finished_action_results
                        .iter()
                        .all(|result| result.result.is_successful())
                        || treat_as_success
                    {
                        ConversationStatus::Success
                    } else {
                        // This is an imperfect heuristic that practically speaking should have no effect.
                        //
                        // If we actually need to differentiate between the state of a conversation
                        // where actions completed with mixed result statuses (e.g. a mix of
                        // cancelled, error, and success) _and_ we don't automatically send back action
                        // results to the agent, then it'd be worth considering adding a new status
                        // variant.
                        ConversationStatus::Cancelled
                    };
                    history_model.update(ctx, |history_model, ctx| {
                        history_model.update_conversation_status(
                            me.terminal_view_id,
                            *conversation_id,
                            updated_conversation_status,
                            ctx,
                        );
                    });
                }
                // Unlock any pending-LRC row so it isn't left locked if the action
                // completes without triggering a follow-up request.
                QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                    model.unlock_pending_lrc_rows(*conversation_id, ctx);
                });
                return;
            }
            me.send_follow_up_for_conversation(*conversation_id, ctx);
            // Unlock any query queued during the pre-snapshot window now that the
            // snapshot has been sent.
            QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                model.unlock_pending_lrc_rows(*conversation_id, ctx);
            });
        });

        ctx.subscribe_to_model(&conversation_selection, |me, _, event, ctx| {
            let ConversationSelectionEvent::Deactivated {
                conversation_id,
                final_exchange_count,
                is_exit_before_new_entrance,
            } = event
            else {
                return;
            };
            if *is_exit_before_new_entrance || *final_exchange_count == 0 {
                return;
            }
            let history = BlocklistAIHistoryModel::handle(ctx);
            let Some(conversation) = history.as_ref(ctx).conversation(conversation_id) else {
                return;
            };
            if conversation.status().is_in_progress() {
                me.cancel_conversation_progress(
                    *conversation_id,
                    CancellationReason::ManuallyCancelled,
                    ctx,
                );
            }
        });
        Self {
            input_model,
            context_model,
            action_model,
            active_session,
            terminal_model,
            in_flight_response_streams: PendingResponseStreams::new(),
            terminal_view_id,
            pending_auto_resume_handles: HashMap::new(),
            compactions: HashMap::new(),
            compact_after_overflow: HashSet::new(),
            overflow_retries: HashSet::new(),
            pending_retries: HashMap::new(),
        }
    }

    /// The automatic retry the conversation's in-flight request is waiting to make.
    pub fn pending_retry(&self, conversation_id: AIConversationId) -> Option<RetryNotice> {
        self.pending_retries.get(&conversation_id).copied()
    }

    fn set_pending_retry(
        &mut self,
        conversation_id: AIConversationId,
        notice: Option<RetryNotice>,
        ctx: &mut ModelContext<Self>,
    ) {
        let changed = match notice {
            Some(notice) => self.pending_retries.insert(conversation_id, notice) != Some(notice),
            None => self.pending_retries.remove(&conversation_id).is_some(),
        };
        if changed {
            ctx.emit(BlocklistAIControllerEvent::RetryStatusChanged { conversation_id });
        }
    }

    /// Internal method to send a query to the AI model. External callers should use either
    /// `send_user_query_in_conversation`, `send_user_in_conversation`, or
    /// `send_custom_ai_input_query` instead.
    ///
    /// When the request is sent, a `BlocklistAIEvent::SentRequest` event is emitted containing the
    /// query itself as well as a oneshot `Receiver` that can be `await`-ed to receive the response
    /// from the AI.
    fn send_query(
        &mut self,
        input_query: InputQuery,
        entrypoint_type: EntrypointType,
        is_queued_prompt: bool,
        ctx: &mut ModelContext<Self>,
    ) {
        let query = input_query.query().to_owned();
        let (conversation_id, task_id) = match input_query.which_task {
            WhichTask::NewConversation => {
                let conversation = self.start_new_conversation_for_request(ctx);
                (conversation.id(), conversation.get_root_task_id().clone())
            }
            WhichTask::Task {
                conversation_id,
                task_id,
            } => (conversation_id, task_id),
        };

        let ai_history_model = BlocklistAIHistoryModel::as_ref(ctx);
        let active_conversation_id = ai_history_model.active_conversation_id(self.terminal_view_id);
        let cancellation_reason = CancellationReason::FollowUpSubmitted {
            is_for_same_conversation: active_conversation_id
                .is_some_and(|id| id == conversation_id),
        };
        if let Some(active_conversation_id) = active_conversation_id {
            self.cancel_conversation_progress(active_conversation_id, cancellation_reason, ctx);
        }

        if let Some(slash_command_request) = SlashCommandRequest::from_query(query.as_str()) {
            // Only fired queued rows carry `queued_query_id`. For those rows, keep slash commands
            // (e.g. queued `/compact`) on the conversation they were queued on; direct slash
            // submissions still re-derive their target from the current UI selection.
            let conversation_id_override = input_query
                .queued_query_id
                .is_some()
                .then_some(conversation_id);
            slash_command_request.send_request(
                self,
                input_query.queued_query_id,
                conversation_id_override,
                ctx,
            );
            return;
        }

        let (query, user_query_mode) = extract_user_query_mode(query);

        let should_prepend_finished_action_results = matches!(
            input_query.input_query,
            InputQueryType::UserSubmittedQueryFromInput { .. }
        );

        let completed_action_results = self.action_model.update(ctx, |action_model, ctx| {
            action_model.cancel_all_pending_actions(
                conversation_id,
                Some(cancellation_reason),
                ctx,
            );
            action_model.drain_finished_action_results(conversation_id)
        });

        let context = input_context_for_request(
            false,
            self.context_model.as_ref(ctx),
            self.active_session.as_ref(ctx),
            Some(conversation_id),
            vec![],
            ctx,
        );
        let mut inputs = if should_prepend_finished_action_results {
            completed_action_results
                .into_iter()
                .map(|result| AIAgentInput::ActionResult {
                    result,
                    context: context.clone(),
                })
                .collect_vec()
        } else {
            // Custom AI inputs like CodeReview are encoded as top-level request
            // variants (`request::input::Type::CodeReview`, etc.), and `convert_input`
            // only emits those variants in the single-input path.
            //
            // Tool call results are encoded differently: they only exist inside
            // `request::input::Type::UserInputs` as `user_input::Input::ToolCallResult`.
            // There is no proto request shape that can represent both a top-level
            // CodeReview-style input and a ToolCallResult in the same request.
            //
            // So if we prepend an ActionResult here, `convert_input` has to fall back
            // to the multi-input `UserInputs` path, where CodeReview is ignored
            // entirely. The stale tool result is preserved, but the custom AI input
            // disappears from the request.
            vec![]
        };

        let additional_attachments = input_query.additional_attachments;
        let queued_query_id = input_query.queued_query_id;
        let ai_input = match input_query.input_query {
            InputQueryType::UserSubmittedQueryFromInput {
                running_command, ..
            } => {
                // Resolve the attachment set for this submission. The direct-send branch
                // preserves existing behavior: live input staging is still consumed by regular
                // submissions, but fired queued rows read from their row-owned attachment set.
                let prompt_attachments = match queued_query_id {
                    Some(query_id) => QueuedQueryModel::as_ref(ctx)
                        .attachments_for(conversation_id, query_id)
                        .to_vec(),
                    None => self
                        .context_model
                        .as_ref(ctx)
                        .pending_attachments()
                        .to_vec(),
                };

                input_for_query(
                    query,
                    &task_id,
                    conversation_id,
                    user_query_mode,
                    running_command,
                    additional_attachments,
                    prompt_attachments,
                    self.context_model.as_ref(ctx),
                    self.active_session.as_ref(ctx),
                    ctx,
                )
            }
            InputQueryType::AIInputType { ai_input } => ai_input,
        };
        inputs.push(ai_input);

        let send_result = self.send_request_input(
            RequestInput::for_task(
                inputs,
                task_id,
                &self.active_session,
                conversation_id,
                self.terminal_view_id,
                ctx,
            ),
            Some(RequestMetadata {
                is_autodetected_user_query: !self.input_model.as_ref(ctx).is_input_type_locked(),
                entrypoint: entrypoint_type,
                is_auto_resume_after_error: false,
            }),
            /*can_attempt_resume_on_error*/ true,
            is_queued_prompt,
            ctx,
        );

        if let Err(e) = &send_result {
            report_error!(e);
        }
    }

    pub fn send_user_query_in_new_conversation(
        &mut self,
        query: String,
        entrypoint_type: EntrypointType,
        ctx: &mut ModelContext<Self>,
    ) {
        self.send_user_query_in_new_conversation_internal(
            query,
            entrypoint_type,
            /*is_queued_prompt*/ false,
            /*queued_query_id*/ None,
            ctx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn send_user_query_in_new_conversation_internal(
        &mut self,
        query: String,
        entrypoint_type: EntrypointType,
        is_queued_prompt: bool,
        queued_query_id: Option<QueuedQueryId>,
        ctx: &mut ModelContext<Self>,
    ) {
        let running_command = {
            let terminal_model = self.terminal_model.lock();
            get_running_command(&terminal_model)
        };
        if let Some(running_command) = running_command {
            let conversation_id = self.start_new_conversation_for_request(ctx).id();
            let history_model = BlocklistAIHistoryModel::handle(ctx);
            let task_id = match history_model.update(ctx, |history_model, ctx| {
                history_model.create_cli_subagent_task_for_conversation(
                    running_command.block_id.clone(),
                    conversation_id,
                    self.terminal_view_id,
                    ctx,
                )
            }) {
                Ok(task_id) => task_id,
                Err(e) => {
                    report_error!(
                        anyhow::Error::new(e)
                            .context("Could not create CLI subagent task optimistically")
                    );
                    return;
                }
            };
            self.send_query(
                InputQuery {
                    which_task: WhichTask::Task {
                        conversation_id,
                        task_id,
                    },
                    input_query: InputQueryType::UserSubmittedQueryFromInput {
                        query,
                        running_command: Some(running_command),
                    },
                    additional_attachments: HashMap::new(),
                    queued_query_id,
                },
                entrypoint_type,
                is_queued_prompt,
                ctx,
            );
        } else {
            self.send_query(
                InputQuery {
                    which_task: WhichTask::NewConversation,
                    input_query: InputQueryType::UserSubmittedQueryFromInput {
                        query,
                        running_command: None,
                    },
                    additional_attachments: HashMap::new(),
                    queued_query_id,
                },
                entrypoint_type,
                is_queued_prompt,
                ctx,
            );
        }
    }

    /// Sends the given user query to the AI model, returning whether it
    /// reached the shared request dispatch path.
    pub fn send_user_query_in_conversation(
        &mut self,
        query: String,
        conversation_id: AIConversationId,
        ctx: &mut ModelContext<Self>,
    ) -> bool {
        self.send_user_query_in_conversation_internal(
            query,
            conversation_id,
            false, // skip_running_command_detection
            HashMap::new(),
            EntrypointType::UserInitiated,
            /*is_queued_prompt*/ false,
            /*queued_query_id*/ None,
            ctx,
        )
    }

    /// Sends the first submission of a previously queued user prompt into an existing conversation.
    /// Same as [`Self::send_user_query_in_conversation`] but marks the emitted `SentRequest`
    /// event so UI subscribers (e.g. the input editor) know not to treat this as a direct
    /// user submission and therefore not clear the input buffer.
    pub fn send_queued_user_query_in_conversation(
        &mut self,
        query: String,
        conversation_id: AIConversationId,
        queued_query_id: QueuedQueryId,
        ctx: &mut ModelContext<Self>,
    ) {
        self.send_user_query_in_conversation_internal(
            query,
            conversation_id,
            false, // skip_running_command_detection
            HashMap::new(),
            EntrypointType::UserInitiated,
            /*is_queued_prompt*/ true,
            Some(queued_query_id),
            ctx,
        );
    }

    /// Sends the given user query to the AI model, skipping long running command detection.
    /// We use this when we fork a conversation and immediately send an initial query, to avoid
    /// a race condition where restored command blocks may appear long running when the initial query is sent,
    /// causing the query to go to the lrc subagent.
    pub fn send_user_query_in_conversation_no_lrc_subagent(
        &mut self,
        query: String,
        conversation_id: AIConversationId,
        ctx: &mut ModelContext<Self>,
    ) {
        self.send_user_query_in_conversation_internal(
            query,
            conversation_id,
            true, // skip_running_command_detection
            HashMap::new(),
            EntrypointType::UserInitiated,
            /*is_queued_prompt*/ false,
            /*queued_query_id*/ None,
            ctx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn send_user_query_in_conversation_internal(
        &mut self,
        query: String,
        conversation_id: AIConversationId,
        skip_running_command_detection: bool,
        additional_attachments: HashMap<String, AIAgentAttachment>,
        entrypoint_type: EntrypointType,
        is_queued_prompt: bool,
        queued_query_id: Option<QueuedQueryId>,
        ctx: &mut ModelContext<Self>,
    ) -> bool {
        // Ensure we capture all pending context blocks before promoting and attaching them to the conversation.
        let context_block_ids = self
            .context_model
            .as_ref(ctx)
            .pending_context_block_ids()
            .clone();

        let (promoted_blocks, task_id, running_command) = {
            let mut terminal_model = self.terminal_model.lock();
            terminal_model
                .block_list_mut()
                .associate_blocks_with_conversation(context_block_ids.iter(), conversation_id);

            // Promote all blocks that are pending for this conversation to attached.
            // This happens at query submission time, making blocks permanently associated with the conversation.
            let promoted_blocks = terminal_model
                .block_list_mut()
                .promote_blocks_to_attached_from_conversation(conversation_id);

            let active_block = terminal_model.block_list().active_block();
            let running_command_opt = if !skip_running_command_detection {
                get_running_command(&terminal_model)
            } else {
                None
            };

            let (task_id, running_command) = if let Some(running_command) = running_command_opt {
                let history_model = BlocklistAIHistoryModel::handle(ctx);
                match history_model.update(ctx, |history_model, ctx| {
                    history_model.create_cli_subagent_task_for_conversation(
                        running_command.block_id.clone(),
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    )
                }) {
                    Ok(task_id) => (task_id, Some(running_command)),
                    Err(e) => {
                        report_error!(
                            anyhow::Error::new(e)
                                .context("Could not create CLI subagent task optimistically")
                        );
                        return false;
                    }
                }
            } else if let Some(task_id) = active_block
                .is_agent_monitoring()
                .then(|| active_block.agent_interaction_metadata())
                .flatten()
                .filter(|metadata| metadata.conversation_id() == &conversation_id)
                .and_then(|metadata| metadata.subagent_task_id().cloned())
            {
                (task_id, None)
            } else {
                let history_model = BlocklistAIHistoryModel::as_ref(ctx);
                let Some(conversation) = history_model.conversation(&conversation_id) else {
                    report_error!(
                        "Tried to send follow-up query for non-existent conversation",
                        extra: { "conversation_id" => ?conversation_id }
                    );
                    return false;
                };

                (conversation.get_root_task_id().clone(), None)
            };

            (promoted_blocks, task_id, running_command)
        };

        // Persist the updated visibility for each promoted block
        if !promoted_blocks.is_empty()
            && let Some(sender) = GlobalResourceHandlesProvider::as_ref(ctx)
                .get()
                .model_event_sender
                .as_ref()
        {
            for (block_id, agent_view_visibility) in promoted_blocks {
                if let Err(e) = sender.send(ModelEvent::UpdateBlockAgentViewVisibility {
                    block_id: block_id.to_string(),
                    agent_view_visibility: agent_view_visibility.into(),
                }) {
                    report_error!(
                        anyhow::Error::new(e)
                            .context("Error sending UpdateBlockAgentViewVisibility event")
                    );
                }
            }
        }

        self.send_query(
            InputQuery {
                which_task: WhichTask::Task {
                    conversation_id,
                    task_id,
                },
                input_query: InputQueryType::UserSubmittedQueryFromInput {
                    query,
                    running_command,
                },
                additional_attachments,
                queued_query_id,
            },
            entrypoint_type,
            is_queued_prompt,
            ctx,
        );
        true
    }

    /// Sends a custom [`AIAgentInput`] query.
    pub fn send_custom_ai_input_query(
        &mut self,
        ai_input: AIAgentInput,
        ctx: &mut ModelContext<Self>,
    ) {
        let which_task = match self.context_model.as_ref(ctx).selected_conversation_id(ctx) {
            Some(id) => {
                let Some(conversation) = BlocklistAIHistoryModel::as_ref(ctx).conversation(&id)
                else {
                    report_error!(
                        "Tried to send custom AI input query as follow-up in non-existent conversation"
                    );
                    return;
                };
                WhichTask::Task {
                    conversation_id: conversation.id(),
                    task_id: conversation.get_root_task_id().clone(),
                }
            }
            None => WhichTask::NewConversation,
        };
        self.send_query(
            InputQuery {
                which_task,
                input_query: InputQueryType::AIInputType { ai_input },
                additional_attachments: HashMap::new(),
                queued_query_id: None,
            },
            EntrypointType::UserInitiated,
            /*is_queued_prompt*/ false,
            ctx,
        )
    }

    pub fn send_slash_command_request(
        &mut self,
        slash_command: SlashCommandRequest,
        ctx: &mut ModelContext<Self>,
    ) {
        slash_command.send_request(self, None, None, ctx);
    }
    /// Starts the create-project agent flow with the supplied project description.
    pub fn send_create_new_project_request(&mut self, query: String, ctx: &mut ModelContext<Self>) {
        self.send_slash_command_request(SlashCommandRequest::CreateNewProject { query }, ctx);
    }

    /// Resolves a skill reference against this controller's active execution host.
    pub(crate) fn resolve_skill_for_invocation(
        &self,
        reference: &SkillReference,
        ctx: &AppContext,
    ) -> Result<ParsedSkill, ActiveSkillLookupError> {
        let path_origin = self.skill_path_origin(ctx);
        SkillManager::handle(ctx)
            .as_ref(ctx)
            .active_skill_by_reference_with_origin(reference, &path_origin, ctx)
            .cloned()
    }

    /// Sends an already-resolved skill invocation through the shared slash-command request path.
    pub(crate) fn send_resolved_skill_invocation(
        &mut self,
        skill: ParsedSkill,
        user_query: Option<String>,
        queued_query_id: Option<QueuedQueryId>,
        conversation_id: Option<AIConversationId>,
        ctx: &mut ModelContext<Self>,
    ) {
        let request = SlashCommandRequest::InvokeSkill { skill, user_query };
        if let Some(query_id) = queued_query_id {
            self.send_queued_slash_command_request(request, query_id, conversation_id, ctx);
        } else {
            self.send_slash_command_request(request, ctx);
        }
    }

    /// Same as [`Self::send_slash_command_request`] but marks the emitted `SentRequest`
    /// event as a queued prompt submission so UI subscribers (e.g. the input editor)
    /// don't clear the input buffer on the auto-send.
    pub fn send_queued_slash_command_request(
        &mut self,
        slash_command: SlashCommandRequest,
        queued_query_id: QueuedQueryId,
        conversation_id: Option<AIConversationId>,
        ctx: &mut ModelContext<Self>,
    ) {
        slash_command.send_request(self, Some(queued_query_id), conversation_id, ctx);
    }

    /// Sends a custom AI input, building context from the current session.
    pub fn send_ai_input_with_context(
        &mut self,
        build_input: impl FnOnce(Arc<[AIAgentContext]>) -> AIAgentInput,
        ctx: &mut ModelContext<Self>,
    ) {
        let context = input_context_for_request(
            false,
            self.context_model.as_ref(ctx),
            self.active_session.as_ref(ctx),
            None,
            vec![],
            ctx,
        );
        self.send_custom_ai_input_query(build_input(context), ctx);
    }

    fn send_follow_up_for_conversation(
        &mut self,
        conversation_id: AIConversationId,
        ctx: &mut ModelContext<Self>,
    ) {
        if self
            .in_flight_response_streams
            .has_active_stream_for_conversation(conversation_id, ctx)
        {
            return;
        }

        BlocklistAIHistoryModel::handle(ctx).update(ctx, |history, ctx| {
            history.mark_active_conversation_id(conversation_id, self.terminal_view_id, ctx);
        });

        let finished_results = self.action_model.update(ctx, |action_model, _| {
            action_model.drain_finished_action_results(conversation_id)
        });
        if finished_results.is_empty() {
            return;
        }

        let context = input_context_for_request(
            false,
            self.context_model.as_ref(ctx),
            self.active_session.as_ref(ctx),
            Some(conversation_id),
            vec![],
            ctx,
        );
        let mut request_input = RequestInput::for_actions_results(
            finished_results,
            context.clone(),
            &self.active_session,
            conversation_id,
            self.terminal_view_id,
            ctx,
        );
        let steers = self.add_steers(&mut request_input, context, ctx);

        // A steer came from the queue, not the input, so the input and its attachments are left as
        // the user has them, as for a queued prompt.
        let sent = self.send_request_input(
            request_input,
            None,
            /*can_attempt_resume_on_error*/ true,
            /*is_queued_prompt*/ !steers.is_empty(),
            ctx,
        );
        if sent.is_err() && !steers.is_empty() {
            QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                model.return_steers(conversation_id, steers, ctx);
            });
        }
    }

    /// Adds the conversation's queued steers to a step's tool results, as one question after them,
    /// and returns the queue rows it took (to be put back if the request is not sent).
    ///
    /// The question carries the step's `context` rather than context gathered anew, plus the
    /// steers' own images, so the request describes the environment once.
    fn add_steers(
        &mut self,
        request_input: &mut RequestInput,
        context: Arc<[AIAgentContext]>,
        ctx: &mut ModelContext<Self>,
    ) -> Vec<QueuedQuery> {
        let conversation_id = request_input.conversation_id;
        let Some(root_task_id) = BlocklistAIHistoryModel::as_ref(ctx)
            .conversation(&conversation_id)
            .map(|conversation| conversation.get_root_task_id().clone())
        else {
            return Vec::new();
        };
        let results_on_root_task_only = request_input
            .input_messages
            .keys()
            .all(|task_id| *task_id == root_task_id);
        let steers = QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
            model.take_steers(conversation_id, results_on_root_task_only, ctx)
        });
        if steers.is_empty() {
            return steers;
        }
        log::info!(
            "Sending {} steer(s) with the agent's tool results",
            steers.len()
        );
        let text = steers.iter().fold(String::new(), |text, steer| {
            steering::merge(&text, steer.text())
        });
        let mut images = Vec::new();
        let mut files = Vec::new();
        for attachment in steers.iter().flat_map(|steer| steer.attachments()) {
            match attachment {
                PendingAttachment::Image(image) => {
                    images.push(AIAgentContext::Image(image.clone()))
                }
                PendingAttachment::File(file) => files.push(file.clone()),
            }
        }
        let (query, user_query_mode) = extract_user_query_mode(text);
        let mut referenced_attachments =
            parse_context_attachments(&query, self.context_model.as_ref(ctx), ctx);
        add_pending_file_attachments(&mut referenced_attachments, files);
        let context = if images.is_empty() {
            context
        } else {
            context.iter().cloned().chain(images).collect()
        };
        request_input
            .input_messages
            .entry(root_task_id)
            .or_default()
            .push(AIAgentInput::UserQuery {
                query,
                context,
                referenced_attachments,
                user_query_mode,
                running_command: None,
                intended_agent: Some(warp_multi_agent_api::AgentType::Primary),
            });
        steers
    }

    pub fn resume_conversation(
        &mut self,
        conversation_id: AIConversationId,
        can_attempt_resume_on_error: bool,
        is_auto_resume_after_error: bool,
        additional_context: Vec<AIAgentContext>,
        ctx: &mut ModelContext<Self>,
    ) {
        let request_input =
            match self.resume_request_input(conversation_id, additional_context, ctx) {
                Ok(request_input) => request_input,
                Err(error) => {
                    report_error!(
                        error.context("Tried to resume non-existent conversation"),
                        extra: { "conversation_id" => ?conversation_id }
                    );
                    return;
                }
            };
        let metadata = if is_auto_resume_after_error {
            Some(RequestMetadata {
                is_autodetected_user_query: false,
                entrypoint: EntrypointType::ResumeConversation,
                is_auto_resume_after_error: true,
            })
        } else {
            None
        };
        let _ = self.send_request_input(
            request_input,
            metadata,
            can_attempt_resume_on_error,
            /*is_queued_prompt*/ false,
            ctx,
        );
    }

    /// The request that resumes `conversation_id` on the task the agent was last working in.
    fn resume_request_input(
        &self,
        conversation_id: AIConversationId,
        additional_context: Vec<AIAgentContext>,
        ctx: &ModelContext<Self>,
    ) -> anyhow::Result<RequestInput> {
        let Some(conversation) =
            BlocklistAIHistoryModel::as_ref(ctx).conversation(&conversation_id)
        else {
            return Err(anyhow!("no conversation to resume"));
        };
        let task_id = {
            let terminal_model = self.terminal_model.lock();
            let active_block = terminal_model.block_list().active_block();
            if let Some(agent_interaction_metadata) = active_block
                .agent_interaction_metadata()
                .filter(|metadata| {
                    metadata.conversation_id() == &conversation_id && metadata.is_agent_in_control()
                })
            {
                agent_interaction_metadata
                    .subagent_task_id()
                    .cloned()
                    .unwrap_or_else(|| conversation.get_root_task_id().clone())
            } else {
                conversation.get_root_task_id().clone()
            }
        };

        let context = input_context_for_request(
            false,
            self.context_model.as_ref(ctx),
            self.active_session.as_ref(ctx),
            Some(conversation_id),
            additional_context,
            ctx,
        );

        Ok(RequestInput::for_task(
            vec![AIAgentInput::ResumeConversation { context }],
            task_id,
            &self.active_session,
            conversation_id,
            self.terminal_view_id,
            ctx,
        ))
    }

    /// Schedules an auto-resume-after-error for the conversation once the network is online.
    fn schedule_auto_resume_after_error(
        &mut self,
        conversation_id: AIConversationId,
        ctx: &mut ModelContext<Self>,
    ) {
        let wait = NetworkStatus::as_ref(ctx).wait_until_online();
        let handle = ctx.spawn(wait, move |me, _, ctx| {
            // Clean up the pending handle now that the resume is executing.
            me.pending_auto_resume_handles.remove(&conversation_id);
            me.resume_conversation(
                conversation_id,
                // Don't allow a second resume-on-error to prevent a persistent loop.
                /*can_attempt_resume_on_error*/
                false,
                /*is_auto_resume_after_error*/ true,
                vec![],
                ctx,
            );
        });
        self.pending_auto_resume_handles
            .insert(conversation_id, handle);
    }

    fn start_new_conversation_for_request<'a>(
        &self,
        ctx: &'a mut ModelContext<Self>,
    ) -> &'a AIConversation {
        let is_autoexecute_override = self
            .context_model
            .as_ref(ctx)
            .pending_query_autoexecute_override(ctx)
            .is_autoexecute_any_action();
        let history_model = BlocklistAIHistoryModel::handle(ctx);
        let id = history_model.update(ctx, |history_model, ctx| {
            history_model.start_new_conversation(
                self.terminal_view_id,
                is_autoexecute_override,
                false,
                ctx,
            )
        });
        history_model
            .as_ref(ctx)
            .conversation(&id)
            .expect("Conversation exists- was just created.")
    }

    /// Attempts to send a request to the AI model API. Adds context to the input if it
    /// contains a user query. Returns `Err` if the AI input was not able to be sent due to an
    /// existing in-flight request. Emits an event containing a receiver for the AI's output.
    /// If conversation_id is Some, we follow up in that conversation.
    /// If it's None or we can't find a conversation with that ID, we start a new one.
    /// Returns the conversation ID of affected conversation and response stream ID.
    ///
    ///  This function does not handle cancelling any in flight requests (and sending them back as
    /// input) for an existing conversation. Consider calling [`Self::send_custom_ai_input_query`] if
    /// you're trying to send a query with a custom [`AIAgentInput`] type where you'd like the "normal"
    /// flow that handles existing conversations properly.
    ///
    /// Unlike [`Self::send_request_input`], this never compacts the conversation first.
    fn send_request_input_now(
        &mut self,
        request_input: RequestInput,
        query_metadata: Option<RequestMetadata>,
        can_attempt_resume_on_error: bool,
        is_queued_prompt: bool,
        ctx: &mut ModelContext<Self>,
    ) -> anyhow::Result<(AIConversationId, ResponseStreamId)> {
        let history_model = BlocklistAIHistoryModel::handle(ctx);
        let (
            conversation_id,
            conversation_server_token,
            conversation_forked_from_token,
            active_tasks,
        ) = {
            let Some(conversation) = history_model
                .as_ref(ctx)
                .conversation(&request_input.conversation_id)
            else {
                return Err(anyhow!(
                    "Tried to send request for non-existent conversation with ID {:?}",
                    request_input.conversation_id
                ));
            };

            let active_tasks = conversation.compute_active_tasks();

            (
                conversation.id(),
                conversation.server_conversation_token().cloned(),
                conversation
                    .forked_from_server_conversation_token()
                    .cloned(),
                active_tasks,
            )
        };

        // Cancel any pending auto-resume for this conversation, since the user is sending a new
        // request.
        if let Some(handle) = self
            .pending_auto_resume_handles
            .remove(&request_input.conversation_id)
        {
            handle.abort();
        }

        // Make sure there's no existing response stream for the conversation. If
        // there is, something has gone wrong.
        if self
            .in_flight_response_streams
            .has_active_stream_for_conversation(conversation_id, ctx)
        {
            const AI_INPUT_NOT_SENT_ERROR_STR: &str =
                "Not sending AI input because there is an in-flight request";
            safe_assert!(false, "{}", AI_INPUT_NOT_SENT_ERROR_STR);
            return Err(anyhow::anyhow!(AI_INPUT_NOT_SENT_ERROR_STR));
        }

        let conversation_data = api::ConversationData {
            id: conversation_id,
            tasks: active_tasks,
            server_conversation_token: conversation_server_token,
            forked_from_conversation_token: conversation_forked_from_token,
        };

        // Log an error if tool call results do not have corresponding tool calls in task context
        validate_tool_call_results(
            request_input.all_inputs(),
            &conversation_data.tasks,
            &conversation_data.server_conversation_token,
        );

        let request_params = api::RequestParams::new(
            Some(self.terminal_view_id),
            SessionContext::from_session(self.active_session.as_ref(ctx), ctx),
            &request_input,
            conversation_data.clone(),
            query_metadata,
            ctx,
        );

        let response_stream = ctx.add_model(|ctx| {
            ResponseStream::new(request_params.clone(), can_attempt_resume_on_error, ctx)
        });
        let response_stream_id = response_stream.as_ref(ctx).id().clone();
        let response_stream_clone = response_stream.clone();
        let input_contains_user_query = request_input
            .all_inputs()
            .any(|input| input.is_user_query());
        let estimated_input_tokens = api::estimate_input_tokens(request_params.input.clone());
        if request_input
            .all_inputs()
            .any(|input| matches!(input, AIAgentInput::SummarizeConversation { .. }))
        {
            self.compactions
                .insert(response_stream_id.clone(), Continuation::Done);
        }
        ctx.subscribe_to_model(&response_stream, move |me, _, event, ctx| {
            me.handle_response_stream_event(event, &response_stream_clone, ctx);
        });

        history_model.update(ctx, |history_model, ctx| {
            if let Some(conversation) = history_model.conversation_mut(&conversation_data.id) {
                conversation.set_pending_context_estimate(estimated_input_tokens);
            }
            match history_model.update_conversation_for_new_request_input(
                request_input,
                response_stream_id.clone(),
                self.terminal_view_id,
                ctx,
            ) {
                Ok(_) => {
                    history_model.update_conversation_status(
                        self.terminal_view_id,
                        conversation_data.id,
                        ConversationStatus::InProgress,
                        ctx,
                    );
                }
                Err(e) => {
                    log::warn!("Failed to push new exchange to AI conversation: {e:?}");
                }
            }
        });

        self.in_flight_response_streams.register_new_stream(
            response_stream_id.clone(),
            conversation_data.id,
            response_stream,
            CancellationReason::FollowUpSubmitted {
                is_for_same_conversation: true,
            },
            ctx,
        );

        // Skip the context reset for a fired queued-prompt row (`is_queued_prompt`): its
        // attachments came from the row, not the live staging, so the live `pending_attachments`
        // belong to the user's next prompt and must be preserved.
        if input_contains_user_query && !is_queued_prompt {
            // Reset the context state to the default.
            self.context_model.update(ctx, |context_model, ctx| {
                context_model.reset_context_to_default(ctx);
            });
        }

        ctx.emit(BlocklistAIControllerEvent::SentRequest {
            contains_user_query: input_contains_user_query,
            is_queued_prompt,
        });
        history_model.update(ctx, |history_model, ctx| {
            history_model.mark_active_conversation_id(
                conversation_data.id,
                self.terminal_view_id,
                ctx,
            );
        });

        // Trigger a snapshot save to persist the agent view state when a user query is sent.
        // This ensures the agent view is restored if the app restarts.
        if input_contains_user_query {
            ctx.dispatch_global_action("workspace:save_app", ());
        }

        Ok((conversation_data.id, response_stream_id))
    }

    /// Cancels a pending AI request response stream, given the exchange ID, if it exists.
    /// Returns true if a pending stream was found and canceled, false otherwise.
    pub fn try_cancel_pending_response_stream(
        &mut self,
        stream_id: &ResponseStreamId,
        reason: CancellationReason,
        ctx: &mut ModelContext<Self>,
    ) -> bool {
        self.in_flight_response_streams
            .try_cancel_stream(stream_id, reason, ctx)
    }

    pub fn has_active_stream_for_conversation(
        &self,
        conversation_id: AIConversationId,
        app: &AppContext,
    ) -> bool {
        self.in_flight_response_streams
            .has_active_stream_for_conversation(conversation_id, app)
    }

    #[cfg(test)]
    pub fn register_mock_stream_for_test(
        &mut self,
        stream_id: ResponseStreamId,
        conversation_id: AIConversationId,
        stream: ModelHandle<ResponseStream>,
        ctx: &mut ModelContext<Self>,
    ) {
        let stream_clone = stream.clone();
        ctx.subscribe_to_model(&stream, move |me, _, event, ctx| {
            me.handle_response_stream_event(event, &stream_clone, ctx);
        });
        self.in_flight_response_streams.register_new_stream(
            stream_id,
            conversation_id,
            stream,
            CancellationReason::ManuallyCancelled,
            ctx,
        );
    }

    /// Cancels 'progress' for the active conversation if there is one:
    ///  * If there is an in-flight request, cancels it.
    ///  * Else, if the request finished, but actions from the response are pending or mid-execution, cancels all of them.
    pub fn cancel_conversation_progress(
        &mut self,
        conversation_id: AIConversationId,
        reason: CancellationReason,
        ctx: &mut ModelContext<Self>,
    ) {
        // Cancel any pending auto-resume for this conversation.
        if let Some(handle) = self.pending_auto_resume_handles.remove(&conversation_id) {
            handle.abort();
        }

        // Remove any locked pending-LRC queries so they don't linger after cancellation.
        QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
            model.remove_pending_lrc_rows(conversation_id, ctx);
        });

        if !self
            .in_flight_response_streams
            .try_cancel_streams_for_conversation(conversation_id, reason, ctx)
        {
            // No active stream whose cancellation would mark the conversation `Cancelled`.
            // A parked auto-resume was aborted above; nothing else will move the
            // conversation out of TransientError, so surface the cancellation directly.
            //
            // TODO(REMOTE-1950): Track the parked auto-resume as a first-class cancelable so its
            // cancellation flows through the same `AfterStreamFinished` path, dropping this special case.
            if matches!(
                reason.conversation_outcome(),
                CancellationOutcome::Cancelled
            ) {
                let history_model = BlocklistAIHistoryModel::handle(ctx);
                let is_recovering = history_model
                    .as_ref(ctx)
                    .conversation(&conversation_id)
                    .is_some_and(|conversation| conversation.status().is_transient_error());
                if is_recovering {
                    history_model.update(ctx, |history_model, ctx| {
                        history_model.update_conversation_status(
                            self.terminal_view_id,
                            conversation_id,
                            ConversationStatus::Cancelled,
                            ctx,
                        );
                    });
                }
            }

            // Otherwise, cancel pending actions and update the input state.
            self.action_model.update(ctx, |action_model, ctx| {
                action_model.cancel_all_pending_actions(conversation_id, Some(reason), ctx);
            });
            self.set_input_mode_for_cancellation(ctx);
        }
    }

    /// Finalizes a conversation as a terminal failure because an agent-issued
    /// command caused the shell process to exit (e.g. it ran `exit`, or ran a
    /// failing command after enabling `set -e`).
    ///
    /// Invoked from the terminal view's shell-exit handler before the pane is
    /// torn down. The conversation is moved into a terminal `Error` state with a
    /// shell-exit message (naming the secret-redacted `command` that exited the
    /// shell) so that the Oz run reports `FAILED` (with an explanation) instead
    /// of "Cancelled by user", and so the subsequent pane-close cancellation —
    /// which is guarded by `is_in_progress` — becomes a no-op and cannot
    /// overwrite the failure.
    pub fn fail_conversation_due_to_shell_exit(
        &mut self,
        conversation_id: AIConversationId,
        command: String,
        ctx: &mut ModelContext<Self>,
    ) {
        let terminal_view_id = self.terminal_view_id;
        let history_model = BlocklistAIHistoryModel::handle(ctx);
        let shell_exit_error = RenderableAIError::AgentExitedShell { command };

        // Only act on conversations that are still running. A finished
        // conversation (e.g. the agent already completed) must not be
        // retroactively marked as failed.
        let is_in_progress = history_model
            .as_ref(ctx)
            .conversation(&conversation_id)
            .is_some_and(|conversation| conversation.status().is_in_progress());
        if !is_in_progress {
            return;
        }

        // Finish any in-flight response stream(s) with the shell-exit error. This
        // marks the streaming exchange(s) as errored, sets the conversation to
        // `Error` (with a message), and renders the failure inline. We then cancel
        // the underlying request so it stops streaming; the cancellation does not
        // overwrite the status because `mark_request_cancelled` ignores the
        // `AgentExitedShell` reason.
        let stream_ids = self
            .in_flight_response_streams
            .stream_ids_for_conversation(conversation_id, ctx);
        let had_in_flight_stream = !stream_ids.is_empty();
        for stream_id in &stream_ids {
            let error = shell_exit_error.clone();
            history_model.update(ctx, |history_model, ctx| {
                history_model.mark_response_stream_completed_with_error(
                    error,
                    /* recovery_pending */ false,
                    stream_id,
                    conversation_id,
                    terminal_view_id,
                    ctx,
                );
            });
            self.try_cancel_pending_response_stream(
                stream_id,
                CancellationReason::AgentExitedShell,
                ctx,
            );
        }

        // Stop any pending or mid-execution actions so a queued action result
        // can't subsequently move the conversation back to Success/Cancelled.
        self.action_model.update(ctx, |action_model, ctx| {
            action_model.cancel_all_pending_actions(
                conversation_id,
                Some(CancellationReason::AgentExitedShell),
                ctx,
            );
        });

        // If there was no in-flight stream to attach the error to (e.g. the agent
        // ran `exit` and no follow-up request was in flight), set the terminal
        // `Error` status directly, recording the structured shell-exit error so
        // status consumers (Oz task sync and the ambient SDK driver) classify it
        // as FAILED rather than a generic ERROR.
        if !had_in_flight_stream {
            history_model.update(ctx, |history_model, ctx| {
                history_model.update_conversation_status_with_error(
                    terminal_view_id,
                    conversation_id,
                    ConversationStatus::Error,
                    Some(shell_exit_error),
                    ctx,
                );
            });
        }
    }

    /// Clears finished action results for a conversation. Used when reverting.
    pub fn clear_finished_action_results(
        &mut self,
        conversation_id: AIConversationId,
        ctx: &mut ModelContext<Self>,
    ) {
        self.action_model.update(ctx, |action_model, _| {
            action_model.clear_finished_action_results(conversation_id);
        });
    }

    /// Cancels the in-flight request for the given conversation, if there is one.
    ///
    /// Returns `true` if a request was actually cancelled.
    pub fn cancel_request(
        &mut self,
        response_stream_id: &ResponseStreamId,
        reason: CancellationReason,
        ctx: &mut ModelContext<Self>,
    ) -> bool {
        self.in_flight_response_streams
            .try_cancel_stream(response_stream_id, reason, ctx)
    }

    fn handle_response_stream_event(
        &mut self,
        event: &ResponseStreamEvent,
        response_stream: &ModelHandle<ResponseStream>,
        ctx: &mut ModelContext<Self>,
    ) {
        let stream_id = response_stream.as_ref(ctx).id().clone();

        match event {
            ResponseStreamEvent::ReceivedEvent(event) => {
                // Dynamic lookup handles conversation splits mid-stream.
                let Some(conversation_id) = BlocklistAIHistoryModel::as_ref(ctx)
                    .conversation_for_response_stream(&stream_id)
                else {
                    log::warn!("Could not find conversation for response stream: {stream_id:?}");
                    return;
                };
                let Some(event) = event.consume() else {
                    debug_assert!(
                        false,
                        "This model should only have a single subscriber that takes ownership over the event."
                    );
                    return;
                };
                let history_model = BlocklistAIHistoryModel::handle(ctx);
                match event {
                    Ok(event) => {
                        let Some(event) = event.r#type else {
                            return;
                        };
                        match event {
                            warp_multi_agent_api::response_event::Type::Init(init_event) => {
                                history_model.update(ctx, |history_model, ctx| {
                                    history_model.initialize_output_for_response_stream(
                                        &stream_id,
                                        conversation_id,
                                        self.terminal_view_id,
                                        init_event,
                                        ctx,
                                    );

                                    // Clear the forked_from token after the first Init event.
                                    // For forked conversations, we only need to send this once so
                                    // viewers can update their conversation's server token. After
                                    // that, the viewer's conversation uses the new token directly.
                                    if let Some(conversation) =
                                        history_model.conversation_mut(&conversation_id)
                                    {
                                        conversation.clear_forked_from_server_conversation_token();
                                    }
                                });
                            }
                            warp_multi_agent_api::response_event::Type::Finished(
                                finished_event,
                            ) => {
                                self.handle_response_stream_finished(
                                    &stream_id,
                                    finished_event,
                                    conversation_id,
                                    ctx,
                                );
                            }
                            warp_multi_agent_api::response_event::Type::ClientActions(actions) => {
                                let client_actions = actions.actions;
                                let apply_result =
                                    history_model.update(ctx, |history_model, ctx| {
                                        history_model.apply_client_actions(
                                            &stream_id,
                                            client_actions,
                                            conversation_id,
                                            self.terminal_view_id,
                                            ctx,
                                        )
                                    });
                                if let Err(e) = apply_result {
                                    report_error!(
                                        anyhow::Error::new(e).context(
                                            "Failed to apply client actions to conversation"
                                        )
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        // A resume scheduled for this failure keeps the conversation in
                        // the non-terminal TransientError status instead of Error.
                        let recovery_pending = response_stream
                            .as_ref(ctx)
                            .should_resume_conversation_after_stream_finished();
                        let mut renderable_error: RenderableAIError = (&e).into();
                        if let RenderableAIError::Other {
                            will_attempt_resume,
                            waiting_for_network,
                            ..
                        }
                        | RenderableAIError::TransientNetworkError {
                            will_attempt_resume,
                            waiting_for_network,
                            ..
                        } = &mut renderable_error
                        {
                            // Rendering-only hints; state machine consumers key off the
                            // TransientError conversation status instead.
                            *will_attempt_resume |= recovery_pending;
                            if recovery_pending {
                                let network_status = NetworkStatus::as_ref(ctx);
                                *waiting_for_network = !network_status.is_online();
                            }
                        }

                        history_model.update(ctx, |history_model, ctx| {
                            history_model.mark_response_stream_completed_with_error(
                                renderable_error,
                                recovery_pending,
                                &stream_id,
                                conversation_id,
                                self.terminal_view_id,
                                ctx,
                            );
                        });
                    }
                }
            }
            ResponseStreamEvent::WaitingForNetwork { waiting } => {
                let Some(conversation_id) = BlocklistAIHistoryModel::as_ref(ctx)
                    .conversation_for_response_stream(&stream_id)
                else {
                    log::warn!("Could not find conversation for response stream: {stream_id:?}");
                    return;
                };
                // Mirror the parked-retry state on the conversation: TransientError while
                // waiting for connectivity, back to InProgress when the retry fires.
                // This event is only emitted after a recoverable request failure parks a
                // retry while offline (see `defer_retry_until_online`), so treating
                // `waiting` as a transient-error state is always correct here.
                let status = if *waiting {
                    ConversationStatus::TransientError
                } else {
                    ConversationStatus::InProgress
                };
                BlocklistAIHistoryModel::handle(ctx).update(ctx, |history_model, ctx| {
                    history_model.update_conversation_status(
                        self.terminal_view_id,
                        conversation_id,
                        status,
                        ctx,
                    );
                });
            }
            ResponseStreamEvent::Retrying(notice) => {
                let Some(conversation_id) = BlocklistAIHistoryModel::as_ref(ctx)
                    .conversation_for_response_stream(&stream_id)
                else {
                    log::warn!("Could not find conversation for response stream: {stream_id:?}");
                    return;
                };
                self.set_pending_retry(conversation_id, *notice, ctx);
            }
            ResponseStreamEvent::AfterStreamFinished { cancellation } => {
                // Cancellations provide conversation_id (survives truncation); otherwise use dynamic lookup.
                let conversation_id = match &cancellation {
                    Some(stream_cancellation) => stream_cancellation.conversation_id,
                    None => {
                        let Some(id) = BlocklistAIHistoryModel::as_ref(ctx)
                            .conversation_for_response_stream(&stream_id)
                        else {
                            log::warn!(
                                "Could not find conversation for response stream: {stream_id:?}"
                            );
                            self.forget_stream(&stream_id);
                            return;
                        };
                        id
                    }
                };

                self.set_pending_retry(conversation_id, None, ctx);
                let history_model = BlocklistAIHistoryModel::handle(ctx);
                let Some(conversation) = history_model.as_ref(ctx).conversation(&conversation_id)
                else {
                    log::warn!("Conversation not found.");
                    self.forget_stream(&stream_id);
                    return;
                };
                let new_exchange_ids = conversation.new_exchange_ids_for_response(&stream_id);
                let mut is_any_exchange_unfinished = false;
                let mut all_exchanges_succeeded = true;
                let mut actions_to_queue = vec![];

                for new_exchange_id in new_exchange_ids {
                    let Some(exchange) = conversation.exchange_with_id(new_exchange_id) else {
                        log::warn!("Exchange not found.");
                        self.forget_stream(&stream_id);
                        return;
                    };
                    is_any_exchange_unfinished |= !exchange.output_status.is_finished();
                    all_exchanges_succeeded &= matches!(
                        exchange.output_status,
                        AIAgentOutputStatus::Finished {
                            finished_output: FinishedAIAgentOutput::Success { .. },
                            ..
                        }
                    );

                    if let AIAgentOutputStatus::Finished {
                        finished_output: FinishedAIAgentOutput::Success { output },
                        ..
                    } = &exchange.output_status
                    {
                        actions_to_queue.extend(output.get().actions().cloned());
                    }
                }

                if let Some(stream_cancellation) = &cancellation {
                    history_model.update(ctx, |history_model, ctx| {
                        history_model.mark_response_stream_cancelled(
                            &stream_id,
                            conversation_id,
                            self.terminal_view_id,
                            stream_cancellation.reason,
                            ctx,
                        );
                    });

                    if matches!(
                        stream_cancellation.reason.conversation_outcome(),
                        CancellationOutcome::Cancelled
                    ) {
                        self.set_input_mode_for_cancellation(ctx);
                    }
                } else if is_any_exchange_unfinished {
                    // Defensive: truncated streams are detected inside `ResponseStream`,
                    // so an unfinished exchange here means an unexpected completion path.
                    log::warn!(
                        "Response stream completed with an unfinished exchange and no error event."
                    );

                    history_model.update(ctx, |history_model, ctx| {
                        history_model.mark_response_stream_completed_with_error(
                            RenderableAIError::transient_network_error(
                                false,
                                false,
                                TransientNetworkErrorKind::UnfinishedExchange,
                            ),
                            /*recovery_pending*/ false,
                            &stream_id,
                            conversation_id,
                            self.terminal_view_id,
                            ctx,
                        );
                    });
                } else if !actions_to_queue.is_empty() {
                    self.action_model.update(ctx, |action_model, ctx| {
                        action_model.queue_actions(actions_to_queue, conversation_id, ctx);
                    });
                }

                // Cancelled streams will handle pending_response_stream updates synchronously.
                if cancellation.is_none() {
                    self.in_flight_response_streams.cleanup_stream(&stream_id);
                }

                // Before cleaning up the response stream, check if we should attempt to resume.
                if response_stream
                    .as_ref(ctx)
                    .should_resume_conversation_after_stream_finished()
                {
                    self.schedule_auto_resume_after_error(conversation_id, ctx);
                }

                // Clean up the response stream tracking entry now that the stream is complete.
                history_model.update(ctx, |history_model, _| {
                    if let Some(conversation) = history_model.conversation_mut(&conversation_id) {
                        conversation.cleanup_completed_response_stream(&stream_id);
                    }
                });
                ctx.unsubscribe_from_model(response_stream);

                let outcome = if cancellation.is_some() {
                    StreamOutcome::Cancelled
                } else if all_exchanges_succeeded && !is_any_exchange_unfinished {
                    StreamOutcome::Succeeded
                } else {
                    StreamOutcome::Failed
                };
                // Before the event below, so that a queued prompt waits for what this sends.
                self.continue_after_stream(&stream_id, conversation_id, outcome, ctx);

                ctx.emit(BlocklistAIControllerEvent::FinishedReceivingOutput { conversation_id });
            }
        }
    }

    /// Sets the terminal input state after an AI request is cancelled.
    /// From the user perspective, we downgrade the level of autonomy so:
    /// * Executing a task automatically -> interactive AI input
    /// * Interactive AI input -> interactive shell input
    fn set_input_mode_for_cancellation(&mut self, ctx: &mut ModelContext<Self>) {
        // If the request was cancelled, default to shell mode with autodetection
        // enabled.
        self.input_model.update(ctx, |input_model, ctx| {
            input_model.set_input_config_for_classic_mode(
                input_model
                    .input_config()
                    .with_shell_type()
                    .unlocked_if_autodetection_enabled(false, ctx),
                ctx,
            );
        });
    }

    pub(super) fn handle_response_stream_finished(
        &mut self,
        stream_id: &ResponseStreamId,
        finished_event: warp_multi_agent_api::response_event::StreamFinished,
        conversation_id: AIConversationId,
        ctx: &mut ModelContext<Self>,
    ) {
        let history_model = BlocklistAIHistoryModel::handle(ctx);
        let is_finished_compaction = self.is_compaction_stream(stream_id)
            && matches!(
                finished_event.reason,
                Some(warp_multi_agent_api::response_event::stream_finished::Reason::Done(_))
            );
        // Added before the completion below, which persists the conversation.
        if !finished_event.token_usage.is_empty()
            || finished_event.conversation_usage_metadata.is_some()
        {
            history_model.update(ctx, |history_model, _| {
                if let Some(conversation) = history_model.conversation_mut(&conversation_id) {
                    conversation.add_token_usage(&finished_event.token_usage);
                    if let Some(metadata) = &finished_event.conversation_usage_metadata {
                        conversation.record_context_usage(metadata);
                        if is_finished_compaction {
                            conversation.note_compaction();
                        }
                    }
                }
            });
        }
        match finished_event.reason {
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::Done(_)) | None => {
                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_successfully(
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::Other(_)) => {
                let error_message = "Response stream finished unexpectedly (with finish reason `Other`).";
                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_with_error(
                        RenderableAIError::Other {
                            error_message: error_message.to_owned(),
                            will_attempt_resume: false,
                            waiting_for_network: false,
                            is_user_error: false,
                        },
                        /*recovery_pending*/ false,
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::ContextWindowExceeded(_)) => {
                let error_message = "Input exceeded context window limit.";
                let recovery_pending =
                    self.will_compact_after_overflow(stream_id, conversation_id, ctx);
                if recovery_pending {
                    self.compact_after_overflow.insert(stream_id.clone());
                }
                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_with_error(
                        RenderableAIError::ContextWindowExceeded(error_message.to_owned()),
                        recovery_pending,
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::QuotaLimit(_)) => {
                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_with_error(
                        RenderableAIError::QuotaLimit {
                            user_display_message: None,
                        },
                        /*recovery_pending*/ false,
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::LlmUnavailable(_)) => {
                let error_message = "The LLM is currently unavailable.";
                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_with_error(
                        RenderableAIError::Other {
                            error_message: error_message.to_owned(),
                            will_attempt_resume: false,
                            waiting_for_network: false,
                            is_user_error: false,
                        },
                        /*recovery_pending*/ false,
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::InvalidApiKey(details)) => {
                use warp_multi_agent_api::LlmProvider;
                let provider = details.provider.try_into().ok().and_then(|provider| match provider {
                    LlmProvider::Google => Some("Google"),
                    LlmProvider::Anthropic => Some("Anthropic"),
                    LlmProvider::Openai => Some("OpenAI"),
                    LlmProvider::Xai => Some("xAI"),
                    LlmProvider::Openrouter => Some("OpenRouter"),
                    LlmProvider::AwsBedrock
                    | LlmProvider::GeminiEnterprise
                    | LlmProvider::Unknown => None,
                });
                let error = RenderableAIError::InvalidApiKey {
                    provider: provider.unwrap_or("Unknown").to_string(),
                    model_name: details.model_name,
                };

                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_with_error(
                        error,
                        /*recovery_pending*/ false,
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::InternalError(
                warp_multi_agent_api::response_event::stream_finished::InternalError{ message})) => {
                let error_message = format!(
                    "Response stream finished unexpectedly with internal error: {message}",
                );
                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_with_error(
                        RenderableAIError::Other {
                            error_message,
                            will_attempt_resume: false,
                            waiting_for_network: false,
                            is_user_error: false,
                        },
                        /*recovery_pending*/ false,
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
            Some(warp_multi_agent_api::response_event::stream_finished::Reason::MaxTokenLimit(_)) => {
                let error_message =
                    "The reply reached the model's output limit before it was finished.";
                history_model.update(ctx, |history_model, ctx| {
                    history_model.mark_response_stream_completed_with_error(
                        RenderableAIError::Other {
                            error_message: error_message.to_owned(),
                            will_attempt_resume: false,
                            waiting_for_network: false,
                            is_user_error: true,
                        },
                        /*recovery_pending*/ false,
                        stream_id,
                        conversation_id,
                        self.terminal_view_id,
                        ctx,
                    );
                });
            }
        }
    }
}

impl Entity for BlocklistAIController {
    type Event = BlocklistAIControllerEvent;
}

#[derive(Clone)]
pub struct ClientIdentifiers {
    pub conversation_id: AIConversationId,
    pub client_exchange_id: AIAgentExchangeId,
}

#[allow(clippy::too_many_arguments)]
fn input_for_query(
    query: String,
    task_id: &TaskId,
    conversation_id: AIConversationId,
    user_query_mode: UserQueryMode,
    running_command: Option<RunningCommand>,
    additional_attachments: HashMap<String, AIAgentAttachment>,
    prompt_attachments: Vec<PendingAttachment>,
    context_model: &BlocklistAIContextModel,
    active_session: &ActiveSession,
    app: &AppContext,
) -> AIAgentInput {
    // Split the resolved attachment set into image context (sent inline) and file references.
    let mut image_context = Vec::new();
    let mut file_attachments = Vec::new();
    for attachment in prompt_attachments {
        match attachment {
            PendingAttachment::Image(image) => image_context.push(AIAgentContext::Image(image)),
            PendingAttachment::File(file) => file_attachments.push(file),
        }
    }

    let context = input_context_for_request(
        true,
        context_model,
        active_session,
        Some(conversation_id),
        image_context,
        app,
    );
    let intended_agent = BlocklistAIHistoryModel::as_ref(app)
        .conversation(&conversation_id)
        .and_then(|c| c.get_task(task_id))
        .and_then(|task| {
            if task.is_root_task() {
                Some(warp_multi_agent_api::AgentType::Primary)
            } else if task.is_cli_subagent() {
                Some(warp_multi_agent_api::AgentType::Cli)
            } else {
                None
            }
        });
    let mut referenced_attachments = parse_context_attachments(&query, context_model, app);
    referenced_attachments.extend(additional_attachments);
    add_pending_file_attachments(&mut referenced_attachments, file_attachments);

    AIAgentInput::UserQuery {
        query,
        context,
        referenced_attachments,
        user_query_mode,
        running_command,
        intended_agent,
    }
}

pub(super) fn add_pending_file_attachments(
    referenced_attachments: &mut HashMap<String, AIAgentAttachment>,
    file_attachments: Vec<PendingFile>,
) {
    for file in file_attachments {
        let attachment = AIAgentAttachment::FilePathReference {
            file_id: uuid::Uuid::new_v4().to_string(),
            file_name: file.file_name.clone(),
            file_path: file.file_path.to_string_lossy().to_string(),
        };
        let mut key = file.file_name.clone();
        if referenced_attachments.contains_key(&key) {
            let mut suffix = 1;
            loop {
                key = format!("{} ({suffix})", file.file_name);
                if !referenced_attachments.contains_key(&key) {
                    break;
                }
                suffix += 1;
            }
        }
        referenced_attachments.insert(key, attachment);
    }
}

/// Validates that tool call results have corresponding tool calls in the task context, otherwise
/// logs a warning.
fn validate_tool_call_results<'a>(
    inputs: impl Iterator<Item = &'a AIAgentInput>,
    tasks: &[Task],
    server_conversation_token: &Option<ServerConversationToken>,
) {
    // Create a mapping from tool call IDs to their task IDs
    let mut tool_call_to_task_map: HashMap<String, String> = HashMap::new();
    for task in tasks {
        for message in &task.messages {
            if let Some(message::Message::ToolCall(tool_call)) = &message.message {
                tool_call_to_task_map
                    .insert(tool_call.tool_call_id.clone(), message.task_id.clone());
            }
        }
    }

    // Check each input for tool call results and validate they have corresponding tool calls
    for input in inputs {
        if let AIAgentInput::ActionResult { result, .. } = input {
            let action_id_str = result.id.to_string();
            let server_conversation_id = server_conversation_token
                .as_ref()
                .map(|token| token.as_str())
                .unwrap_or("None");

            if !tool_call_to_task_map.contains_key(&action_id_str) {
                log::warn!(
                    "Found tool call result with ID '{action_id_str}' but no corresponding tool \
                    call in task context. Server conversation ID: '{server_conversation_id}'"
                );
            }
        }
    }
}

fn get_running_command(terminal_model: &TerminalModel) -> Option<RunningCommand> {
    let active_block = terminal_model.block_list().active_block();
    if !active_block.is_active_and_long_running() || active_block.is_agent_monitoring() {
        return None;
    }
    let is_alt_screen_active = terminal_model.is_alt_screen_active();
    Some(RunningCommand {
        block_id: active_block.id().clone(),
        command: active_block.command_to_string(),
        grid_contents: if is_alt_screen_active {
            formatted_terminal_contents_for_input(
                terminal_model.alt_screen().grid_handler(),
                None,
                CURSOR_MARKER,
            )
        } else {
            formatted_terminal_contents_for_input(
                active_block.output_grid().grid_handler(),
                // TODO(vorporeal): This is probably too large.
                Some(1000),
                CURSOR_MARKER,
            )
        },
        cursor: CURSOR_MARKER.to_owned(),
        requested_command_id: active_block.requested_command_action_id().cloned(),
        is_alt_screen_active,
    })
}

#[cfg(test)]
#[path = "controller_tests.rs"]
mod tests;
