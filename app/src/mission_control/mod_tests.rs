use std::cell::Cell;
use std::rc::Rc;

use warp_multi_agent_api::message::{AgentOutput, Message, UserQuery};
use warpui::App;
use warpui::windowing::state::ApplicationStage;

use super::*;
use crate::ai::blocklist::agent_view::AgentViewEntryOrigin;
use crate::terminal::program_status::{ReportSource, protocol};
use crate::test_util::ai_agent_tasks::{create_api_task, create_message};
use crate::workspace::Workspace;
use crate::workspace::view::tests::{initialize_app, mock_workspace};

struct Harness {
    workspace: ViewHandle<Workspace>,
    model: ModelHandle<MissionControlModel>,
    changes: Rc<Cell<usize>>,
}

fn setup(app: &mut App) -> Harness {
    initialize_app(app);
    let model = MissionControlModel::handle(app);
    let changes = Rc::new(Cell::new(0));
    let counter = changes.clone();
    app.update(|ctx| {
        ctx.subscribe_to_model(&model, move |_, event, _| {
            let MissionControlEvent::Changed = event;
            counter.set(counter.get() + 1);
        });
    });
    let workspace = mock_workspace(app);
    workspace.update(app, |workspace, ctx| workspace.add_terminal_tab(false, ctx));
    Harness {
        workspace,
        model,
        changes,
    }
}

impl Harness {
    /// The terminals of every tab, in tab order.
    fn terminals(&self, app: &App) -> Vec<EntityId> {
        app.read(|ctx| {
            self.workspace
                .as_ref(ctx)
                .tab_views()
                .flat_map(|pane_group| pane_group.as_ref(ctx).terminal_views(ctx))
                .map(|terminal| terminal.id())
                .collect()
        })
    }

    fn states(&self, app: &App) -> Vec<(EntityId, CardState)> {
        self.model.read(app, |model, _| {
            model
                .cards()
                .iter()
                .map(|card| (card.terminal_view_id, card.state))
                .collect()
        })
    }
}

fn report(app: &mut App, terminal_view_id: EntityId, state: &str) {
    let report = protocol::parse(format!("state={state}").as_bytes()).unwrap();
    ProgramStatusModel::handle(app).update(app, |model, ctx| {
        model.apply_report(terminal_view_id, report, ReportSource::Osc7501, ctx);
    });
}

fn restore_conversation(
    app: &mut App,
    terminal_view_id: EntityId,
    query: &str,
) -> AIConversationId {
    let id = AIConversationId::new();
    let mut message = create_message("message", "root");
    message.message = Some(Message::UserQuery(UserQuery {
        query: query.to_owned(),
        ..Default::default()
    }));
    let mut reply = create_message("reply", "root");
    reply.message = Some(Message::AgentOutput(AgentOutput {
        text: "Fixed".to_owned(),
    }));
    let task = create_api_task("root", vec![message, reply]);
    let conversation = AIConversation::new_restored(id, vec![task], None).unwrap();
    BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
        history.restore_conversations(terminal_view_id, vec![conversation], ctx);
        history.set_active_conversation_id(id, terminal_view_id, ctx);
    });
    id
}

fn start_conversation(app: &mut App, terminal_view_id: EntityId, query: &str) -> AIConversationId {
    let id = restore_conversation(app, terminal_view_id, query);
    set_status(app, terminal_view_id, id, ConversationStatus::InProgress);
    id
}

fn set_status(
    app: &mut App,
    terminal_view_id: EntityId,
    conversation_id: AIConversationId,
    status: ConversationStatus,
) {
    BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
        history.update_conversation_status(terminal_view_id, conversation_id, status, ctx);
    });
}

#[test]
fn native_conversation_moves_through_the_columns() {
    App::test((), |mut app| async move {
        let harness = setup(&mut app);
        let terminal = harness.terminals(&app)[0];

        let conversation = start_conversation(&mut app, terminal, "Fix\nthe bug");
        assert!(harness.states(&app) == [(terminal, CardState::Working)]);
        harness.model.read(&app, |model, _| {
            assert_eq!(model.cards()[0].title, "Fix the bug");
            assert_eq!(model.cards()[0].source_name, "SimpleWarp agent");
        });

        set_status(&mut app, terminal, conversation, ConversationStatus::Error);
        assert!(harness.states(&app) == [(terminal, CardState::Failed)]);
        harness
            .model
            .read(&app, |model, _| assert_eq!(model.needs_you_count(), 1));

        harness.model.update(&mut app, |model, ctx| {
            model.dismiss_failed(terminal, ctx);
        });
        assert!(harness.states(&app).is_empty());

        set_status(
            &mut app,
            terminal,
            conversation,
            ConversationStatus::Cancelled,
        );
        assert!(harness.states(&app).is_empty());
    })
}

#[test]
fn cleared_finish_returns_only_with_the_next_completion() {
    App::test((), |mut app| async move {
        let harness = setup(&mut app);
        let terminal = harness.terminals(&app)[0];
        let conversation = start_conversation(&mut app, terminal, "Fix the bug");

        set_status(
            &mut app,
            terminal,
            conversation,
            ConversationStatus::Success,
        );
        assert!(harness.states(&app) == [(terminal, CardState::Finished)]);
        harness.model.update(&mut app, |model, ctx| {
            model.dismiss_finished(terminal, ctx);
            assert!(model.cards().is_empty());
        });
        harness
            .model
            .update(&mut app, |model, ctx| model.refresh(ctx));
        assert!(harness.states(&app).is_empty());

        BlocklistAIHistoryModel::handle(&app).update(&mut app, |history, ctx| {
            for status in [ConversationStatus::InProgress, ConversationStatus::Success] {
                history.update_conversation_status(terminal, conversation, status, ctx);
            }
        });
        assert!(harness.states(&app) == [(terminal, CardState::Finished)]);
    })
}

#[test]
fn restored_conversation_has_a_card_only_while_its_terminal_shows_it() {
    App::test((), |mut app| async move {
        let harness = setup(&mut app);
        let terminal = harness.terminals(&app)[0];
        let id = restore_conversation(&mut app, terminal, "Fix the bug");
        assert!(harness.states(&app).is_empty());

        let view = app
            .read(live_terminals)
            .into_iter()
            .map(|(_, view)| view)
            .find(|view| view.id() == terminal)
            .unwrap();
        view.update(&mut app, |view, ctx| {
            view.enter_agent_view_for_conversation(
                None,
                AgentViewEntryOrigin::RestoreExistingConversation,
                id,
                ctx,
            );
        });
        assert!(harness.states(&app) == [(terminal, CardState::Finished)]);

        set_status(&mut app, terminal, id, ConversationStatus::InProgress);
        assert!(harness.states(&app) == [(terminal, CardState::Working)]);
    })
}

#[test]
fn closing_a_tab_removes_its_card() {
    App::test((), |mut app| async move {
        let harness = setup(&mut app);
        let terminals = harness.terminals(&app);
        assert!(terminals.len() >= 2);
        let last = *terminals.last().unwrap();
        report(&mut app, terminals[0], "blocked");
        report(&mut app, last, "working");
        assert_eq!(harness.states(&app).len(), 2);

        harness.workspace.update(&mut app, |workspace, ctx| {
            let last_tab = workspace.tab_views().count() - 1;
            workspace.close_tabs(std::iter::once(last_tab), true, true, ctx);
        });
        assert!(harness.states(&app) == [(terminals[0], CardState::Blocked)]);
    })
}

#[test]
fn changed_is_emitted_only_for_visible_changes() {
    App::test((), |mut app| async move {
        let harness = setup(&mut app);
        let terminal = harness.terminals(&app)[0];
        report(&mut app, terminal, "working");
        let changes = harness.changes.get();
        assert!(changes > 0);

        report(&mut app, terminal, "working");
        // Refreshing while the workspace is being updated must not lose its terminals.
        harness.workspace.update(&mut app, |_, ctx| {
            MissionControlModel::handle(ctx).update(ctx, |model, ctx| model.refresh(ctx));
        });
        assert_eq!(harness.changes.get(), changes);
        assert!(harness.states(&app) == [(terminal, CardState::Working)]);
    })
}

#[test]
fn looking_at_a_finished_terminal_keeps_its_card() {
    App::test((), |mut app| async move {
        let harness = setup(&mut app);
        let terminals = harness.terminals(&app);
        let window_id = app.read(|ctx| harness.workspace.window_id(ctx));
        app.update(|ctx| {
            WindowManager::handle(ctx).update(ctx, |windows, _| {
                windows.overwrite_for_test(ApplicationStage::Active, Some(window_id));
            });
        });
        report(&mut app, terminals[0], "done");
        assert!(harness.states(&app) == [(terminals[0], CardState::Finished)]);

        harness.workspace.update(&mut app, |workspace, ctx| {
            workspace.activate_tab(0, ctx);
        });
        assert!(harness.states(&app) == [(terminals[0], CardState::Finished)]);

        report(&mut app, terminals[0], "working");
        report(&mut app, terminals[0], "done");
        assert!(harness.states(&app) == [(terminals[0], CardState::Finished)]);
    })
}
