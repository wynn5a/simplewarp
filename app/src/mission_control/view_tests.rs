use instant::Instant;
use pathfinder_geometry::vector::vec2f;
use warpui::platform::WindowStyle;
use warpui::scene::Scene;
use warpui::{App, WindowId};

use super::*;
use crate::ai::agent::AIAgentActionId;
use crate::ai::agent::conversation::AIConversationId;
use crate::mission_control::button::{badge_text, tooltip_text};
use crate::mission_control::card_view::{age_text, card_buttons};
use crate::mission_control::{CardSource, PendingApproval};
use crate::terminal::CLIAgent;
use crate::test_util::terminal::initialize_app_for_terminal_view;

fn card(state: CardState, source: CardSource) -> Card {
    Card {
        terminal_view_id: EntityId::new(),
        window_id: WindowId::new(),
        source,
        state,
        title: "Fix the flaky test".to_string(),
        source_name: "Claude Code".to_string(),
        message: None,
        detail: None,
        approval: None,
        since: Instant::now(),
    }
}

fn native(conversation_id: AIConversationId) -> CardSource {
    CardSource::NativeAgent { conversation_id }
}

fn cli() -> CardSource {
    CardSource::CliAgent {
        agent: CLIAgent::Claude,
    }
}

fn approval(conversation_id: AIConversationId, id: &str, can_approve: bool) -> PendingApproval {
    PendingApproval {
        conversation_id,
        action_id: AIAgentActionId::from(id.to_string()),
        can_approve,
    }
}

#[test]
fn age_uses_the_largest_whole_unit() {
    let age = |seconds| age_text(Duration::from_secs(seconds));
    assert_eq!(age(0), "<1m");
    assert_eq!(age(59), "<1m");
    assert_eq!(age(60), "1m");
    assert_eq!(age(3_599), "59m");
    assert_eq!(age(3_600), "1h");
    assert_eq!(age(86_399), "23h");
    assert_eq!(age(86_400), "1d");
}

#[test]
fn badge_is_hidden_at_zero_and_capped() {
    assert_eq!(badge_text(0), None);
    assert_eq!(badge_text(1).as_deref(), Some("1"));
    assert_eq!(badge_text(99).as_deref(), Some("99"));
    assert_eq!(badge_text(100).as_deref(), Some("99+"));
}

#[test]
fn tooltip_counts_only_columns_with_cards() {
    assert_eq!(tooltip_text(&[]), "Mission Control");
    assert_eq!(
        tooltip_text(&[
            card(CardState::Blocked, cli()),
            card(CardState::Failed, cli()),
            card(CardState::Finished, cli()),
        ]),
        "Mission Control: 2 need you, 1 finished"
    );
    assert_eq!(
        tooltip_text(&[
            card(CardState::Failed, cli()),
            card(CardState::Working, cli())
        ]),
        "Mission Control: 1 needs you, 1 working"
    );
}

#[test]
fn approve_needs_an_approval_shown_in_full() {
    let id = AIConversationId::new();
    let mut blocked = card(CardState::Blocked, native(id));
    assert_eq!(card_buttons(&blocked), [CardButton::OpenTab]);

    let full = approval(id, "a", true);
    blocked.approval = Some(full.clone());
    assert_eq!(
        card_buttons(&blocked),
        [
            CardButton::Approve(full.clone()),
            CardButton::Deny(full),
            CardButton::OpenTab
        ]
    );

    let partial = approval(id, "a", false);
    blocked.approval = Some(partial.clone());
    assert_eq!(
        card_buttons(&blocked),
        [CardButton::Deny(partial), CardButton::OpenTab]
    );
}

#[test]
fn only_native_failures_can_be_retried() {
    let id = AIConversationId::new();
    assert_eq!(
        card_buttons(&card(CardState::Failed, native(id))),
        [CardButton::Retry(id), CardButton::OpenTab]
    );
    for source in [cli(), CardSource::Program] {
        assert_eq!(
            card_buttons(&card(CardState::Failed, source)),
            [CardButton::OpenTab]
        );
    }
}

#[test]
fn only_finished_cards_can_be_cleared() {
    assert_eq!(
        card_buttons(&card(CardState::Working, cli())),
        [CardButton::OpenTab]
    );
    assert_eq!(
        card_buttons(&card(CardState::Finished, cli())),
        [CardButton::OpenTab, CardButton::Clear]
    );
}

#[test]
fn selection_follows_the_columns_and_stops_at_the_ends() {
    let cards = [
        card(CardState::Finished, cli()),
        card(CardState::Working, cli()),
        card(CardState::Failed, cli()),
    ];
    let ids = display_order(&cards);
    assert_eq!(
        ids,
        [
            cards[2].terminal_view_id,
            cards[1].terminal_view_id,
            cards[0].terminal_view_id
        ]
    );

    assert_eq!(next_selection(&ids, None, Step::Next), Some(ids[0]));
    assert_eq!(next_selection(&ids, None, Step::Previous), Some(ids[2]));
    assert_eq!(next_selection(&ids, Some(ids[0]), Step::Next), Some(ids[1]));
    assert_eq!(next_selection(&ids, Some(ids[2]), Step::Next), Some(ids[2]));
    assert_eq!(
        next_selection(&ids, Some(ids[0]), Step::Previous),
        Some(ids[0])
    );
    assert_eq!(next_selection(&[], None, Step::Next), None);
}

fn set_cards(app: &mut App, cards: Vec<Card>) {
    MissionControlModel::handle(app).update(app, |model, ctx| {
        model.cards = cards;
        ctx.emit(MissionControlEvent::Changed);
    });
}

/// Lays out and paints the window, returning how many rects were drawn.
fn build_scene(app: &mut App, window_id: WindowId, width: f32, height: f32) -> usize {
    app.update(|ctx| {
        let presenter = ctx.presenter(window_id).expect("presenter should exist");
        let mut presenter = presenter.borrow_mut();
        let scene: std::rc::Rc<Scene> = presenter.build_scene(vec2f(width, height), 1., None, ctx);
        scene.layers().map(|layer| layer.rects.len()).sum()
    })
}

#[test]
fn page_lays_out_at_every_width_and_drops_cards_that_leave() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        app.add_singleton_model(MissionControlModel::new);
        let (window_id, view) = app.add_window(WindowStyle::NotStealFocus, MissionControlView::new);
        build_scene(&mut app, window_id, 1200., 800.);

        let id = AIConversationId::new();
        let mut blocked = card(CardState::Blocked, native(id));
        blocked.message = Some("Wants to run a command".to_string());
        blocked.detail = Some("echo hello\n".repeat(200));
        blocked.approval = Some(approval(id, "a", true));
        let blocked_id = blocked.terminal_view_id;
        let mut cards = vec![blocked, card(CardState::Failed, native(id))];
        cards.extend((0..20).map(|_| card(CardState::Working, cli())));
        cards.push(card(CardState::Finished, CardSource::Program));
        let last_working_id = cards[21].terminal_view_id;
        set_cards(&mut app, cards.clone());

        view.update(&mut app, |view, ctx| {
            view.on_open(ctx);
            view.select(last_working_id, ctx);
            assert_eq!(view.card_uis.len(), cards.len());
            assert_eq!(view.selected, Some(last_working_id));
        });
        for width in [1600., 1200., 700., 320.] {
            assert!(build_scene(&mut app, window_id, width, 600.) > 0);
        }
        view.read(&app, |view, _| {
            assert!(view.scroll.working.scroll_start().as_f32() > 0.);
            assert!(view.scroll.stacked.scroll_start().as_f32() > 0.);
        });

        cards.retain(|card| card.terminal_view_id == blocked_id);
        set_cards(&mut app, cards);
        view.update(&mut app, |view, ctx| {
            assert_eq!(view.card_uis.len(), 1);
            assert_eq!(view.selected, None);
            view.on_close(ctx);
            assert!(view.age_timer.is_none());
        });
    })
}
