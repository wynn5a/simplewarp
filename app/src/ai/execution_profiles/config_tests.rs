use schemars::JsonSchema as _;
use settings_value::SettingsValue as _;

use super::*;

#[test]
fn context_window_limit_schema_has_description() {
    let mut generator = schemars::SchemaGenerator::default();
    let schema = ExecutionProfileFile::json_schema(&mut generator);
    let value = schemars::Schema::to_value(schema);
    let props = value
        .pointer("/properties/context_window_limit")
        .expect("context_window_limit should be a property");
    let description = props
        .get("description")
        .and_then(|d| d.as_str())
        .expect("context_window_limit should have a description");
    assert!(
        description.contains("model-dependent"),
        "description should mention model-dependent range, got: {description}"
    );
    assert!(
        description.contains("custom-endpoint"),
        "description should say where a custom-endpoint model's window is set, got: {description}"
    );
}

#[test]
fn file_collection_round_trips_multiple_profiles() {
    let mut config = ExecutionProfilesConfig::default();
    let custom_id = ExecutionProfileId::parse("code-review").unwrap();
    let custom = AIExecutionProfile {
        name: "Code Review".to_string(),
        apply_code_diffs: ActionPermission::AlwaysAllow,
        command_allowlist: vec![
            AgentModeCommandExecutionPredicate::new_regex("git status").unwrap(),
        ],
        mcp_allowlist: vec![uuid::Uuid::new_v4()],
        base_model: Some(LLMId::from("model-id")),
        ..Default::default()
    };
    config.insert(custom_id.clone(), custom.clone());

    let file_value = config.to_file_value();
    assert_eq!(
        file_value["code-review"]["apply_code_diffs"],
        "always_allow"
    );
    assert_eq!(
        file_value["code-review"]["command_allowlist"][0],
        "git status"
    );

    let decoded = ExecutionProfilesConfig::from_file_value(&file_value).unwrap();
    assert_eq!(decoded.profile(&custom_id), Some(&custom));
}

#[test]
fn file_collection_ignores_keys_of_removed_permissions() {
    // Profile files written before child agents, web search and computer use were removed still
    // carry their keys; they must keep loading.
    let file_value = serde_json::json!({
        "default": {
            "name": "Default",
            "apply_code_diffs": "always_allow",
            "run_agents": "always_ask",
            "ask_user_question": "ask_except_in_auto_approve",
            "web_search_enabled": true,
            "computer_use": "always_ask",
        }
    });

    let decoded = ExecutionProfilesConfig::from_file_value(&file_value).unwrap();
    let profile = decoded
        .profile(&ExecutionProfileId::default_profile())
        .expect("profile should load");
    assert_eq!(profile.apply_code_diffs, ActionPermission::AlwaysAllow);
}

#[test]
fn file_collection_rejects_invalid_values_as_a_unit() {
    for value in [
        serde_json::json!({"custom": {"name": "Missing default"}}),
        serde_json::json!({"default": {}, "invalid key": {}}),
        serde_json::json!({
            "default": {},
            "custom": {"command_allowlist": ["("]}
        }),
    ] {
        assert_eq!(ExecutionProfilesConfig::from_file_value(&value), None);
    }
}

fn profiles_named(names: &[(&str, &str)]) -> ExecutionProfilesConfig {
    let mut config = ExecutionProfilesConfig::default();
    for (id, name) in names {
        config.insert(
            ExecutionProfileId::parse(*id).expect("test id should be valid"),
            AIExecutionProfile {
                name: name.to_string(),
                ..Default::default()
            },
        );
    }
    config
}

fn id(value: &str) -> ExecutionProfileId {
    ExecutionProfileId::parse(value).expect("test id should be valid")
}

#[test]
fn resolve_matches_an_exact_id() {
    let config = profiles_named(&[("profile-a", "Reviewer")]);
    assert_eq!(config.resolve("profile-a"), Ok(id("profile-a")));
    assert_eq!(
        config.resolve("default"),
        Ok(ExecutionProfileId::default_profile())
    );
}

#[test]
fn resolve_matches_a_unique_name_case_insensitively() {
    let config = profiles_named(&[("profile-a", "Reviewer"), ("profile-b", "Builder")]);
    assert_eq!(config.resolve("reviewer"), Ok(id("profile-a")));
    assert_eq!(config.resolve("  BUILDER "), Ok(id("profile-b")));
    // The default profile always displays as "Default".
    assert_eq!(
        config.resolve("Default"),
        Ok(ExecutionProfileId::default_profile())
    );
}

#[test]
fn resolve_prefers_an_id_over_a_name() {
    let config = profiles_named(&[("profile-a", "profile-b"), ("profile-b", "Other")]);
    assert_eq!(config.resolve("profile-b"), Ok(id("profile-b")));
}

#[test]
fn resolve_rejects_an_ambiguous_name() {
    let config = profiles_named(&[("profile-a", "Same"), ("profile-b", "same")]);
    assert_eq!(
        config.resolve("Same"),
        Err(ProfileLookupError::AmbiguousName {
            name: "Same".to_string(),
            ids: vec![id("profile-a"), id("profile-b")],
        })
    );
}

#[test]
fn resolve_reports_an_unknown_reference() {
    let config = profiles_named(&[("profile-a", "Reviewer")]);
    assert_eq!(
        config.resolve("Unsynced"),
        Err(ProfileLookupError::NotFound("Unsynced".to_string()))
    );
}
