#![allow(clippy::expect_used)]
//! Directories joining, leaving, and going missing from a session's scope.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{FileSystem, FsError, Metadata};
use trogonai_harness_types::FileIdentity;
use trogonai_harness_workspace::{
    AccessError, DirectoryIdentities, MAX_ADDITIONAL_DIRECTORIES, WorkspaceAccess, WorkspaceRoot,
};

/// A filesystem holding the named directories.
///
/// The in-memory host infers a directory from something being stored beneath
/// it, so each one is given a file to hold its place.
fn tree(directories: &[&str]) -> DirectoryIdentities {
    let mut files = MemoryFileSystem::new();
    for directory in directories {
        files = files.with_file(format!("{directory}/.keep"), "");
    }
    DirectoryIdentities::new(Arc::new(files))
}

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("static root")
}

fn owned(paths: &[&str]) -> Vec<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

/// A host whose `canonicalize` fails one exact path the way a broken ancestor
/// would, so the leniency `WorkspaceAccess::refreshed` extends to that failure
/// can be exercised without a real symlink loop or a revoked permission bit.
///
/// Every other call goes to the inner host untouched, so this only stands in
/// for the one thing under test rather than for the filesystem as a whole.
struct Obstructed {
    inner: MemoryFileSystem,
    blocked: PathBuf,
    error: fn(PathBuf) -> FsError,
}

impl Obstructed {
    fn new(inner: MemoryFileSystem, blocked: &str, error: fn(PathBuf) -> FsError) -> Self {
        Self {
            inner,
            blocked: PathBuf::from(blocked),
            error,
        }
    }
}

#[async_trait]
impl FileSystem for Obstructed {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.inner.read(path).await
    }

    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        self.inner.write(path, contents).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(path).await
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(path).await
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.inner.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.inner.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        if path == self.blocked {
            return Err((self.error)(path.to_path_buf()));
        }
        self.inner.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.inner.read_link(path).await
    }

    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.inner.entry_identity(path).await
    }
}

#[test]
fn a_directory_named_by_configuration_and_by_the_command_line_takes_one_slot() {
    let identities = tree(&["/w", "/shared", "/docs"]);

    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/shared", "/docs"]),
        &owned(&["/shared"]),
        false,
    ))
    .expect("loaded");

    assert_eq!(access.directories().len(), 2);
    let shared = &access.directories()[0];
    assert_eq!(shared.path(), Path::new("/shared"));
    assert!(
        shared.is_saved() && shared.is_from_command_line(),
        "one directory reached from two sources is still one directory"
    );
}

#[test]
fn a_saved_directory_that_is_not_there_keeps_its_place_and_leaves_the_scope() {
    let identities = tree(&["/w"]);

    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/unplugged/drive"]),
        &[],
        false,
    ))
    .expect("loaded");

    let entry = &access.directories()[0];
    assert_eq!(entry.path(), Path::new("/unplugged/drive"));
    assert!(!entry.is_available());
    assert!(
        access.scope(root("/w")).additional().is_empty(),
        "nothing may be reached through a directory that is not there"
    );
    assert!(
        !access.saved_sources()[0].is_identity_canonical(),
        "the identity was worked out lexically, so it is not yet the real path"
    );
}

#[test]
fn a_directory_that_came_back_is_reachable_again_without_being_added_twice() {
    let absent = tree(&["/w"]);
    let access = block_on(WorkspaceAccess::load(
        &absent,
        &root("/w"),
        &owned(&["/shared"]),
        &[],
        false,
    ))
    .expect("loaded");
    assert!(!access.directories()[0].is_available());

    let present = tree(&["/w", "/shared"]);
    let refreshed = block_on(access.refreshed(&present, &root("/w")))
        .expect("refreshed")
        .expect("availability changed, so there is a replacement");

    assert!(refreshed.directories()[0].is_available());
    assert_eq!(
        refreshed.scope(root("/w")).additional(),
        &[root("/shared")],
        "the directory is in scope again, and the user said so only once"
    );
}

#[test]
fn a_refresh_that_finds_nothing_new_reports_no_change() {
    let identities = tree(&["/w", "/shared"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/shared"]),
        &[],
        false,
    ))
    .expect("loaded");

    assert!(
        block_on(access.refreshed(&identities, &root("/w")))
            .expect("refreshed")
            .is_none(),
        "a replacement nobody can tell apart is a rewrite of state for no reason"
    );
}

#[test]
fn a_suppressed_launch_withholds_saved_directories_and_keeps_the_command_line_ones() {
    let identities = tree(&["/w", "/shared", "/docs"]);

    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/shared"]),
        &owned(&["/docs"]),
        true,
    ))
    .expect("loaded");

    assert_eq!(access.directories().len(), 2);
    assert_eq!(
        access.scope(root("/w")).additional(),
        &[root("/docs")],
        "suppression withholds what configuration asked for, not what this invocation did"
    );
    assert_eq!(
        access.saved_directories(),
        vec![Path::new("/shared")],
        "the suppressed directory is still written back, or the next launch loses it"
    );
}

#[test]
fn adding_a_directory_the_session_already_reaches_changes_nothing() {
    let identities = tree(&["/w", "/shared"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/shared"]),
        &[],
        false,
    ))
    .expect("loaded");

    let again = block_on(access.with_saved(&identities, &root("/w"), Path::new("/shared"))).expect("added");

    assert_eq!(again.directories().len(), 1);
    assert_eq!(again.saved_sources().len(), 1);
}

#[test]
fn a_directory_added_from_the_command_line_can_then_be_saved() {
    let identities = tree(&["/w", "/shared"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &[],
        &owned(&["/shared"]),
        false,
    ))
    .expect("loaded");

    let saved = block_on(access.with_saved(&identities, &root("/w"), Path::new("/shared"))).expect("added");

    assert_eq!(saved.directories().len(), 1);
    let entry = &saved.directories()[0];
    assert!(entry.is_saved() && entry.is_from_command_line());
    assert_eq!(saved.saved_directories(), vec![Path::new("/shared")]);
}

#[test]
fn a_directory_can_be_removed_by_the_name_it_was_added_under() {
    let identities = tree(&["/w"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/unplugged/drive"]),
        &[],
        false,
    ))
    .expect("loaded");

    let removed = block_on(access.without(&identities, &root("/w"), Path::new("/unplugged/drive"))).expect("removed");

    assert!(removed.directories().is_empty());
    assert!(
        removed.saved_sources().is_empty(),
        "the spelling goes with the directory, or the next launch resurrects it"
    );
}

#[test]
fn a_removal_naming_a_directory_the_session_never_carried_is_refused() {
    let identities = tree(&["/w", "/elsewhere"]);
    let access = WorkspaceAccess::empty(false);

    assert!(matches!(
        block_on(access.without(&identities, &root("/w"), Path::new("/elsewhere"))),
        Err(AccessError::UnknownAdditionalDirectory(_))
    ));
}

#[test]
fn the_primary_root_cannot_also_be_an_additional_directory() {
    let identities = tree(&["/w"]);
    let access = WorkspaceAccess::empty(false);

    assert!(matches!(
        block_on(access.with_saved(&identities, &root("/w"), Path::new("/w"))),
        Err(AccessError::PrimaryDirectory(_))
    ));
}

#[test]
fn a_file_is_not_a_directory_a_session_can_reach_into() {
    let files = MemoryFileSystem::new()
        .with_file("/w/.keep", "")
        .with_file("/notes.txt", "hi");
    let identities = DirectoryIdentities::new(Arc::new(files));
    let access = WorkspaceAccess::empty(false);

    assert!(matches!(
        block_on(access.with_saved(&identities, &root("/w"), Path::new("/notes.txt"))),
        Err(AccessError::NotDirectory(_))
    ));
}

#[test]
fn a_relative_directory_is_resolved_against_the_primary_root() {
    let identities = tree(&["/w", "/shared"]);
    let access = WorkspaceAccess::empty(false);

    let added = block_on(access.with_saved(&identities, &root("/w"), Path::new("../shared"))).expect("added");

    assert_eq!(added.directories()[0].path(), Path::new("/shared"));
}

#[test]
fn a_session_refuses_more_directories_than_it_can_carry() {
    let names: Vec<String> = (0..=MAX_ADDITIONAL_DIRECTORIES)
        .map(|index| format!("/d{index}"))
        .collect();
    let mut directories: Vec<&str> = names.iter().map(String::as_str).collect();
    directories.push("/w");
    let identities = tree(&directories);

    assert!(matches!(
        block_on(WorkspaceAccess::load(
            &identities,
            &root("/w"),
            &names.iter().map(PathBuf::from).collect::<Vec<_>>(),
            &[],
            false,
        )),
        Err(AccessError::TooManyDirectories)
    ));
}

#[test]
fn a_relaunch_keeps_saved_directories_and_replaces_the_command_line_ones() {
    let identities = tree(&["/w", "/shared", "/docs", "/scratch"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/shared"]),
        &owned(&["/docs"]),
        false,
    ))
    .expect("loaded");

    let relaunched =
        block_on(access.relaunched(&identities, &root("/w"), &owned(&["/scratch"]), false)).expect("relaunched");

    assert_eq!(relaunched.command_line_directories(), vec![Path::new("/scratch")]);
    assert_eq!(relaunched.saved_directories(), vec![Path::new("/shared")]);
    assert!(
        access.command_line_source_removed(&relaunched),
        "the caller has to be told a directory the last invocation asked for is gone"
    );
}

#[test]
fn a_saved_directory_deactivates_rather_than_hard_failing_refresh_when_its_ancestor_stops_being_a_directory() {
    let identities = tree(&["/w", "/parent/shared"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/parent/shared"]),
        &[],
        false,
    ))
    .expect("loaded");
    assert!(access.directories()[0].is_available());

    let ancestor_became_a_file = DirectoryIdentities::new(Arc::new(Obstructed::new(
        MemoryFileSystem::new().with_file("/w/.keep", ""),
        "/parent/shared",
        FsError::WrongKind,
    )));

    let refreshed = block_on(access.refreshed(&ancestor_became_a_file, &root("/w")))
        .expect("a broken ancestor deactivates the directory instead of failing the whole refresh")
        .expect("availability changed, so there is a replacement");

    assert!(!refreshed.directories()[0].is_available());
    assert!(
        refreshed.scope(root("/w")).additional().is_empty(),
        "nothing may be reached through a directory behind an ancestor that is not a directory"
    );
}

/// What a host reports for a symlink loop, an over-long name, or an I/O
/// failure: something went wrong that no modelled kind covers.
fn unnameable(path: PathBuf) -> FsError {
    FsError::Other {
        path,
        message: "too many levels of symbolic links".to_owned(),
    }
}

#[test]
fn a_saved_directory_deactivates_rather_than_hard_failing_refresh_when_its_ancestor_loops() {
    let identities = tree(&["/w", "/parent/shared"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/parent/shared"]),
        &[],
        false,
    ))
    .expect("loaded");
    assert!(access.directories()[0].is_available());

    let ancestor_loops = DirectoryIdentities::new(Arc::new(Obstructed::new(
        MemoryFileSystem::new().with_file("/w/.keep", ""),
        "/parent/shared",
        unnameable,
    )));

    let refreshed = block_on(access.refreshed(&ancestor_loops, &root("/w")))
        .expect("a symlink loop deactivates the directory instead of failing the whole refresh")
        .expect("availability changed, so there is a replacement");

    assert!(!refreshed.directories()[0].is_available());
    assert!(
        refreshed.scope(root("/w")).additional().is_empty(),
        "nothing may be reached through a directory the host cannot name at all"
    );
}

#[test]
fn a_saved_directory_deactivates_rather_than_hard_failing_refresh_when_the_host_refuses_its_ancestor() {
    let identities = tree(&["/w", "/parent/shared"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/parent/shared"]),
        &[],
        false,
    ))
    .expect("loaded");
    assert!(access.directories()[0].is_available());

    let ancestor_denied = DirectoryIdentities::new(Arc::new(Obstructed::new(
        MemoryFileSystem::new().with_file("/w/.keep", ""),
        "/parent/shared",
        FsError::PermissionDenied,
    )));

    let refreshed = block_on(access.refreshed(&ancestor_denied, &root("/w")))
        .expect("a permission refusal deactivates the directory instead of failing the whole refresh")
        .expect("availability changed, so there is a replacement");

    assert!(!refreshed.directories()[0].is_available());
    assert!(
        refreshed.scope(root("/w")).additional().is_empty(),
        "nothing may be reached through a directory the host now refuses to resolve"
    );
}

#[test]
fn clearing_leaves_the_session_reaching_nothing_but_its_own_root() {
    let identities = tree(&["/w", "/shared"]);
    let access = block_on(WorkspaceAccess::load(
        &identities,
        &root("/w"),
        &owned(&["/shared"]),
        &[],
        false,
    ))
    .expect("loaded");

    let cleared = access.cleared();

    assert!(cleared.directories().is_empty());
    assert!(cleared.saved_sources().is_empty());
    assert_eq!(cleared.scope(root("/w")).roots(), &[root("/w")]);
}
