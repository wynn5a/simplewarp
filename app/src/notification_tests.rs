use super::*;

#[test]
fn agent_context_survives_a_round_trip() {
    let window_id = WindowId::new();
    let terminal_view_id = EntityId::new();
    let payload = serde_json::to_string(&NotificationContext::Agent {
        window_id,
        terminal_view_id,
    })
    .unwrap();

    match serde_json::from_str(&payload).unwrap() {
        NotificationContext::Agent {
            window_id: parsed_window_id,
            terminal_view_id: parsed_terminal_view_id,
        } => {
            assert_eq!(parsed_window_id, window_id);
            assert_eq!(parsed_terminal_view_id, terminal_view_id);
        }
        NotificationContext::BlockOrigin { .. } => panic!("expected an agent context"),
    }
}

#[test]
fn block_contexts_sent_before_agent_contexts_existed_still_parse() {
    let payload = r#"{"BlockOrigin":{"window_id":3,"pane_group_id":7,"pane_id":{"pane_type":"Terminal","pane_view_id":11}}}"#;

    let context: NotificationContext = serde_json::from_str(payload).unwrap();

    assert!(matches!(context, NotificationContext::BlockOrigin { .. }));
    assert_eq!(serde_json::to_string(&context).unwrap(), payload);
}
