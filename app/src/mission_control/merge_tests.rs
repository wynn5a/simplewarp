use std::time::Duration;

use super::*;

fn input<'a>(terminal: usize) -> TerminalInput<'a> {
    TerminalInput {
        terminal_view_id: EntityId::from_usize(terminal),
        window_id: WindowId::from_usize(1),
        is_focused: false,
        directory: Some("repo".to_owned()),
        native: None,
        cli: None,
        program: None,
    }
}

fn native(conversation_id: AIConversationId, status: ConversationStatus) -> NativeInput {
    NativeInput {
        conversation_id,
        status,
        is_restored: false,
        title: Some("Fix the bug".to_owned()),
        outcome: None,
        pending_action: None,
    }
}

fn native_terminal<'a>(terminal: usize, status: ConversationStatus) -> TerminalInput<'a> {
    TerminalInput {
        native: Some(native(AIConversationId::new(), status)),
        ..input(terminal)
    }
}

fn blocked() -> ConversationStatus {
    ConversationStatus::Blocked {
        blocked_action: "ls".to_owned(),
    }
}

fn cli<'a>(
    status: &'a CLIAgentSessionStatus,
    context: &'a CLIAgentSessionContext,
    is_plugin_backed: bool,
) -> CliInput<'a> {
    CliInput {
        agent: CLIAgent::Claude,
        is_plugin_backed,
        status,
        context,
    }
}

fn record(state: ProgramState) -> ProgramStatusRecord {
    ProgramStatusRecord {
        state,
        kind: None,
        progress: None,
        app: Some("deploy".to_owned()),
        title: None,
        message: None,
    }
}

fn merge_one(tracker: &mut Tracker, input: TerminalInput) -> Option<Card> {
    let mut cards = tracker.merge(&[input], Instant::now());
    assert!(cards.len() <= 1);
    cards.pop()
}

#[test]
fn several_reports_from_one_terminal_make_one_card_by_precedence() {
    let context = CLIAgentSessionContext::default();
    let failed = CLIAgentSessionStatus::Failed {
        error_type: None,
        message: None,
    };
    let program = record(ProgramState::Blocked);
    let all = |status, is_plugin_backed| TerminalInput {
        native: Some(native(AIConversationId::new(), status)),
        cli: Some(cli(&failed, &context, is_plugin_backed)),
        program: Some(&program),
        ..input(1)
    };

    let card = merge_one(&mut Tracker::default(), all(blocked(), true)).unwrap();
    assert!(matches!(card.source, CardSource::NativeAgent { .. }));

    let card = merge_one(
        &mut Tracker::default(),
        all(ConversationStatus::Success, true),
    )
    .unwrap();
    assert!(
        card.source
            == CardSource::CliAgent {
                agent: CLIAgent::Claude
            }
    );
    assert!(card.state == CardState::Failed);

    let card = merge_one(
        &mut Tracker::default(),
        all(ConversationStatus::Success, false),
    )
    .unwrap();
    assert!(card.state == CardState::Blocked);
}

#[test]
fn detected_cli_agent_is_only_ever_working() {
    let context = CLIAgentSessionContext::default();
    let status = CLIAgentSessionStatus::Blocked { message: None };
    let card = merge_one(
        &mut Tracker::default(),
        TerminalInput {
            cli: Some(cli(&status, &context, false)),
            ..input(1)
        },
    )
    .unwrap();
    assert!(card.state == CardState::Working);
    assert_eq!(card.message.as_deref(), Some("Running"));
    assert!(card.approval.is_none());
}

#[test]
fn native_statuses_map_to_states() {
    let state = |status| {
        merge_one(&mut Tracker::default(), native_terminal(1, status)).map(|card| card.state)
    };
    assert!(state(ConversationStatus::InProgress) == Some(CardState::Working));
    assert!(state(ConversationStatus::TransientError) == Some(CardState::Working));
    assert!(state(ConversationStatus::Error) == Some(CardState::Failed));
    assert!(state(ConversationStatus::Success) == Some(CardState::Finished));
    assert!(state(blocked()) == Some(CardState::Blocked));
    assert!(state(ConversationStatus::Cancelled).is_none());
}

#[test]
fn restored_outcomes_have_no_card() {
    for status in [ConversationStatus::Success, ConversationStatus::Error] {
        let mut terminal = native_terminal(1, status);
        terminal.native.as_mut().unwrap().is_restored = true;
        assert!(merge_one(&mut Tracker::default(), terminal).is_none());
    }
}

#[test]
fn cards_are_sorted_by_column_and_time_and_only_needy_ones_count() {
    let mut tracker = Tracker::default();
    let start = Instant::now();
    let statuses = [
        ConversationStatus::Success,
        ConversationStatus::Success,
        ConversationStatus::InProgress,
        ConversationStatus::InProgress,
        ConversationStatus::Error,
        blocked(),
        blocked(),
    ];
    let conversations = statuses.map(|status| (AIConversationId::new(), status));
    let mut cards = Vec::new();
    for count in 1..=conversations.len() {
        let inputs = conversations[..count]
            .iter()
            .enumerate()
            .map(|(terminal, (id, status))| TerminalInput {
                native: Some(native(*id, status.clone())),
                ..input(terminal)
            })
            .collect::<Vec<_>>();
        cards = tracker.merge(&inputs, start + Duration::from_secs(count as u64));
    }
    let order = cards
        .iter()
        .map(|card| card.terminal_view_id)
        .collect::<Vec<_>>();
    assert_eq!(order, [5, 6, 4, 2, 3, 1, 0].map(EntityId::from_usize));
    assert_eq!(needs_you_count(&cards), 3);
}

#[test]
fn acknowledged_finish_stays_hidden_until_the_next_one() {
    let mut tracker = Tracker::default();
    let id = AIConversationId::new();
    let terminal = |status| TerminalInput {
        native: Some(native(id, status)),
        ..input(1)
    };
    let terminal_view_id = EntityId::from_usize(1);

    assert!(merge_one(&mut tracker, terminal(ConversationStatus::Success)).is_some());
    tracker.acknowledge(terminal_view_id, CardState::Finished);
    assert!(merge_one(&mut tracker, terminal(ConversationStatus::Success)).is_none());

    // The whole next run fits between two rebuilds.
    tracker.note_running(terminal_view_id, Origin::Native(id));
    assert!(merge_one(&mut tracker, terminal(ConversationStatus::Success)).is_some());
}

#[test]
fn finishing_in_the_focused_terminal_counts_as_seen_but_failing_does_not() {
    let mut tracker = Tracker::default();
    let id = AIConversationId::new();
    let terminal = |status, is_focused| TerminalInput {
        native: Some(native(id, status)),
        is_focused,
        ..input(1)
    };
    assert!(merge_one(&mut tracker, terminal(ConversationStatus::Success, true)).is_none());
    assert!(merge_one(&mut tracker, terminal(ConversationStatus::Success, false)).is_none());
    assert!(merge_one(&mut tracker, terminal(ConversationStatus::Error, true)).is_some());
}

#[test]
fn retrying_keeps_the_start_time() {
    let mut tracker = Tracker::default();
    let id = AIConversationId::new();
    let start = Instant::now();
    for (seconds, status) in [
        ConversationStatus::InProgress,
        ConversationStatus::TransientError,
        ConversationStatus::InProgress,
    ]
    .into_iter()
    .enumerate()
    {
        tracker.note_running(EntityId::from_usize(1), Origin::Native(id));
        let terminal = TerminalInput {
            native: Some(native(id, status)),
            ..input(1)
        };
        let cards = tracker.merge(&[terminal], start + Duration::from_secs(seconds as u64));
        assert_eq!(cards[0].since, start);
    }
}

#[test]
fn closed_terminal_drops_out() {
    let mut tracker = Tracker::default();
    assert!(merge_one(&mut tracker, native_terminal(1, blocked())).is_some());
    assert!(tracker.merge(&[], Instant::now()).is_empty());
    assert!(tracker.entries.is_empty());
}

#[test]
fn approval_follows_the_pending_action() {
    let mut terminal = native_terminal(1, blocked());
    let pending = |is_complete| {
        Some(PendingAction {
            id: AIAgentActionId::from("action".to_owned()),
            description: ActionDescription {
                message: "Wants to run".to_owned(),
                detail: Some("ls".to_owned()),
                is_complete,
            },
        })
    };
    terminal.native.as_mut().unwrap().pending_action = pending(true);
    let card = merge_one(&mut Tracker::default(), terminal).unwrap();
    assert_eq!(card.detail.as_deref(), Some("ls"));
    assert!(card.approval.unwrap().can_approve);

    let mut terminal = native_terminal(1, blocked());
    terminal.native.as_mut().unwrap().pending_action = pending(false);
    let card = merge_one(&mut Tracker::default(), terminal).unwrap();
    assert!(!card.approval.unwrap().can_approve);

    let card = merge_one(&mut Tracker::default(), native_terminal(1, blocked())).unwrap();
    assert!(card.approval.is_none());
}

#[test]
fn program_card_names_the_program() {
    let program = record(ProgramState::Blocked);
    let card = merge_one(
        &mut Tracker::default(),
        TerminalInput {
            program: Some(&program),
            ..input(1)
        },
    )
    .unwrap();
    assert!(card.source == CardSource::Program);
    assert_eq!(card.source_name, "deploy");
    assert_eq!(card.title, "repo");
    assert_eq!(card.message.as_deref(), Some("Waiting for input"));

    let idle = record(ProgramState::Idle);
    let terminal = TerminalInput {
        program: Some(&idle),
        ..input(1)
    };
    assert!(merge_one(&mut Tracker::default(), terminal).is_none());
}

#[test]
fn terminal_is_represented_by_its_active_conversation_unless_another_needs_attention() {
    let ids = [AIConversationId::new(), AIConversationId::new()];
    let pick = |active: ConversationStatus, other: ConversationStatus| {
        representative_conversation([
            ConversationCandidate {
                conversation_id: ids[0],
                status: &active,
                is_active: true,
            },
            ConversationCandidate {
                conversation_id: ids[1],
                status: &other,
                is_active: false,
            },
        ])
    };
    assert_eq!(pick(ConversationStatus::Success, blocked()), Some(ids[1]));
    assert_eq!(
        pick(ConversationStatus::InProgress, blocked()),
        Some(ids[0])
    );
    assert_eq!(
        pick(ConversationStatus::Success, ConversationStatus::Error),
        Some(ids[0])
    );
}
