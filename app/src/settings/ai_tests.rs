use settings::schema::SettingSchemaEntry;
use settings::{Setting, SettingSurfaces, SettingsMode};
use warpui::{App, SingletonEntity};

use super::*;
use crate::test_util::settings::initialize_settings_for_tests;

#[test]
fn auto_approve_denylist_bypass_defaults_on_and_is_available_in_gui_settings() {
    let setting = AutoApproveBypassesCommandDenylist::new(None);
    assert!(*setting.value());
    assert_eq!(
        AutoApproveBypassesCommandDenylist::toml_path(),
        Some("agents.warp_agent.other.auto_approve_bypasses_command_denylist")
    );

    let entry = inventory::iter::<SettingSchemaEntry>
        .into_iter()
        .find(|entry| {
            entry.hierarchy == Some("agents.warp_agent.other")
                && entry.storage_key == "auto_approve_bypasses_command_denylist"
        })
        .expect("expected auto-approve denylist bypass schema entry");
    let surfaces: SettingSurfaces = (entry.surfaces_fn)();
    assert!(surfaces.includes(SettingsMode::Gui));
}

#[test]
fn compaction_settings_default_to_the_approved_values() {
    assert!(*AutoCompactionEnabled::new(None).value());
    assert_eq!(*CompactionContextWindow::new(None).value(), None);
    assert_eq!(*CompactionReserveTokens::new(None).value(), 16_384);
    assert_eq!(*CompactionKeepRecentTokens::new(None).value(), 20_000);
    assert_eq!(
        AutoCompactionEnabled::toml_path(),
        Some("agents.warp_agent.context.auto_compaction_enabled")
    );
}

#[test]
fn steer_is_the_default_submission_mode_and_retries_are_on() {
    assert_eq!(PromptSubmissionMode::default(), PromptSubmissionMode::Steer);
    assert!(*AutoRetryEnabled::new(None).value());
    assert_eq!(
        AutoRetryEnabled::toml_path(),
        Some("agents.warp_agent.other.auto_retry_enabled")
    );
}

#[test]
fn agent_memory_writes_ask_by_default() {
    assert!(!*AgentMemoryAutoApprove::new(None).value());
    assert!(*MemoryEnabled::new(None).value());
    assert_eq!(
        AgentMemoryAutoApprove::toml_path(),
        Some("agents.knowledge.agent_memory_auto_approve")
    );
}

// ToolbarCommandMap Tests

#[test]
fn test_toolbar_command_map_deserialize_from_map() {
    let json = serde_json::json!({
        "^claude": "Claude",
        "^gemini": "Gemini",
        "^codex": ""
    });
    let map: ToolbarCommandMap = serde_json::from_value(json).unwrap();
    assert_eq!(map.0.len(), 3);
    assert_eq!(map.0["^claude"], "Claude");
    assert_eq!(map.0["^gemini"], "Gemini");
    assert_eq!(map.0["^codex"], "");
}

#[test]
fn test_toolbar_command_map_deserialize_from_legacy_vec() {
    let json = serde_json::json!(["^claude", "^gemini", "^custom"]);
    let map: ToolbarCommandMap = serde_json::from_value(json).unwrap();
    assert_eq!(map.0.len(), 3);
    // Legacy vec format should assign empty agent values.
    for (_, agent) in map.0.iter() {
        assert_eq!(agent, "");
    }
    let keys: Vec<_> = map.0.keys().collect();
    assert_eq!(keys, vec!["^claude", "^gemini", "^custom"]);
}

#[test]
fn test_toolbar_command_map_from_file_value_map_format() {
    use settings_value::SettingsValue;

    let value = serde_json::json!({
        "^claude": "Claude",
        "^amp": "Amp"
    });
    let map = ToolbarCommandMap::from_file_value(&value).unwrap();
    assert_eq!(map.0.len(), 2);
    assert_eq!(map.0["^claude"], "Claude");
    assert_eq!(map.0["^amp"], "Amp");
}

#[test]
fn test_toolbar_command_map_from_file_value_legacy_array() {
    use settings_value::SettingsValue;

    // Patterns are intentionally non-alphabetical to verify insertion order is preserved.
    let value = serde_json::json!(["^zebra", "^alpha", "^middle"]);
    let map = ToolbarCommandMap::from_file_value(&value).unwrap();
    assert_eq!(map.0.len(), 3);
    assert_eq!(map.0["^zebra"], "");
    assert_eq!(map.0["^alpha"], "");
    assert_eq!(map.0["^middle"], "");
    let keys: Vec<_> = map.0.keys().collect();
    assert_eq!(keys, vec!["^zebra", "^alpha", "^middle"]);
}

#[test]
fn test_toolbar_command_map_from_file_value_invalid() {
    use settings_value::SettingsValue;

    let value = serde_json::json!(42);
    assert!(ToolbarCommandMap::from_file_value(&value).is_none());
}

#[test]
fn test_toolbar_command_map_roundtrip() {
    use settings_value::SettingsValue;

    let mut inner = IndexMap::new();
    inner.insert("^claude".to_string(), "Claude".to_string());
    inner.insert("^custom".to_string(), String::new());
    let original = ToolbarCommandMap::new(inner);

    let file_value = original.to_file_value();
    let restored = ToolbarCommandMap::from_file_value(&file_value).unwrap();
    assert_eq!(original, restored);
}

#[test]
fn test_toolbar_command_map_matched_agent() {
    App::test((), |mut app| async move {
        initialize_settings_for_tests(&mut app);

        let mut map = IndexMap::new();
        map.insert("^claude".to_string(), "Claude".to_string());
        map.insert("^gemini".to_string(), "Gemini".to_string());
        map.insert("^custom-tool".to_string(), String::new());

        AISettings::handle(&app).update(&mut app, |settings, ctx| {
            report_if_error!(
                settings
                    .cli_agent_footer_enabled_commands
                    .set_value(ToolbarCommandMap::new(map), ctx)
            );
        });

        app.read(|ctx| {
            let agent = CompiledCommandsForCodingAgentToolbar::matched_agent(ctx, "claude chat");
            assert_eq!(agent, Some(CLIAgent::Claude));

            let agent = CompiledCommandsForCodingAgentToolbar::matched_agent(ctx, "gemini ask");
            assert_eq!(agent, Some(CLIAgent::Gemini));

            let agent =
                CompiledCommandsForCodingAgentToolbar::matched_agent(ctx, "custom-tool --flag");
            assert_eq!(agent, Some(CLIAgent::Unknown));

            let agent =
                CompiledCommandsForCodingAgentToolbar::matched_agent(ctx, "unmatched-command");
            assert_eq!(agent, None);
        });
    });
}

#[test]
fn ai_autodetection_defaults_to_opt_in() {
    App::test((), |mut app| async move {
        initialize_settings_for_tests(&mut app);

        AISettings::handle(&app).read(&app, |settings, _| {
            // NLD is opt-in: a fresh user who never touched the setting has it off.
            // This fails before the default flip (default was `true`) and passes after.
            assert!(!*settings.ai_autodetection_enabled_internal.value());
            // AI is enabled by default, so the getter reflects the opt-in setting
            // rather than a disabled-AI state.
            assert!(settings.is_any_ai_enabled());
            assert!(!settings.is_ai_autodetection_enabled());
        });
    });
}

#[test]
fn ai_autodetection_setting_can_be_toggled_on_and_off() {
    App::test((), |mut app| async move {
        initialize_settings_for_tests(&mut app);

        AISettings::handle(&app).update(&mut app, |settings, ctx| {
            settings
                .ai_autodetection_enabled_internal
                .set_value(true, ctx)
                .unwrap();
        });
        AISettings::handle(&app).read(&app, |settings, _| {
            assert!(*settings.ai_autodetection_enabled_internal.value());
            assert!(settings.is_ai_autodetection_enabled());
        });

        AISettings::handle(&app).update(&mut app, |settings, ctx| {
            settings
                .ai_autodetection_enabled_internal
                .set_value(false, ctx)
                .unwrap();
        });
        AISettings::handle(&app).read(&app, |settings, _| {
            assert!(!*settings.ai_autodetection_enabled_internal.value());
            assert!(!settings.is_ai_autodetection_enabled());
        });
    });
}

#[test]
fn persisted_cloud_agent_default_session_mode_loads_and_falls_back_to_terminal() {
    use settings_value::SettingsValue;

    let mode = DefaultSessionMode::from_file_value(&serde_json::json!("cloud_agent"));
    assert_eq!(mode, Some(DefaultSessionMode::CloudAgent));

    App::test((), |mut app| async move {
        initialize_settings_for_tests(&mut app);

        AISettings::handle(&app).update(&mut app, |settings, ctx| {
            settings
                .default_session_mode_internal
                .set_value(DefaultSessionMode::CloudAgent, ctx)
                .unwrap();
        });
        AISettings::handle(&app).read(&app, |settings, _| {
            assert_eq!(
                settings.default_session_mode(),
                DefaultSessionMode::Terminal
            );
        });
    });
}
