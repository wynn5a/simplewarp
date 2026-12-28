//! What Mission Control reads from and does to a terminal without showing it.

use warpui::{AppContext, SingletonEntity as _, ViewContext};

use super::TerminalView;
use crate::ai::agent::conversation::{AIConversationId, ConversationStatus};
use crate::ai::agent::{AIAgentAction, CancellationReason};
use crate::ai::blocklist::BlocklistAIHistoryModel;
use crate::mission_control::PendingApproval;

impl TerminalView {
    /// The action of `conversation_id` that is waiting for the user's approval.
    pub(crate) fn blocked_agent_action<'a>(
        &'a self,
        conversation_id: AIConversationId,
        app: &'a AppContext,
    ) -> Option<&'a AIAgentAction> {
        self.ai_action_model
            .as_ref(app)
            .pending_action_for_conversation(&conversation_id)
    }

    /// Whether the next prompt in this terminal would go to `conversation_id`.
    pub(crate) fn is_conversation_selected(
        &self,
        conversation_id: AIConversationId,
        app: &AppContext,
    ) -> bool {
        self.ai_context_model
            .as_ref(app)
            .selected_conversation_id(app)
            == Some(conversation_id)
    }

    /// Accepts the action `approval` names. Does nothing if it is no longer the pending one.
    /// Returns false if the action is still pending and has to be reviewed in the terminal.
    pub(crate) fn approve_agent_action(
        &mut self,
        approval: &PendingApproval,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        let Some(action) = self.approvable_action(approval, ctx) else {
            return true;
        };
        if !approval.can_approve {
            return false;
        }
        let ai_blocks: Vec<_> = self
            .rich_content_views
            .iter()
            .filter_map(|rich_content| rich_content.ai_block_metadata())
            .filter(|metadata| metadata.conversation_id == approval.conversation_id)
            .map(|metadata| metadata.ai_block_handle.clone())
            .collect();
        // The block that asked is almost always the last one.
        ai_blocks
            .iter()
            .rev()
            .any(|ai_block| ai_block.update(ctx, |block, ctx| block.accept_action(&action, ctx)))
    }

    /// Rejects the action `approval` names. Does nothing if it is no longer the pending one.
    pub(crate) fn deny_agent_action(
        &mut self,
        approval: &PendingApproval,
        ctx: &mut ViewContext<Self>,
    ) {
        if self.approvable_action(approval, ctx).is_none() {
            return;
        }
        self.ai_action_model.update(ctx, |action_model, ctx| {
            action_model.cancel_action_with_id(
                approval.conversation_id,
                &approval.action_id,
                CancellationReason::ManuallyCancelled,
                ctx,
            );
        });
    }

    /// Resumes `conversation_id` if its last turn failed.
    pub(crate) fn retry_agent_conversation(
        &mut self,
        conversation_id: AIConversationId,
        ctx: &mut ViewContext<Self>,
    ) {
        let has_failed = BlocklistAIHistoryModel::as_ref(ctx)
            .conversation(&conversation_id)
            .is_some_and(|conversation| matches!(conversation.status(), ConversationStatus::Error));
        if has_failed {
            self.handle_resume_conversation(&conversation_id, ctx);
        }
    }

    fn approvable_action(
        &self,
        approval: &PendingApproval,
        app: &AppContext,
    ) -> Option<AIAgentAction> {
        self.blocked_agent_action(approval.conversation_id, app)
            .filter(|action| action.id == approval.action_id)
            .cloned()
    }
}

#[cfg(test)]
#[path = "mission_control_tests.rs"]
mod tests;
