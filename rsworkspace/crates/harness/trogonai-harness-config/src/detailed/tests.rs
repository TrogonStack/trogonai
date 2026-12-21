use super::*;
use crate::settings_patch::SettingsModel;
use trogonai_harness_contracts::{PermissionAction, PermissionMode};

fn document(text: &str) -> Value {
    serde_json::from_str(text).expect("the fixture is JSON")
}

fn load() -> DetailedLoad {
    DetailedLoad::new()
}

fn active_model_name(settings: &Settings) -> Option<&str> {
    settings.active_model().map(SettingsModel::as_str)
}

fn set_gateway_model(settings: &mut Settings, name: &str) {
    settings
        .models
        .set(
            trogonai_harness_types::ProviderId::Gateway,
            SettingsModel::new(name).expect("a plain model name is one a file can hold"),
        )
        .expect("gateway fits");
}

#[test]
fn a_merge_nobody_stated_anything_to_states_nothing() {
    let detailed = load().finish();

    assert_eq!(detailed.settings, Settings::new());
    assert!(detailed.diagnostics.is_empty());
    assert_eq!(detailed.model_source(), ConfigSource::CompiledDefault);
    assert!(detailed.may_store_prompt_history);
}

#[test]
fn a_person_is_told_which_file_decided_the_model_they_are_running_on() {
    let mut load = load();
    load.project_document(&document(r#"{"max_agent_steps": 4}"#));
    load.user_document(&document(r#"{"model": "opus"}"#))
        .expect("valid user settings");

    let detailed = load.finish();

    assert_eq!(active_model_name(&detailed.settings), Some("opus"));
    assert_eq!(detailed.model_source(), ConfigSource::UserGlobal);
    assert_eq!(
        detailed.sources.of(SourcedSetting::PermissionMode),
        ConfigSource::CompiledDefault
    );
}

#[test]
fn what_this_workspace_states_outranks_what_every_workspace_states() {
    let text = r#"{
            "model": "sonnet",
            "workspaces": {"/repo": {"model": "opus"}}
        }"#;
    let document = document(text);

    let mut load = load();
    load.user_document(&document).expect("valid user settings");
    load.user_workspace_document(&document, "/repo", SavedDirectoriesOutcome::Unstated);

    let detailed = load.finish();

    assert_eq!(active_model_name(&detailed.settings), Some("opus"));
    assert_eq!(detailed.model_source(), ConfigSource::UserWorkspace);
}

#[test]
fn a_run_started_on_a_model_of_its_own_was_not_sent_there_by_any_file() {
    let mut load = load();
    load.user_document(&document(r#"{"model": "opus"}"#))
        .expect("valid user settings");
    load.model_set_for_this_run();

    assert_eq!(load.finish().model_source(), ConfigSource::ProcessOverride);
}

#[test]
fn a_release_channel_is_not_something_one_workspace_gets_to_choose() {
    let text = r#"{"workspaces": {"/repo": {"update_channel": "dev", "fast_mode": true}}}"#;
    let document = document(text);

    let mut load = load();
    load.user_workspace_document(&document, "/repo", SavedDirectoriesOutcome::Unstated);

    let detailed = load.finish();

    assert_eq!(detailed.settings.update_channel, None);
    assert_eq!(detailed.settings.fast_mode, Some(true));
}

#[test]
fn a_layer_trogonai_cannot_read_leaves_the_layers_under_it_standing() {
    let mut load = load();
    load.user_document(&document(r#"{"model": "opus"}"#))
        .expect("valid user settings");
    load.project_document(&document(r#"{"max_agent_steps": "many"}"#));

    let detailed = load.finish();

    assert_eq!(active_model_name(&detailed.settings), Some("opus"));
    assert_eq!(detailed.diagnostics.len(), 1);
    assert_eq!(
        detailed.diagnostics[0].cause(),
        ConfigDiagnosticCause::MalformedSettings
    );
    assert_eq!(detailed.diagnostics[0].layer(), ConfigLayer::Project);
}

#[test]
fn settings_trogonai_could_not_read_are_not_settings_trogonai_will_write_back_over() {
    let mut load = load();
    let _ = load.user_document(&document(r#"{"model": " opus "}"#));

    let detailed = load.finish();

    assert!(!detailed.may_store_prompt_history);
    assert_eq!(detailed.diagnostics[0].cause(), ConfigDiagnosticCause::InvalidModelId);
}

#[test]
fn a_committed_file_trogonai_could_not_read_says_nothing_about_writing_a_prompt() {
    let mut load = load();
    load.project_document(&document(r#"{"model": " opus "}"#));

    assert!(load.finish().may_store_prompt_history);
}

#[test]
fn a_committed_file_stating_something_personal_is_told_which_key_was_dropped() {
    let mut load = load();
    load.project_document(&document(r#"{"model": "opus", "max_agent_steps": 4}"#));

    let detailed = load.finish();

    assert!(active_model_name(&detailed.settings).is_none());
    assert!(detailed.settings.max_agent_steps.is_some());
    assert_eq!(
        detailed.diagnostics[0].cause(),
        ConfigDiagnosticCause::IgnoredProjectUserOnlySetting
    );
    assert_eq!(detailed.diagnostics[0].setting_key(), Some("model"));
}

#[test]
fn directories_saved_where_nobody_reads_them_are_reported_by_key() {
    let mut load = load();
    load.user_document(&document(r#"{"additional_directories": ["/elsewhere"]}"#))
        .expect("valid user settings");

    let detailed = load.finish();

    assert_eq!(
        detailed.diagnostics[0].cause(),
        ConfigDiagnosticCause::InvalidAdditionalDirectories
    );
    assert_eq!(detailed.diagnostics[0].setting_key(), Some("additional_directories"));
}

#[test]
fn a_workspace_still_holding_a_preference_is_one_nobody_is_reading() {
    let mut load = load();
    load.user_document(&document(r#"{"workspaces": {"/repo": {"fast_mode": true}}}"#))
        .expect("valid user settings");

    let detailed = load.finish();

    assert_eq!(
        detailed.diagnostics[0].cause(),
        ConfigDiagnosticCause::LegacyWorkspacePreferences
    );
    assert!(!detailed.diagnostics[0].reports_at_startup());
    assert!(!detailed.reports_at_startup());
}

#[test]
fn a_workspace_block_trogonai_cannot_make_sense_of_is_reported_and_stepped_over() {
    let document = document(r#"{"model": "opus", "workspaces": {"/repo": 7}}"#);

    let mut load = load();
    load.user_document(&document).expect("valid user settings");
    load.user_workspace_document(&document, "/repo", SavedDirectoriesOutcome::Unstated);

    let detailed = load.finish();

    assert_eq!(active_model_name(&detailed.settings), Some("opus"));
    assert_eq!(
        detailed.diagnostics[0].cause(),
        ConfigDiagnosticCause::MalformedSettings
    );
}

#[test]
fn a_workspace_nobody_wrote_a_block_for_states_nothing_and_reports_nothing() {
    let document = document(r#"{"workspaces": {"/other": {"fast_mode": true}}}"#);

    let mut load = load();
    load.user_workspace_document(&document, "/repo", SavedDirectoriesOutcome::Unstated);

    let detailed = load.finish();

    assert_eq!(detailed.settings.fast_mode, None);
    assert!(detailed.diagnostics.is_empty());
}

#[test]
fn the_rules_in_force_are_the_rules_of_the_file_that_stated_them() {
    let user = document(r#"{"permission": "allow"}"#);
    let local = document(r#"{"workspaces": {"/repo": {"permission": "deny"}}}"#);

    let mut load = load();
    load.user_document(&user).expect("valid user settings");
    load.user_workspace_document(&local, "/repo", SavedDirectoriesOutcome::Unstated);

    let detailed = load.finish();

    assert!(detailed.permission_sources.user_shadowed_by_local());
    assert_eq!(
        detailed
            .permission_sources
            .in_force()
            .expect("a file stated rules")
            .rules()[0]
            .action,
        PermissionAction::Deny
    );
    assert_eq!(
        detailed
            .permission_sources
            .user
            .expect("the person's own file stated rules")
            .rules()[0]
            .action,
        PermissionAction::Allow
    );
}

#[test]
fn rules_a_committed_file_states_belong_to_nobody_a_person_can_be_shown() {
    let mut load = load();
    load.project_document(&document(r#"{"permission": "deny"}"#));

    let detailed = load.finish();

    assert_eq!(detailed.permission_sources.in_force(), None);
    assert!(!detailed.permission_sources.user_shadowed_by_local());
}

#[test]
fn a_workspace_stating_no_rule_at_all_leaves_the_rules_above_it_in_force() {
    let user = document(r#"{"permission": "allow"}"#);
    let local = document(r#"{"workspaces": {"/repo": {"fast_mode": true}}}"#);

    let mut load = load();
    load.user_document(&user).expect("valid user settings");
    load.user_workspace_document(&local, "/repo", SavedDirectoriesOutcome::Unstated);

    let detailed = load.finish();

    assert!(!detailed.permission_sources.user_shadowed_by_local());
    assert!(detailed.permission_sources.in_force().is_some());
}

#[test]
fn the_directories_a_workspace_saved_are_the_ones_the_session_reaches() {
    let document = document(r#"{"workspaces": {"/repo": {"fast_mode": true}}}"#);
    let saved = SavedDirectories {
        identities: vec![PathBuf::from("/elsewhere")],
        sources: vec![PathBuf::from("/link")],
    };

    let mut load = load();
    load.user_workspace_document(&document, "/repo", SavedDirectoriesOutcome::Resolved(saved.clone()));

    assert_eq!(load.finish().additional_directories, Some(saved));
}

#[test]
fn directories_a_session_cannot_reach_are_reported_rather_than_reached() {
    let document = document(r#"{"workspaces": {"/repo": {"fast_mode": true}}}"#);

    let mut load = load();
    load.user_workspace_document(&document, "/repo", SavedDirectoriesOutcome::Unusable);

    let detailed = load.finish();

    assert_eq!(detailed.additional_directories, None);
    assert_eq!(
        detailed.diagnostics[0].cause(),
        ConfigDiagnosticCause::InvalidAdditionalDirectories
    );
    assert_eq!(detailed.settings.fast_mode, Some(true));
}

#[test]
fn a_caller_that_could_not_open_the_file_reports_it_where_the_merge_would_have() {
    let mut load = load();
    load.report(ConfigDiagnostic::new(
        ConfigLayer::User,
        ConfigDiagnosticCause::SettingsTooLarge,
    ));
    load.user_settings_unwritable();

    let detailed = load.finish();

    assert!(!detailed.may_store_prompt_history);
    assert!(detailed.reports_at_startup());
}

#[test]
fn a_limit_is_tagged_with_the_file_that_stated_it() {
    let text = r#"{"context_limits": {"skill_file_bytes": 10}}"#;

    let mut load = load();
    load.user_document(&document(text)).expect("valid user settings");

    let limits = load.finish().settings.resolve_context_limits(&[]);

    assert_eq!(
        limits.get(crate::context_limits::Name::SkillFileBytes).source,
        LimitSource::UserGlobal
    );
}

#[test]
fn the_plain_merge_lays_the_same_workspace_block_over_the_same_settings() {
    let document = document(r#"{"workspaces": {"/repo": {"model": "opus", "fast_mode": true}}}"#);
    let mut settings = Settings::new();
    set_gateway_model(&mut settings, "sonnet");
    settings.permission_mode = Some(PermissionMode::Ask);

    merge_workspace_overrides(&mut settings, &document, "/repo").expect("the block states settings");

    assert_eq!(active_model_name(&settings), Some("opus"));
    assert_eq!(settings.fast_mode, Some(true));
    assert_eq!(settings.permission_mode, Some(PermissionMode::Ask));
}

#[test]
fn the_plain_merge_takes_nothing_from_a_block_that_is_not_there() {
    let mut settings = Settings::new();
    set_gateway_model(&mut settings, "sonnet");

    merge_workspace_overrides(&mut settings, &document(r#"{"workspaces": 7}"#), "/repo")
        .expect("a block that is not a block states nothing");

    assert_eq!(active_model_name(&settings), Some("sonnet"));
}

#[test]
fn the_plain_merge_refuses_a_block_it_cannot_read() {
    let mut settings = Settings::new();

    let result = merge_workspace_overrides(
        &mut settings,
        &document(r#"{"workspaces": {"/repo": {"model": " opus "}}}"#),
        "/repo",
    );

    assert!(result.is_err());
}

#[test]
fn the_directories_a_block_lists_are_the_directories_it_lists() {
    let listed = read_saved_directories(&document(r#"["/one", "/two"]"#))
        .expect("two distinct paths are directories a session can be given");

    assert_eq!(listed, vec![PathBuf::from("/one"), PathBuf::from("/two")]);
}

#[test]
fn the_same_directory_named_twice_is_a_list_nobody_meant_to_write() {
    assert_eq!(
        read_saved_directories(&document(r#"["/one", "/one"]"#)),
        Err(InvalidDirectoriesError)
    );
}

#[test]
fn more_directories_than_a_session_reaches_is_a_list_trogonai_will_not_take() {
    let listed: Vec<String> = (0..=MAX_ADDITIONAL_DIRECTORIES)
        .map(|index| format!("/d{index}"))
        .collect();

    assert_eq!(
        read_saved_directories(&serde_json::to_value(listed).expect("paths are JSON")),
        Err(InvalidDirectoriesError)
    );
}

#[test]
fn a_list_that_is_not_a_list_of_paths_is_refused() {
    assert_eq!(
        read_saved_directories(&document(r#"["/one", 2]"#)),
        Err(InvalidDirectoriesError)
    );
    assert_eq!(
        read_saved_directories(&document(r#"{"one": "/one"}"#)),
        Err(InvalidDirectoriesError)
    );
}
