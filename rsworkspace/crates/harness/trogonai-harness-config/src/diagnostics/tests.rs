use super::*;

#[test]
fn a_diagnostic_that_knows_nothing_more_adds_nothing_more() {
    let diagnostic = ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::MalformedSettings);
    assert_eq!(diagnostic.metadata(), "");
    assert_eq!(diagnostic.layer().label(), "user");
    assert_eq!(diagnostic.cause().label(), "malformed_settings");
}

#[test]
fn the_key_and_the_copy_are_both_said_when_both_are_known() {
    let diagnostic = ConfigDiagnostic::new(ConfigLayer::Project, ConfigDiagnosticCause::ManualBackupAvailable)
        .about_key("model")
        .recoverable_at("/tmp/settings.json.bak");

    assert_eq!(diagnostic.metadata(), "; key=model; recovery=/tmp/settings.json.bak");
}

#[test]
fn a_setting_that_no_longer_exists_says_what_to_do_about_it() {
    let diagnostic = ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::RetiredSkillMatchFuzzy);
    assert_eq!(
        diagnostic.metadata(),
        "; remove skill_match_fuzzy; skills now load only through explicit invocation or the skill tool"
    );
}

#[test]
fn limits_trogonai_cannot_apply_are_answered_with_what_a_limit_may_be() {
    let diagnostic = ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::InvalidContextLimits)
        .about_key("context_limits");
    assert_eq!(
        diagnostic.metadata(),
        "; key=context_limits; context_limits keys must be documented limit names with a non-negative integer or \"off\" value"
    );
}

#[test]
fn directories_a_session_cannot_be_given_are_answered_with_how_many_it_can() {
    let diagnostic = ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::InvalidAdditionalDirectories);
    assert_eq!(
        diagnostic.metadata(),
        format!(
            "; additional_directories must be an array of at most {MAX_ADDITIONAL_DIRECTORIES} unique absolute directory paths for the current primary workspace"
        )
    );
}

#[test]
fn skill_link_directories_trogonai_cannot_take_are_answered_with_what_they_may_be() {
    let diagnostic = ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::InvalidSkillSymlinkAuthorities);
    assert_eq!(
        diagnostic.metadata(),
        format!(
            "; skill_symlink_authorities must be an array of at most {} absolute directory paths without .. components",
            crate::MAX_SKILL_SYMLINK_AUTHORITIES
        )
    );
}

#[test]
fn a_preference_nobody_is_reading_is_not_announced_at_every_start() {
    let retired = ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::LegacyWorkspacePreferences);
    assert!(!retired.reports_at_startup());

    let malformed = ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::MalformedSettings);
    assert!(malformed.reports_at_startup());
}

#[test]
fn every_cause_is_reported_as_a_name_of_its_own() {
    let causes = [
        ConfigDiagnosticCause::MalformedSettings,
        ConfigDiagnosticCause::SettingsTooLarge,
        ConfigDiagnosticCause::DurablePathUnsafe,
        ConfigDiagnosticCause::PrivateStatePermissionsUnsupported,
        ConfigDiagnosticCause::InvalidModelId,
        ConfigDiagnosticCause::IgnoredProjectUserOnlySetting,
        ConfigDiagnosticCause::LegacyWorkspacePreferences,
        ConfigDiagnosticCause::ManualBackupAvailable,
        ConfigDiagnosticCause::RetiredSkillMatchFuzzy,
        ConfigDiagnosticCause::InvalidContextLimits,
        ConfigDiagnosticCause::InvalidAdditionalDirectories,
        ConfigDiagnosticCause::InvalidSkillSymlinkAuthorities,
    ];
    let mut labels: Vec<&str> = causes.iter().map(|cause| cause.label()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), causes.len());
    assert!(labels.iter().all(|label| !label.is_empty()));
}
