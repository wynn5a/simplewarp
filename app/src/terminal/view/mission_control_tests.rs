use warpui::{App, ViewHandle};

use super::*;
use crate::ai::agent::task::TaskId;
use crate::ai::agent::{AIAgentActionId, AIAgentActionType};
use crate::test_util::terminal::{add_window_with_terminal, initialize_app_for_terminal_view};

fn command_action(id: &str) -> AIAgentAction {
    AIAgentAction {
        id: AIAgentActionId::from(id.to_owned()),
        task_id: TaskId::new("task".to_owned()),
        action: AIAgentActionType::RequestCommandOutput {
            command: "true".to_owned(),
            is_read_only: None,
            is_risky: None,
            rationale: None,
            uses_pager: None,
            wait_until_completion: true,
        },
    }
}

fn approval(conversation_id: AIConversationId, id: &str) -> PendingApproval {
    PendingApproval {
        conversation_id,
        action_id: AIAgentActionId::from(id.to_owned()),
        can_approve: true,
    }
}

/// Starts a conversation with `action_id` pending, then another that becomes the active one.
fn background_conversation_with_pending_action(
    app: &mut App,
    terminal: &ViewHandle<TerminalView>,
    action_id: &str,
) -> AIConversationId {
    terminal.update(app, |view, ctx| {
        let terminal_view_id = ctx.view_id();
        let conversation_id = BlocklistAIHistoryModel::handle(ctx).update(ctx, |history, ctx| {
            let background = history.start_new_conversation(terminal_view_id, false, false, ctx);
            let active = history.start_new_conversation(terminal_view_id, false, false, ctx);
            history.set_active_conversation_id(active, terminal_view_id, ctx);
            background
        });
        view.ai_action_model.update(ctx, |action_model, _| {
            action_model.push_pending_action_for_test(conversation_id, command_action(action_id));
        });
        conversation_id
    })
}

fn pending_id(
    app: &App,
    terminal: &ViewHandle<TerminalView>,
    conversation_id: AIConversationId,
) -> Option<AIAgentActionId> {
    terminal.read(app, |view, ctx| {
        view.blocked_agent_action(conversation_id, ctx)
            .map(|action| action.id.clone())
    })
}

#[test]
fn nothing_runs_when_the_pending_action_has_changed() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let terminal = add_window_with_terminal(&mut app, None);
        let conversation_id =
            background_conversation_with_pending_action(&mut app, &terminal, "new");

        terminal.update(&mut app, |view, ctx| {
            assert!(
                view.approvable_action(&approval(conversation_id, "old"), ctx)
                    .is_none()
            );
            assert!(view.approve_agent_action(&approval(conversation_id, "old"), ctx));
            view.deny_agent_action(&approval(conversation_id, "old"), ctx);
        });

        assert_eq!(
            pending_id(&app, &terminal, conversation_id),
            Some(AIAgentActionId::from("new".to_owned()))
        );
    });
}

#[test]
fn deny_cancels_the_action_of_a_conversation_that_is_not_active() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let terminal = add_window_with_terminal(&mut app, None);
        let conversation_id =
            background_conversation_with_pending_action(&mut app, &terminal, "action");

        terminal.update(&mut app, |view, ctx| {
            view.deny_agent_action(&approval(conversation_id, "action"), ctx);
        });

        assert_eq!(pending_id(&app, &terminal, conversation_id), None);
    });
}

#[test]
fn an_action_no_block_shows_is_left_for_the_user_to_review() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let terminal = add_window_with_terminal(&mut app, None);
        let conversation_id =
            background_conversation_with_pending_action(&mut app, &terminal, "action");

        let is_settled = terminal.update(&mut app, |view, ctx| {
            view.approve_agent_action(&approval(conversation_id, "action"), ctx)
        });

        assert!(!is_settled);
        assert_eq!(
            pending_id(&app, &terminal, conversation_id),
            Some(AIAgentActionId::from("action".to_owned()))
        );
    });
}
