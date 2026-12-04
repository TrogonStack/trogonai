use std::path::PathBuf;

use trogonai_harness_config::{
    CommittedSettings, ConfigDiagnostic, ModelPreferencePatch, SettingsModel, SettingsScope, StatuslineItemPatch,
};
use trogonai_harness_types::ProviderId;

use super::*;

fn detailed(sources: ConfigSources) -> DetailedSettings {
    DetailedSettings {
        sources,
        ..DetailedSettings::default()
    }
}

fn everything_from_the_person() -> ConfigSources {
    let mut sources = ConfigSources::new();
    sources.state_all(SourcedSetting::ALL, ConfigSource::UserGlobal);
    sources
}

fn noticed(cause: ConfigDiagnosticCause, layer: ConfigLayer) -> DetailedSettings {
    DetailedSettings {
        sources: everything_from_the_person(),
        diagnostics: vec![ConfigDiagnostic::new(layer, cause)],
        ..DetailedSettings::default()
    }
}

fn model_patch() -> UserSettingsPatch {
    UserSettingsPatch {
        model_preference: Some(ModelPreferencePatch {
            provider: ProviderId::Gateway,
            model: SettingsModel::new("claude-opus").expect("a model name"),
        }),
        ..UserSettingsPatch::default()
    }
}

fn committed(cleanup: LegacyCleanup) -> CommitOutcome {
    CommitOutcome::Committed(CommittedSettings {
        scope: SettingsScope::User,
        cleanup,
        permission_rules_removed: 0,
        authority_reduced: false,
    })
}

fn body_of(report: &CommitReport) -> &str {
    report.notice().expect("a notice").body.as_str()
}

#[test]
fn a_change_nothing_shadows_is_reported_as_saved_and_nothing_else() {
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::Saved,
        &detailed(everything_from_the_person()),
    );
    assert_eq!(body_of(&report), "saved to user settings (scope=user)");
    assert_eq!(report.notice().expect("a notice").topic, "model");
    assert_eq!(report.notice().expect("a notice").tone, NoticeTone::Neutral);
}

#[test]
fn a_caller_that_announces_the_new_state_does_not_also_say_it_was_saved() {
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::OnlyWarnings,
        &detailed(everything_from_the_person()),
    );
    assert!(report.notice().is_none());
    assert_eq!(report.sources(), Some(everything_from_the_person()));
}

#[test]
fn a_caller_that_announces_the_new_state_still_hears_about_what_shadows_it() {
    let mut sources = everything_from_the_person();
    sources.state(SourcedSetting::Model, ConfigSource::Project);
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::OnlyWarnings,
        &detailed(sources),
    );
    assert_eq!(
        body_of(&report),
        "saved to user settings (scope=user); fresh sessions here use higher-precedence model=project"
    );
}

#[test]
fn only_the_settings_a_change_stated_are_checked_for_what_shadows_them() {
    let mut sources = everything_from_the_person();
    sources.state(SourcedSetting::Effort, ConfigSource::UserWorkspace);
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::Saved,
        &detailed(sources),
    );
    assert_eq!(body_of(&report), "saved to user settings (scope=user)");
}

#[test]
fn everything_a_change_stated_that_something_stronger_decides_is_listed_in_turn() {
    let mut sources = everything_from_the_person();
    sources.state(SourcedSetting::Model, ConfigSource::Project);
    sources.state(SourcedSetting::PromptHistory, ConfigSource::UserWorkspace);
    sources.state(SourcedSetting::NotificationMax, ConfigSource::ProcessOverride);
    let patch = UserSettingsPatch {
        model_preference: Some(ModelPreferencePatch {
            provider: ProviderId::Gateway,
            model: SettingsModel::new("claude-opus").expect("a model name"),
        }),
        prompt_history_enabled: Some(true),
        notification_max: Some(true),
        ..UserSettingsPatch::default()
    };
    let report = user_settings_commit_notice(
        "settings",
        &patch,
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::Saved,
        &detailed(sources),
    );
    assert_eq!(
        body_of(&report),
        "saved to user settings (scope=user); fresh sessions here use higher-precedence \
             model=project, prompt_history=user_workspace, notifications.max=process_override"
    );
}

#[test]
fn a_statusline_line_is_reported_under_the_line_it_turns_on() {
    let mut sources = everything_from_the_person();
    sources.state(SourcedSetting::StatuslineContext, ConfigSource::Project);
    let patch = UserSettingsPatch {
        statusline_item: Some(StatuslineItemPatch {
            item: StatuslineItem::Context,
            enabled: true,
        }),
        ..UserSettingsPatch::default()
    };
    let report = user_settings_commit_notice(
        "statusline",
        &patch,
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::Saved,
        &detailed(sources),
    );
    assert_eq!(
        body_of(&report),
        "saved to user settings (scope=user); fresh sessions here use higher-precedence statusLine.context=project"
    );
}

#[test]
fn keys_of_an_older_shape_that_moved_are_counted_and_their_copies_named() {
    let cleanup = LegacyCleanup {
        fields_removed: 2,
        workspaces_changed: 1,
        recovery_paths: vec![PathBuf::from("/tmp/settings.bak")],
    };
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &committed(cleanup),
        None,
        CommitAnnouncement::Saved,
        &detailed(everything_from_the_person()),
    );
    assert_eq!(
        body_of(&report),
        "saved to user settings (scope=user); normalized 2 legacy values across 1 workspace; recovery=/tmp/settings.bak"
    );
}

#[test]
fn one_key_of_an_older_shape_is_a_value_and_not_values() {
    let cleanup = LegacyCleanup {
        fields_removed: 1,
        workspaces_changed: 2,
        recovery_paths: Vec::new(),
    };
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &committed(cleanup),
        None,
        CommitAnnouncement::Saved,
        &detailed(everything_from_the_person()),
    );
    assert_eq!(
        body_of(&report),
        "saved to user settings (scope=user); normalized 1 legacy value across 2 workspaces"
    );
}

#[test]
fn a_change_that_did_not_reach_the_running_session_says_so_after_saying_it_was_saved() {
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &CommitOutcome::Unchanged,
        Some(ReportedFailure::named("SessionWriteFailed")),
        CommitAnnouncement::OnlyWarnings,
        &detailed(everything_from_the_person()),
    );
    assert_eq!(
        body_of(&report),
        "saved to user settings (scope=user); current-session recovery degraded (SessionWriteFailed)"
    );
}

#[test]
fn settings_trogonai_cannot_read_back_leave_the_next_startup_unanswered() {
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::Saved,
        &noticed(ConfigDiagnosticCause::MalformedSettings, ConfigLayer::User),
    );
    assert_eq!(
        body_of(&report),
        "saved to user settings (scope=user); next-startup source unknown (InvalidSettingsFormat)"
    );
    assert_eq!(report.notice().expect("a notice").tone, NoticeTone::Warning);
    assert_eq!(report.sources(), None);
}

#[test]
fn a_project_file_trogonai_cannot_read_says_nothing_about_the_file_just_written() {
    let report = user_settings_commit_notice(
        "model",
        &model_patch(),
        &CommitOutcome::Unchanged,
        None,
        CommitAnnouncement::Saved,
        &noticed(ConfigDiagnosticCause::MalformedSettings, ConfigLayer::Project),
    );
    assert_eq!(body_of(&report), "saved to user settings (scope=user)");
    assert!(report.sources().is_some());
}

#[test]
fn what_a_person_is_told_about_their_own_file_names_what_is_wrong_with_it() {
    let named = |cause| post_commit_resolution_error(&noticed(cause, ConfigLayer::User)).map(ResolutionFailure::name);
    assert_eq!(
        named(ConfigDiagnosticCause::SettingsTooLarge),
        Some("SettingsPrimaryTooLarge")
    );
    assert_eq!(
        named(ConfigDiagnosticCause::DurablePathUnsafe),
        Some("DurablePathUnsafe")
    );
    assert_eq!(
        named(ConfigDiagnosticCause::PrivateStatePermissionsUnsupported),
        Some("PrivateStatePermissionsUnsupported")
    );
    assert_eq!(named(ConfigDiagnosticCause::InvalidModelId), Some("InvalidModelValue"));
    assert_eq!(
        named(ConfigDiagnosticCause::RetiredSkillMatchFuzzy),
        Some("InvalidSettingsFormat")
    );
    assert_eq!(
        named(ConfigDiagnosticCause::InvalidContextLimits),
        Some("InvalidSettingsFormat")
    );
    assert_eq!(
        named(ConfigDiagnosticCause::InvalidAdditionalDirectories),
        Some("InvalidSettingsFormat")
    );
    assert_eq!(
        named(ConfigDiagnosticCause::InvalidSkillSymlinkAuthorities),
        Some("InvalidSettingsFormat")
    );
}

#[test]
fn what_a_person_can_do_nothing_about_does_not_make_the_next_startup_unknown() {
    for cause in [
        ConfigDiagnosticCause::IgnoredProjectUserOnlySetting,
        ConfigDiagnosticCause::LegacyWorkspacePreferences,
        ConfigDiagnosticCause::ManualBackupAvailable,
    ] {
        assert_eq!(post_commit_resolution_error(&noticed(cause, ConfigLayer::User)), None);
    }
}

#[test]
fn a_file_trogonai_cannot_read_back_still_reports_what_the_change_left_behind() {
    let cleanup = LegacyCleanup {
        fields_removed: 1,
        workspaces_changed: 1,
        recovery_paths: Vec::new(),
    };
    let notice = user_settings_commit_unknown_source_notice(
        "model",
        &committed(cleanup),
        Some(ReportedFailure::named("SessionWriteFailed")),
        ReportedFailure::named("SettingsPrimaryTooLarge"),
    );
    assert_eq!(
        notice.body,
        "saved to user settings (scope=user); next-startup source unknown (SettingsPrimaryTooLarge); \
             normalized 1 legacy value across 1 workspace; current-session recovery degraded (SessionWriteFailed)"
    );
}

#[test]
fn a_change_that_did_not_save_but_took_effect_says_both() {
    let notice = user_settings_failure_notice(
        "sound",
        &CommitFailure {
            error: StoreError::LockBusy,
            cleanup: LegacyCleanup::default(),
        },
        RuntimeChange::Applied,
    );
    assert_eq!(
        notice.body,
        "active for this process but not saved to user settings (SettingsLockBusy)"
    );
    assert_eq!(notice.tone, NoticeTone::Error);
    assert_eq!(notice.topic, "sound");
}

#[test]
fn a_change_that_did_not_save_and_did_not_take_effect_says_only_that() {
    let notice = user_settings_failure_notice(
        "history",
        &CommitFailure {
            error: StoreError::Unavailable,
            cleanup: LegacyCleanup::default(),
        },
        RuntimeChange::NotApplied,
    );
    assert_eq!(notice.body, "not saved to user settings (SettingsStoreUnavailable)");
}

#[test]
fn a_change_nobody_can_tell_the_fate_of_is_reported_as_uncertain_rather_than_failed() {
    let notice = user_settings_failure_notice(
        "model",
        &CommitFailure {
            error: StoreError::CommitIndeterminate,
            cleanup: LegacyCleanup::default(),
        },
        RuntimeChange::Applied,
    );
    assert_eq!(
        notice.body,
        "user settings persistence uncertain (scope=user, error=SettingsCommitIndeterminate)"
    );
}

#[test]
fn a_change_that_failed_after_moving_older_keys_still_says_where_the_copies_went() {
    let notice = user_settings_failure_notice(
        "model",
        &CommitFailure {
            error: StoreError::CommitFailed,
            cleanup: LegacyCleanup {
                fields_removed: 3,
                workspaces_changed: 2,
                recovery_paths: vec![PathBuf::from("/tmp/a.bak"), PathBuf::from("/tmp/b.bak")],
            },
        },
        RuntimeChange::NotApplied,
    );
    assert_eq!(
        notice.body,
        "not saved to user settings (SettingsCommitFailed); normalized 3 legacy values across 2 workspaces; \
             recovery=/tmp/a.bak; recovery=/tmp/b.bak"
    );
}
