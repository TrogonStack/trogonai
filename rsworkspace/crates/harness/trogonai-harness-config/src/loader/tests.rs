use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::service_tier::ServiceTierPreference;

use super::*;
use crate::settings_patch::{OpenMode, SettingsModel};
use crate::settings_store::StoreHost;
use crate::steps::MaxAgentSteps;

/// The workspace every test here is for.
const WORKSPACE: &str = "/work/repo";

/// A machine where nothing waits and nothing is unpredictable.
fn store_host() -> StoreHost {
    let clock = FixedClock::new();
    StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::zeroed()),
    )
}

/// A store over a profile holding this settings file.
fn profile_holding(text: &str) -> Store {
    let home = MemoryPrivateDir::new();
    home.put_file("settings.json", text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    block_on(Store::open(
        home,
        "/home/ada/.trogonai-agent",
        OpenMode::ReadOnly,
        store_host(),
    ))
    .expect("a profile trogonai can read")
}

/// The paths a run in the test workspace reads.
fn paths() -> ConfigPaths {
    ConfigPaths::in_home("/home/ada", WORKSPACE).expect("a workspace root")
}

fn environment() -> MapEnvironment {
    MapEnvironment::new()
}

#[test]
fn a_run_with_no_settings_anywhere_is_configured_by_nothing() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();

    let settings =
        block_on(SettingsLoader::new(&paths, files.clone()).merged(&environment())).expect("nothing to read");

    assert_eq!(settings, Settings::new());
}

#[test]
fn the_file_checked_in_beside_the_project_configures_a_run_in_it() {
    let files: Arc<dyn FileSystem> =
        Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", r#"{"context":false}"#));
    let paths = paths();

    let settings =
        block_on(SettingsLoader::new(&paths, files.clone()).merged(&environment())).expect("a readable workspace file");

    assert_eq!(settings.context, Some(false));
}

#[test]
fn a_setting_a_project_may_not_state_is_not_taken_from_the_project() {
    let files: Arc<dyn FileSystem> =
        Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", r#"{"model":"one/two"}"#));
    let paths = paths();

    let settings =
        block_on(SettingsLoader::new(&paths, files.clone()).merged(&environment())).expect("a readable workspace file");

    assert!(settings.active_model().is_none());
}

#[test]
fn a_projects_language_servers_run_only_once_the_person_approved_that_command() {
    let project = r#"{"language_servers": {"rust": {"command": "rust-analyzer", "extensions": ["rs"]}}}"#;
    let files: Arc<dyn FileSystem> =
        Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", project));
    let paths = paths();
    let merged = |profile: &str| {
        let profile = profile_holding(profile);
        block_on(
            SettingsLoader::new(&paths, files.clone())
                .reading_profile(&profile)
                .merged(&environment()),
        )
        .expect("readable settings")
    };

    let unapproved = merged("{}");
    assert_eq!(unapproved.language_servers, None, "never as the person's own");
    let admitted = unapproved.admitted_language_servers().unwrap();
    assert!(admitted.servers.is_empty());
    assert_eq!(admitted.pending[0].name, "rust");

    let fingerprint = unapproved.workspace_language_servers.as_ref().unwrap().servers[0].fingerprint();
    let approved = merged(&format!(
        r#"{{"workspaces": {{"{WORKSPACE}": {{"approved_language_servers": {{"rust": "{fingerprint}"}}}}}}}}"#
    ));
    let admitted = approved.admitted_language_servers().unwrap();
    assert_eq!(admitted.servers[0].command, "rust-analyzer");
    assert!(admitted.pending.is_empty());

    let elsewhere = merged(&format!(
        r#"{{"workspaces": {{"/some/other/repo": {{"approved_language_servers": {{"rust": "{fingerprint}"}}}}}}}}"#
    ));
    assert!(
        elsewhere.admitted_language_servers().unwrap().servers.is_empty(),
        "an approval is for one workspace"
    );
}

#[test]
fn a_persons_own_file_is_laid_over_the_one_the_project_checked_in() {
    let files: Arc<dyn FileSystem> =
        Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", r#"{"context":false}"#));
    let paths = paths();
    let profile = profile_holding(r#"{"context":true,"model":"one/two"}"#);

    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&profile)
            .merged(&environment()),
    )
    .expect("two readable files");

    assert_eq!(settings.context, Some(true));
    assert_eq!(settings.active_model().map(SettingsModel::as_str), Some("one/two"));
}

#[test]
fn what_a_person_set_for_this_workspace_outranks_what_they_set_for_all_of_them() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();
    let profile = profile_holding(r#"{"model":"one/two","workspaces":{"/work/repo":{"model":"three/four"}}}"#);

    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&profile)
            .merged(&environment()),
    )
    .expect("a readable profile");

    assert_eq!(settings.active_model().map(SettingsModel::as_str), Some("three/four"));
}

#[test]
fn a_block_for_some_other_workspace_configures_nothing_here() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();
    let profile = profile_holding(r#"{"model":"one/two","workspaces":{"/work/other":{"model":"three/four"}}}"#);

    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&profile)
            .merged(&environment()),
    )
    .expect("a readable profile");

    assert_eq!(settings.active_model().map(SettingsModel::as_str), Some("one/two"));
}

#[test]
fn a_workspace_file_too_long_to_be_settings_is_refused_rather_than_read() {
    let files: Arc<dyn FileSystem> = Arc::new(
        MemoryFileSystem::new().with_bytes("/work/repo/.trogonai-agent.json", vec![b' '; MAX_SETTINGS_BYTES + 1]),
    );
    let paths = paths();

    let refused = block_on(SettingsLoader::new(&paths, files.clone()).merged(&environment())).err();

    assert!(matches!(refused, Some(LoadError::TooLarge)));
}

#[test]
fn a_persons_file_that_is_not_settings_is_refused_rather_than_passed_over() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();
    let profile = profile_holding("{ this is not settings");

    let refused = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&profile)
            .merged(&environment()),
    )
    .err();

    assert!(matches!(refused, Some(LoadError::InvalidFormat)));
}

#[test]
fn startup_settings_include_workspace_effort_over_profile_effort() {
    let files: Arc<dyn FileSystem> =
        Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", r#"{"max_agent_steps":12}"#));
    let paths = paths();
    let profile = profile_holding(
        r#"{"model":"one/two","permission_mode":"yolo","effort":"xhigh","workspaces":{"/work/repo":{"effort":"low"}}}"#,
    );

    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&profile)
            .startup_status(&environment()),
    )
    .expect("two readable files");

    assert_eq!(settings.model.as_ref().map(SettingsModel::as_str), Some("one/two"));
    assert_eq!(settings.permission_mode, Some(PermissionMode::Yolo));
    assert_eq!(settings.effort.unwrap().label(), "low");
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::from_count(12)));
}

#[test]
fn a_status_line_reports_what_the_whole_merge_reads_when_the_short_read_cannot() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();
    let profile = profile_holding(r#"{"model":"one/two","effort":"xhigh","workspaces":7}"#);

    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&profile)
            .startup_status(&environment()),
    )
    .expect("a file the merge can read");

    assert_eq!(settings.effort.unwrap().label(), "xhigh");

    assert_eq!(settings.model.as_ref().map(SettingsModel::as_str), Some("one/two"));
}

/// A store over a profile holding this settings file and this saved copy.
fn profile_holding_with_backup(text: &str, backup: &str) -> Store {
    let home = MemoryPrivateDir::new();
    home.put_file("settings.json", text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    let backups = home.put_dir(trogonai_harness_types::Profile::BACKUPS_DIR, Mode::PRIVATE_DIR);
    backups.put_file(
        "settings.json.backup.100-0000000000000001-00000000000000000000000000000000",
        backup.as_bytes().to_vec(),
        Mode::PRIVATE_FILE,
    );
    block_on(Store::open(
        home,
        "/home/ada/.trogonai-agent",
        OpenMode::ReadOnly,
        store_host(),
    ))
    .expect("a profile trogonai can read")
}

/// What each diagnostic is about, in the order it was noticed.
fn causes(settings: &crate::detailed::DetailedSettings) -> Vec<ConfigDiagnosticCause> {
    settings.diagnostics.iter().map(ConfigDiagnostic::cause).collect()
}

#[test]
fn a_run_with_nowhere_to_write_settings_does_not_keep_what_a_person_types() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = ConfigPaths::without_home(WORKSPACE).expect("a workspace root");

    let detailed = block_on(SettingsLoader::new(&paths, files).detailed(&environment())).expect("settings load");

    assert!(!detailed.may_store_prompt_history);
    assert!(detailed.diagnostics.is_empty());
}

#[test]
fn a_project_file_that_is_not_settings_is_reported_and_the_rest_still_loads() {
    let files: Arc<dyn FileSystem> =
        Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", "{ not settings"));
    let paths = paths();
    let profile = profile_holding(r#"{"model":"one/two"}"#);

    let detailed = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .detailed(&environment()),
    )
    .expect("settings load");

    assert_eq!(causes(&detailed), vec![ConfigDiagnosticCause::MalformedSettings]);
    assert_eq!(detailed.diagnostics[0].layer(), ConfigLayer::Project);
    assert_eq!(
        detailed.settings.active_model().map(SettingsModel::as_str),
        Some("one/two")
    );
    assert!(detailed.may_store_prompt_history);
}

fn decision(
    detailed: &crate::detailed::DetailedSettings,
    tool: &str,
    target: &str,
) -> trogonai_harness_contracts::RuleDecision {
    detailed
        .settings
        .permission_rules
        .as_ref()
        .expect("the person's rules were not dropped")
        .decision_for_tool(
            &trogonai_harness_types::ToolName::new(tool).expect("tool name"),
            target,
            trogonai_harness_contracts::RuleDecision::None,
        )
}

fn load_user_text(text: &str) -> crate::detailed::DetailedSettings {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();
    let profile = profile_holding(text);
    block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .detailed(&environment()),
    )
    .expect("settings load")
}

#[test]
fn a_bad_unrelated_setting_does_not_drop_the_rules_the_person_wrote() {
    let detailed = load_user_text(r#"{"effort":{"not":"an effort"},"permission":{"read":{"secret.txt":"deny"}}}"#);

    assert_eq!(causes(&detailed), vec![ConfigDiagnosticCause::MalformedSettings]);
    assert_eq!(
        decision(&detailed, "read_file", "secret.txt"),
        trogonai_harness_contracts::RuleDecision::Deny
    );
}

#[test]
fn rules_that_cannot_be_read_deny_every_tool_instead_of_none() {
    for permission in [
        r#"{"read":{"secret.txt":"permit"}}"#,
        r#"{"edit":["allow"]}"#,
        r#"{"edit":{"blocked/**":1}}"#,
        "7",
    ] {
        let detailed = load_user_text(&format!(r#"{{"permission":{permission}}}"#));

        assert_eq!(
            causes(&detailed),
            vec![ConfigDiagnosticCause::MalformedSettings],
            "{permission}"
        );
        for tool in ["read_file", "write_file", "edit_file", "run_command", "shell"] {
            assert_eq!(
                decision(&detailed, tool, "anything"),
                trogonai_harness_contracts::RuleDecision::Deny,
                "{permission}: {tool}"
            );
        }
    }
}

#[test]
fn a_refusal_standing_in_for_unreadable_rules_is_marked_as_one() {
    for text in [
        r#"{"permission":{"read":{"secret.txt":"permit"}}}"#,
        r#"{"permission":7}"#,
        "not json",
    ] {
        assert!(load_user_text(text).permission_rules_unreadable, "{text}");
    }
}

#[test]
fn rules_the_person_wrote_are_never_marked_unreadable_even_when_they_deny_everything() {
    for text in [
        r#"{"permission":"deny"}"#,
        r#"{"permission":{"edit":"allow"}}"#,
        r#"{"effort":{"not":"an effort"},"permission":{"read":{"secret.txt":"deny"}}}"#,
        "{}",
    ] {
        assert!(!load_user_text(text).permission_rules_unreadable, "{text}");
    }
}

#[test]
fn a_settings_file_that_cannot_be_parsed_denies_every_tool() {
    let detailed = load_user_text("{ not settings");

    assert_eq!(causes(&detailed), vec![ConfigDiagnosticCause::MalformedSettings]);
    for tool in ["read_file", "write_file", "edit_file", "run_command", "shell"] {
        assert_eq!(
            decision(&detailed, tool, "anything"),
            trogonai_harness_contracts::RuleDecision::Deny,
            "{tool}"
        );
    }
}

#[test]
fn settings_a_person_cannot_have_read_name_the_saved_copy_they_can_go_back_to() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();
    let profile = profile_holding_with_backup("{ not settings", r#"{"model":"one/two"}"#);

    let detailed = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .detailed(&environment()),
    )
    .expect("settings load");

    assert_eq!(
        causes(&detailed),
        vec![
            ConfigDiagnosticCause::MalformedSettings,
            ConfigDiagnosticCause::ManualBackupAvailable,
        ]
    );
    assert_eq!(
        detailed.diagnostics[1].recovery_path(),
        Some(
            "/home/ada/.trogonai-agent/backups/settings.json.backup.100-0000000000000001-00000000000000000000000000000000"
        )
    );
    assert!(!detailed.may_store_prompt_history);
}

#[test]
fn the_directories_a_workspace_block_saved_are_the_ones_the_session_reaches() {
    let files: Arc<dyn FileSystem> = Arc::new(
        MemoryFileSystem::new()
            .with_directory("/work/repo")
            .with_directory("/work/other"),
    );
    let paths = paths();
    let profile = profile_holding(r#"{"workspaces":{"/work/repo":{"additional_directories":["/work/other"]}}}"#);

    let detailed = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .detailed(&environment()),
    )
    .expect("settings load");

    assert!(detailed.diagnostics.is_empty());
    assert_eq!(
        detailed.additional_directories,
        Some(SavedDirectories {
            identities: vec![PathBuf::from("/work/other")],
            sources: vec![PathBuf::from("/work/other")],
        })
    );
    assert!(matches!(
        detailed.committed_directories(),
        trogonai_harness_workspace::CommittedDirectories::Saved(_)
    ));
}

#[test]
fn directories_that_are_not_directories_are_reported_by_the_key_that_holds_them() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
    let paths = paths();
    let profile = profile_holding(r#"{"workspaces":{"/work/repo":{"additional_directories":7}}}"#);

    let detailed = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .detailed(&environment()),
    )
    .expect("settings load");

    assert_eq!(
        causes(&detailed),
        vec![ConfigDiagnosticCause::InvalidAdditionalDirectories]
    );
    assert_eq!(detailed.diagnostics[0].setting_key(), Some("additional_directories"));
    assert_eq!(detailed.additional_directories, None);
    assert_eq!(
        detailed.committed_directories(),
        trogonai_harness_workspace::CommittedDirectories::Unusable
    );
}

#[test]
fn a_directory_a_person_saved_twice_is_a_list_the_session_will_not_take() {
    let files: Arc<dyn FileSystem> = Arc::new(
        MemoryFileSystem::new()
            .with_directory("/work/repo")
            .with_directory("/work/other"),
    );
    let paths = paths();
    let profile =
        profile_holding(r#"{"workspaces":{"/work/repo":{"additional_directories":["/work/other","/work/other"]}}}"#);

    let detailed = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .detailed(&environment()),
    )
    .expect("settings load");

    assert_eq!(
        causes(&detailed),
        vec![ConfigDiagnosticCause::InvalidAdditionalDirectories]
    );
    assert_eq!(detailed.additional_directories, None);
}

#[test]
fn a_store_that_is_not_somewhere_safe_is_reported_as_that_and_not_as_a_typo() {
    assert_eq!(
        diagnostic_cause(&StoreError::PathUnsafe),
        ConfigDiagnosticCause::DurablePathUnsafe
    );
    assert_eq!(
        diagnostic_cause(&StoreError::PermissionsUnsupported),
        ConfigDiagnosticCause::PrivateStatePermissionsUnsupported
    );
    assert_eq!(
        diagnostic_cause(&StoreError::LockBusy),
        ConfigDiagnosticCause::MalformedSettings
    );
}

fn skill_link_directories(settings: &Settings) -> Option<Vec<PathBuf>> {
    settings
        .skill_symlink_authorities
        .as_ref()
        .map(|stated| stated.directories().to_vec())
}

#[test]
fn skill_link_directories_come_from_the_person_and_a_workspace_block_replaces_them() {
    let paths = paths();
    let project = r#"{"skill_symlink_authorities":["/opt/project-skills"]}"#;
    let files: Arc<dyn FileSystem> =
        Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", project));
    let both = profile_holding(
        r#"{"skill_symlink_authorities":["/opt/global-skills"],"workspaces":{"/work/repo":{"skill_symlink_authorities":["/opt/workspace-skills"]}}}"#,
    );
    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&both)
            .merged(&environment()),
    )
    .expect("readable settings");
    assert_eq!(
        skill_link_directories(&settings),
        Some(vec![PathBuf::from("/opt/workspace-skills")])
    );

    let global_only = profile_holding(r#"{"skill_symlink_authorities":["/opt/global-skills"]}"#);
    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&global_only)
            .merged(&environment()),
    )
    .expect("readable settings");
    assert_eq!(
        skill_link_directories(&settings),
        Some(vec![PathBuf::from("/opt/global-skills")])
    );

    let emptied = profile_holding(
        r#"{"skill_symlink_authorities":["/opt/global-skills"],"workspaces":{"/work/repo":{"skill_symlink_authorities":[]}}}"#,
    );
    let settings = block_on(
        SettingsLoader::new(&paths, files.clone())
            .reading_profile(&emptied)
            .merged(&environment()),
    )
    .expect("readable settings");
    assert_eq!(skill_link_directories(&settings), Some(Vec::new()));

    let detailed = block_on(SettingsLoader::new(&paths, files).detailed(&environment())).expect("readable settings");
    assert_eq!(skill_link_directories(&detailed.settings), None);
    assert_eq!(
        causes(&detailed),
        vec![ConfigDiagnosticCause::IgnoredProjectUserOnlySetting]
    );
}

#[test]
fn skill_link_directories_trogonai_cannot_take_refuse_the_file_with_a_cause_of_their_own() {
    let paths = paths();
    for stated in [
        r#""/nix/store""#,
        r#"[7]"#,
        r#"["relative/skills"]"#,
        r#"["/opt/../etc"]"#,
    ] {
        let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
        let profile = profile_holding(&format!(r#"{{"skill_symlink_authorities":{stated}}}"#));

        let detailed = block_on(
            SettingsLoader::new(&paths, files)
                .reading_profile(&profile)
                .detailed(&environment()),
        )
        .expect("settings load");

        assert_eq!(skill_link_directories(&detailed.settings), None, "{stated}");
        assert_eq!(
            causes(&detailed),
            vec![ConfigDiagnosticCause::InvalidSkillSymlinkAuthorities],
            "{stated}"
        );
        assert!(
            detailed.diagnostics[0]
                .metadata()
                .contains("skill_symlink_authorities must be an array"),
            "{stated}"
        );
    }
}
#[test]
fn ultrafast_environment_overrides_are_process_only_including_off() {
    for (raw, expected) in [
        ("on", ServiceTierPreference::Ultrafast),
        ("OFF", ServiceTierPreference::Off),
    ] {
        let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
        let paths = paths();
        let detailed =
            block_on(SettingsLoader::new(&paths, files).detailed(&environment().with("TROGONAI_AGENT_ULTRAFAST", raw)))
                .unwrap();
        assert_eq!(detailed.service_tier_override, Some(expected));
        assert_eq!(detailed.settings.service_tier, None);
    }
}
