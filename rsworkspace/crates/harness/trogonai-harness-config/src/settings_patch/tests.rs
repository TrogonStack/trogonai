use super::*;
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_workspace::WorkspaceRoot;

fn path(raw: &str) -> DurablePath {
    DurablePath::new(raw).expect("a path a settings file can hold")
}

fn source(raw: &str) -> SavedSource {
    SavedSource::new(raw, WorkspaceRoot::new(raw).expect("an absolute directory"), true)
}

#[test]
fn a_model_name_a_person_padded_is_not_the_name_that_gets_written() {
    assert_eq!(SettingsModel::new(" gpt-5 "), Err(InvalidFieldError::Model));
    assert_eq!(SettingsModel::new("gpt-5\n"), Err(InvalidFieldError::Model));
    assert_eq!(SettingsModel::new("gpt-5").expect("a plain name").as_str(), "gpt-5");
}

#[test]
fn a_model_name_that_could_move_a_cursor_never_reaches_a_settings_file() {
    assert_eq!(SettingsModel::new("gpt\x1b[2Km"), Err(InvalidFieldError::Model));
    assert_eq!(SettingsModel::new("gpt\x7fm"), Err(InvalidFieldError::Model));
}

#[test]
fn a_model_name_longer_than_the_file_will_hold_is_refused_rather_than_cut() {
    let just_fits = "m".repeat(MAX_MODEL_BYTES);
    assert!(SettingsModel::new(just_fits.clone()).is_ok());
    assert_eq!(
        SettingsModel::new(format!("{just_fits}m")),
        Err(InvalidFieldError::Model)
    );
    assert_eq!(SettingsModel::new(""), Err(InvalidFieldError::Model));
}

#[test]
fn a_relative_directory_is_refused_because_it_names_something_else_tomorrow() {
    assert_eq!(
        DurablePath::new("project/src"),
        Err(InvalidFieldError::Path(PathBuf::from("project/src")))
    );
    assert_eq!(DurablePath::new(""), Err(InvalidFieldError::Path(PathBuf::new())));
}

#[test]
fn a_path_with_a_nul_in_it_is_refused_wherever_it_appears() {
    assert_eq!(
        DurablePath::new("/tmp/pro\0ject"),
        Err(InvalidFieldError::Path(PathBuf::from("/tmp/pro\0ject"))),
        "additional directories refuse this patch while a workspace root accepts it"
    );
}

#[test]
fn a_directory_a_settings_file_holds_keeps_the_spelling_it_was_given() {
    assert_eq!(path("/tmp/./project/").as_str(), "/tmp/./project/");
}

#[test]
fn more_directories_than_trogonai_tracks_is_refused_rather_than_truncated() {
    let directories: Vec<DurablePath> = (0..=MAX_ADDITIONAL_DIRECTORIES)
        .map(|index| path(&format!("/tmp/d{index}")))
        .collect();
    let mutation = WorkspaceDirectoryMutation::new(path("/tmp/project"), WorkspaceDirectoryPatch::Clear);
    assert_eq!(
        mutation.with_command_line_directories(directories),
        Err(InvalidFieldError::TooManyDirectories)
    );
}

#[test]
fn one_spelling_named_twice_is_a_state_nobody_could_have_observed() {
    let mutation = WorkspaceDirectoryMutation::new(path("/tmp/project"), WorkspaceDirectoryPatch::Clear);
    assert_eq!(
        mutation.with_observed_sources(vec![source("/tmp/shared"), source("/tmp/shared")]),
        Err(InvalidFieldError::DuplicateSource(PathBuf::from("/tmp/shared")))
    );
}

#[test]
fn what_the_caller_saw_travels_with_the_change_it_decided_on() {
    let mutation = WorkspaceDirectoryMutation::new(path("/tmp/project"), WorkspaceDirectoryPatch::Clear)
        .with_observed_sources(vec![source("/tmp/shared")])
        .expect("one saved source")
        .with_command_line_directories(vec![path("/tmp/run-only")])
        .expect("one launch directory");

    assert_eq!(mutation.observed_sources().len(), 1);
    assert_eq!(mutation.command_line_directories()[0].as_str(), "/tmp/run-only");
    assert_eq!(mutation.workspace_root().as_str(), "/tmp/project");
}

#[test]
fn a_patch_that_asks_for_nothing_is_told_apart_from_one_that_clears_something() {
    assert!(UserSettingsPatch::default().is_empty());
    assert!(
        !UserSettingsPatch {
            credential_source: CredentialSourcePatch::Clear,
            ..UserSettingsPatch::default()
        }
        .is_empty(),
        "removing the key is a change, not the absence of one"
    );
    assert!(
        !UserSettingsPatch {
            credential_source: CredentialSourcePatch::Set(CredentialSource::TrogonaiLogin),
            ..UserSettingsPatch::default()
        }
        .is_empty()
    );
}

#[test]
fn a_change_to_what_trogonai_remembers_is_written_down_before_it_is_believed() {
    let remembering = SettingsMutation::User(UserSettingsPatch {
        prompt_history_enabled: Some(true),
        ..UserSettingsPatch::default()
    });
    assert_eq!(remembering.mutation_mode(), MutationMode::CommitFirst);
    assert_eq!(remembering.mutation_mode().label(), "commit_first");
}

#[test]
fn a_preference_that_fails_to_save_is_still_honoured_by_the_run_that_set_it() {
    let preference = SettingsMutation::User(UserSettingsPatch {
        fast_mode: Some(true),
        ..UserSettingsPatch::default()
    });
    assert_eq!(preference.mutation_mode(), MutationMode::RuntimeFirst);
}

#[test]
fn what_trogonai_is_allowed_to_do_is_written_down_before_it_is_allowed() {
    let permission = SettingsMutation::Permission(PermissionMutation {
        scope: PermissionScope::User,
        patch: PermissionPatch::Reset(AllowlistResetScope::All),
    });
    assert_eq!(permission.mutation_mode(), MutationMode::CommitFirst);
    assert_eq!(
        SettingsMutation::WorkspaceDirectory(WorkspaceDirectoryMutation::new(
            path("/tmp/project"),
            WorkspaceDirectoryPatch::Clear,
        ))
        .mutation_mode(),
        MutationMode::CommitFirst
    );
}

#[test]
fn a_permission_change_lands_in_the_file_its_scope_names() {
    let user = SettingsMutation::Permission(PermissionMutation {
        scope: PermissionScope::User,
        patch: PermissionPatch::Add(PermissionRule::new("bash", "git status", PermissionAction::Allow)),
    });
    assert_eq!(user.scope(), SettingsScope::User);

    let local = SettingsMutation::Permission(PermissionMutation {
        scope: PermissionScope::Local(path("/tmp/project")),
        patch: PermissionPatch::Remove {
            category: GlobPattern::from("bash"),
            pattern: GlobPattern::from("git status"),
        },
    });
    assert_eq!(local.scope(), SettingsScope::Local);
}

#[test]
fn a_workspace_change_never_lands_in_the_file_that_follows_the_person() {
    assert_eq!(
        SettingsMutation::WorkspaceDirectory(WorkspaceDirectoryMutation::new(
            path("/tmp/project"),
            WorkspaceDirectoryPatch::Add(path("/tmp/shared")),
        ))
        .scope(),
        SettingsScope::Local
    );
    assert_eq!(
        SettingsMutation::User(UserSettingsPatch::default()).scope(),
        SettingsScope::User
    );
}

#[test]
fn each_kind_of_change_names_itself_the_same_way_every_time() {
    assert_eq!(
        SettingsMutation::User(UserSettingsPatch::default()).operation(),
        "user_patch"
    );
    assert_eq!(
        SettingsMutation::WorkspaceDirectory(WorkspaceDirectoryMutation::new(
            path("/tmp/project"),
            WorkspaceDirectoryPatch::Clear,
        ))
        .operation(),
        "workspace_directory_patch"
    );
    assert_eq!(
        SettingsMutation::Permission(PermissionMutation {
            scope: PermissionScope::User,
            patch: PermissionPatch::Reset(AllowlistResetScope::Tools),
        })
        .operation(),
        "permission_patch"
    );
}

#[test]
fn a_directory_or_permission_change_always_asks_for_something() {
    assert!(
        !SettingsMutation::WorkspaceDirectory(WorkspaceDirectoryMutation::new(
            path("/tmp/project"),
            WorkspaceDirectoryPatch::Clear,
        ))
        .is_empty(),
        "clearing everything is the change"
    );
    assert!(
        !SettingsMutation::Permission(PermissionMutation {
            scope: PermissionScope::User,
            patch: PermissionPatch::Reset(AllowlistResetScope::All),
        })
        .is_empty()
    );
    assert!(SettingsMutation::User(UserSettingsPatch::default()).is_empty());
}

#[test]
fn a_permission_scope_hands_back_the_workspace_only_when_it_is_about_one() {
    assert!(PermissionScope::User.workspace_root().is_none());
    assert_eq!(
        PermissionScope::Local(path("/tmp/project"))
            .workspace_root()
            .map(DurablePath::as_str),
        Some("/tmp/project")
    );
}

#[test]
fn a_settings_store_that_can_write_says_so_apart_from_one_that_has_nothing() {
    assert_ne!(Availability::Writable, Availability::ReadOnlyAbsent);
    assert_ne!(Availability::Unavailable, Availability::ReadOnlyAbsent);
    assert_ne!(OpenMode::ReadOnly, OpenMode::Writable);
}

#[test]
fn a_statusline_line_is_named_beside_whether_it_shows() {
    let patch = StatuslineItemPatch {
        item: StatuslineItem::Context,
        enabled: false,
    };
    assert_eq!(patch.item, StatuslineItem::Context);
    assert!(!patch.enabled);
}
