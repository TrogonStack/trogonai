use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::access::DirectoryIdentities;
use crate::root::WorkspaceRoot;

#[test]
fn the_verb_a_command_is_reported_as_comes_from_what_it_was_asked_to_do() {
    assert_eq!(Action::Add(PathBuf::from("/tmp/a")).label(), "add");
    assert_eq!(Action::Remove(PathBuf::from("/tmp/a")).label(), "remove");
    assert_eq!(Action::Clear.label(), "clear");
}

#[test]
fn clearing_every_directory_names_none_of_them() {
    assert_eq!(Action::Clear.path(), None);
    assert_eq!(Action::Add(PathBuf::from("/tmp/a")).path(), Some(Path::new("/tmp/a")));
}

#[test]
fn a_command_that_changed_either_half_of_the_scope_counts_as_a_change() {
    let action = || Action::Remove(PathBuf::from("/tmp/a"));

    assert!(!Mutation::new(action(), false, false).changed());
    assert!(Mutation::new(action(), true, false).changed());
    assert!(Mutation::new(action(), false, true).changed());
}

#[test]
fn a_removal_the_next_launch_would_undo_says_so_only_when_asked_to() {
    let action = Action::Remove(PathBuf::from("/tmp/a"));

    assert!(!Mutation::new(action.clone(), true, true).launch_flag_can_restore());
    assert!(
        Mutation::new(action, true, true)
            .with_launch_flag_can_restore(true)
            .launch_flag_can_restore()
    );
}

/// A filesystem holding the named directories.
fn tree(directories: &[&str]) -> DirectoryIdentities {
    let mut files = MemoryFileSystem::new();
    for directory in directories {
        files = files.with_file(format!("{directory}/.keep"), "");
    }
    DirectoryIdentities::new(Arc::new(files))
}

fn owned(paths: &[&str]) -> Vec<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

/// A session reaching a workspace and the saved directories named here.
fn session(saved: &[&str], command_line: &[&str]) -> WorkspaceAccess {
    let mut directories = vec!["/w"];
    directories.extend_from_slice(saved);
    directories.extend_from_slice(command_line);
    let identities = tree(&directories);
    block_on(WorkspaceAccess::load(
        &identities,
        &WorkspaceRoot::new("/w").expect("static root"),
        &owned(saved),
        &owned(command_line),
        false,
    ))
    .expect("loaded")
}

#[test]
fn a_file_holding_what_was_asked_for_is_a_change_that_went_through() {
    let current = session(&["/a"], &[]);
    let intended = session(&["/a", "/b"], &[]);

    let reconciliation = classify_durable_state(&current, &intended, &owned(&["/a", "/b"]));

    let Reconciliation::Intended(access) = reconciliation else {
        panic!("the file holds what was asked for");
    };
    assert_eq!(access.saved_directories().len(), 2);
}

#[test]
fn a_file_holding_what_was_there_before_is_a_change_that_did_not_happen() {
    let current = session(&["/a"], &[]);
    let intended = session(&["/a", "/b"], &[]);

    let reconciliation = classify_durable_state(&current, &intended, &owned(&["/a"]));

    let Reconciliation::Previous(access) = reconciliation else {
        panic!("the file holds what was there before");
    };
    assert_eq!(access.saved_directories(), vec![Path::new("/a")]);
}

#[test]
fn a_file_somebody_else_wrote_is_one_this_session_will_not_adopt() {
    let current = session(&["/a"], &[]);
    let intended = session(&["/a", "/b"], &[]);

    let reconciliation = classify_durable_state(&current, &intended, &owned(&["/a", "/b", "/w"]));

    assert!(matches!(reconciliation, Reconciliation::Unconfirmed));
}

#[test]
fn the_same_directories_in_another_order_are_not_the_state_that_was_asked_for() {
    let current = session(&["/a"], &[]);
    let intended = session(&["/a", "/b"], &[]);

    let reconciliation = classify_durable_state(&current, &intended, &owned(&["/b", "/a"]));

    assert!(matches!(reconciliation, Reconciliation::Unconfirmed));
}

#[test]
fn a_directory_this_launch_named_is_not_one_the_file_is_expected_to_hold() {
    let current = session(&["/a"], &["/c"]);
    let intended = session(&["/a", "/b"], &["/c"]);

    let reconciliation = classify_durable_state(&current, &intended, &owned(&["/a", "/b"]));

    assert!(
        matches!(reconciliation, Reconciliation::Intended(_)),
        "a directory passed on the command line was never in the file"
    );
}

#[test]
fn the_directory_a_removal_takes_away_is_the_one_the_two_scopes_differ_by() {
    let current = session(&["/a", "/b"], &[]);
    let staged = session(&["/a"], &[]);

    assert_eq!(removed_path(&current, &staged), Some(Path::new("/b")));
}

#[test]
fn a_removal_that_took_nothing_away_names_no_directory() {
    let current = session(&["/a"], &[]);
    let staged = session(&["/a"], &[]);

    assert_eq!(removed_path(&current, &staged), None);
}

/// A settings file that saved these spellings, resolved to themselves.
fn committed(saved: &[&str]) -> CommittedDirectories {
    CommittedDirectories::Saved(SavedDirectories {
        identities: owned(saved),
        sources: owned(saved),
    })
}

#[test]
fn what_the_session_reaches_next_is_what_the_file_ended_up_holding() {
    let staged = session(&["/a", "/b"], &["/c"]);
    let identities = tree(&["/w", "/a", "/b", "/c"]);

    let access = block_on(committed_access(
        &identities,
        &WorkspaceRoot::new("/w").expect("static root"),
        &staged,
        &committed(&["/a"]),
    ))
    .expect("a file trogonai can read");

    assert_eq!(access.saved_directories(), vec![Path::new("/a")]);
    assert_eq!(access.command_line_directories(), vec![Path::new("/c")]);
}

#[test]
fn a_file_naming_directories_a_session_cannot_have_is_not_read_back_at_all() {
    let staged = session(&["/a"], &[]);
    let identities = tree(&["/w", "/a"]);

    let refused = block_on(committed_access(
        &identities,
        &WorkspaceRoot::new("/w").expect("static root"),
        &staged,
        &CommittedDirectories::Unusable,
    ))
    .err();

    assert!(matches!(refused, Some(CommittedError::Unusable)));
}

#[test]
fn a_commit_nobody_can_confirm_against_a_file_trogonai_will_not_act_on_changes_nothing() {
    let current = session(&["/a"], &[]);
    let intended = session(&["/a", "/b"], &[]);

    let reconciliation = reconcile(&current, &intended, &CommittedDirectories::Unusable);

    assert!(matches!(reconciliation, Reconciliation::Unconfirmed));
}

#[test]
fn a_commit_nobody_could_confirm_is_confirmed_by_what_the_file_now_holds() {
    let current = session(&["/a"], &[]);
    let intended = session(&["/a", "/b"], &[]);

    let reconciliation = reconcile(&current, &intended, &committed(&["/a", "/b"]));

    assert!(matches!(reconciliation, Reconciliation::Intended(_)));
}

#[test]
fn every_surface_tells_a_person_the_same_thing_about_the_same_refusal() {
    assert_eq!(WorkspaceRefusal::InvalidPath.reason(), "path is invalid");
    assert_eq!(
        WorkspaceRefusal::UnknownAdditionalDirectory.reason(),
        "directory is not configured as an additional workspace"
    );
    assert_eq!(
        WorkspaceRefusal::PrimaryDirectory.reason(),
        "the primary workspace cannot be added or removed"
    );
    assert_eq!(
        WorkspaceRefusal::TooManyDirectories.reason(),
        "additional directory limit reached"
    );
    assert_eq!(
        WorkspaceRefusal::SettingsPathUnsafe.to_string(),
        "settings path is unsafe"
    );
}

#[test]
fn a_refusal_that_names_a_directory_still_says_only_what_was_wrong_with_it() {
    assert_eq!(
        WorkspaceRefusal::from(&AccessError::PrimaryDirectory(PathBuf::from("/w"))),
        WorkspaceRefusal::PrimaryDirectory
    );
    assert_eq!(
        WorkspaceRefusal::from(&AccessError::UnknownAdditionalDirectory(PathBuf::from("/w/other"))),
        WorkspaceRefusal::UnknownAdditionalDirectory
    );
    assert_eq!(
        WorkspaceRefusal::from(&AccessError::NotDirectory(PathBuf::from("/w/file"))),
        WorkspaceRefusal::NotDirectory
    );
}

#[test]
fn a_failure_with_nothing_to_say_says_so_rather_than_naming_a_cause_it_does_not_know() {
    assert_eq!(
        WorkspaceRefusal::from(&AccessError::Root(crate::root::WorkspaceRootError::Unavailable)),
        WorkspaceRefusal::Unexplained
    );
    assert_eq!(
        WorkspaceRefusal::from(&CommittedError::Unusable).reason(),
        "workspace update failed"
    );
}

#[test]
fn a_directory_refused_after_the_settings_landed_is_refused_for_the_same_reason() {
    let error = CommittedError::Access(AccessError::TooManyDirectories);

    assert_eq!(WorkspaceRefusal::from(&error), WorkspaceRefusal::TooManyDirectories);
}
