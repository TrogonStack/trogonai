use super::*;
use serde_json::json;

#[test]
fn a_setting_nobody_stated_is_one_trogonai_decided_for_itself() {
    let sources = ConfigSources::new();
    for setting in SourcedSetting::ALL {
        assert_eq!(sources.of(setting), ConfigSource::CompiledDefault);
    }
}

#[test]
fn the_last_layer_to_state_a_setting_is_the_one_that_decided_it() {
    let mut sources = ConfigSources::new();
    sources.state(SourcedSetting::Model, ConfigSource::UserGlobal);
    sources.state(SourcedSetting::Model, ConfigSource::UserWorkspace);

    assert_eq!(sources.of(SourcedSetting::Model), ConfigSource::UserWorkspace);
    assert_eq!(
        sources.of(SourcedSetting::Effort),
        ConfigSource::CompiledDefault,
        "a layer stating one setting says nothing about the others"
    );
}

#[test]
fn every_setting_has_a_slot_of_its_own() {
    let mut sources = ConfigSources::new();
    sources.state_all(SourcedSetting::ALL, ConfigSource::Project);
    for setting in SourcedSetting::ALL {
        assert_eq!(sources.of(setting), ConfigSource::Project);
    }

    for (index, setting) in SourcedSetting::ALL.into_iter().enumerate() {
        let mut one = ConfigSources::new();
        one.state(setting, ConfigSource::ProcessOverride);
        let stated = SourcedSetting::ALL
            .into_iter()
            .filter(|other| one.of(*other) == ConfigSource::ProcessOverride)
            .count();
        assert_eq!(stated, 1, "slot {index} is shared");
    }
}

#[test]
fn every_source_is_reported_as_a_name_of_its_own() {
    let sources = [
        ConfigSource::CompiledDefault,
        ConfigSource::UserGlobal,
        ConfigSource::Project,
        ConfigSource::UserWorkspace,
        ConfigSource::ProcessOverride,
    ];
    let mut labels: Vec<&str> = sources.iter().map(|source| source.label()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), sources.len());
    assert_eq!(ConfigSource::default(), ConfigSource::CompiledDefault);
}

#[test]
fn a_committed_file_stating_something_personal_is_told_which_key_was_dropped() {
    let document = json!({
        "model": "alpha",
        "review_model": "reviewer",
        "permission": { "rules": [] },
        "context_limits": { "skill": 1024 },
    });

    let ignored = ignored_project_profile_settings(&document);

    let keys: Vec<&str> = ignored.iter().filter_map(ConfigDiagnostic::setting_key).collect();
    assert_eq!(keys, ["model", "review_model", "permission", "context_limits"]);
    assert!(ignored.iter().all(|diagnostic| {
        diagnostic.layer() == ConfigLayer::Project
            && diagnostic.cause() == ConfigDiagnosticCause::IgnoredProjectUserOnlySetting
    }));
}

#[test]
fn a_committed_file_stating_only_project_things_is_not_complained_about() {
    let document = json!({ "max_agent_steps": 40, "max_tool_result_bytes": 65536 });
    assert!(ignored_project_profile_settings(&document).is_empty());
}

#[test]
fn a_settings_file_that_is_not_an_object_states_nothing_at_all() {
    assert!(ignored_project_profile_settings(&json!([])).is_empty());
    assert!(!has_legacy_workspace_preferences(&json!([])));
    assert!(!has_legacy_workspace_preferences(&json!({})));
}

#[test]
fn a_workspace_entry_still_holding_a_preference_is_one_nobody_is_reading() {
    assert!(has_legacy_workspace_preferences(&json!({
        "workspaces": { "/tmp/trogonai": { "model": "alpha" } },
    })));
    assert!(has_legacy_workspace_preferences(&json!({
        "workspaces": { "/tmp/trogonai": { "prompt_history": { "enabled": false } } },
    })));
    assert!(has_legacy_workspace_preferences(&json!({
        "workspaces": { "/tmp/trogonai": { "statusLine": { "session": true } } },
    })));
}

#[test]
fn a_workspace_entry_left_behind_empty_is_not_a_preference_anybody_lost() {
    assert!(!has_legacy_workspace_preferences(&json!({
        "workspaces": { "/tmp/trogonai": {} },
    })));
    assert!(!has_legacy_workspace_preferences(&json!({
        "workspaces": { "/tmp/trogonai": { "prompt_history": {} } },
    })));
    assert!(!has_legacy_workspace_preferences(&json!({
        "workspaces": { "/tmp/trogonai": "alpha" },
    })));
    assert!(!has_legacy_workspace_preferences(&json!({
        "workspaces": [],
    })));
}

#[test]
fn one_workspace_still_holding_a_preference_is_enough_to_say_so() {
    assert!(has_legacy_workspace_preferences(&json!({
        "workspaces": {
            "/tmp/one": {},
            "/tmp/two": { "effort": "high" },
        },
    })));
}
