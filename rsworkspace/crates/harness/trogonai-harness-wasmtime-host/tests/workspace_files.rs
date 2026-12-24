//! Public contract tests for admitted workspace file resources.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use std::os::unix::fs::PermissionsExt as _;
use trogonai_harness_wasmtime_host::workspace_files::{
    CopyPermissions, MutationTarget, Precondition, WorkspaceChange, WorkspaceFileError, WorkspaceFileLimits,
    WorkspaceFiles, add_to_linker, bindings,
};
use wasmtime::Engine;
use wasmtime::component::{Linker, Resource};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-workspace-files-{label}-{stamp}"));
        fs::create_dir(&path).expect("temporary root");
        Self(path)
    }

    fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.0.join(relative)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn admitted(root: &TempRoot, allow: bool) -> WorkspaceFiles {
    let mut files = WorkspaceFiles::new(
        WorkspaceFileLimits {
            read_bytes: 4,
            staged_write_bytes: 32,
            directory_entries: 2,
            preview_bytes: 4096,
        },
        move |_| allow,
    );
    files.admit("main", &root.0).expect("admitted root");
    files
}

fn absent(path: &str) -> MutationTarget {
    MutationTarget {
        workspace_id: "main".to_owned(),
        relative_path: path.to_owned(),
        expected: Precondition::Absent,
    }
}

#[test]
fn open_resources_are_root_scoped_bounded_and_revision_bound() {
    let root = TempRoot::new("open");
    fs::write(root.path("note.txt"), b"abcdefgh").expect("fixture");
    let mut files = admitted(&root, true);

    let file = files.open("main", "note.txt").expect("open resource");
    assert_eq!(files.read(&file, 2, u32::MAX).expect("bounded read"), b"cdef");
    assert!(matches!(
        files.open("main", "../outside"),
        Err(WorkspaceFileError::EscapedRoot)
    ));

    fs::write(root.path("note.txt"), b"changed").expect("retarget content");
    assert_eq!(files.read(&file, 0, 4), Err(WorkspaceFileError::Conflict));
    files.drop_file(file).expect("resource released");
}

#[cfg(unix)]
#[test]
fn symlinks_are_never_traversed_even_when_they_point_inside_the_root() {
    let root = TempRoot::new("links");
    fs::create_dir(root.path("real")).expect("directory");
    fs::write(root.path("real/note.txt"), b"secret").expect("fixture");
    std::os::unix::fs::symlink(root.path("real"), root.path("alias")).expect("link");
    let mut files = admitted(&root, true);

    assert!(matches!(
        files.open("main", "alias/note.txt"),
        Err(WorkspaceFileError::EscapedRoot)
    ));
}

#[cfg(unix)]
#[test]
fn opened_file_keeps_reading_the_admitted_file_after_an_ancestor_is_retargeted() {
    let root = TempRoot::new("open-race");
    let outside = TempRoot::new("open-race-outside");
    fs::create_dir(root.path("held")).expect("held directory");
    fs::write(root.path("held/note.txt"), b"safedata").expect("fixture");
    fs::write(outside.path("note.txt"), b"outside!").expect("outside fixture");
    let mut files = admitted(&root, true);

    let file = files.open("main", "held/note.txt").expect("open resource");
    fs::rename(root.path("held"), root.path("moved")).expect("rename admitted directory");
    std::os::unix::fs::symlink(&outside.0, root.path("held")).expect("retarget old name");

    assert_eq!(files.read(&file, 0, 8).expect("bounded read"), b"safe");
    assert_eq!(files.read(&file, 4, 8).expect("offset read"), b"data");
    assert_eq!(
        fs::read(outside.path("note.txt")).expect("outside readable"),
        b"outside!"
    );
}

#[cfg(unix)]
#[test]
fn staged_write_commits_through_the_admitted_directory_after_a_symlink_swap() {
    let root = TempRoot::new("commit-race");
    let outside = TempRoot::new("commit-race-outside");
    fs::create_dir(root.path("held")).expect("held directory");
    let mut files = admitted(&root, true);
    let staged = files
        .stage(WorkspaceChange::Write {
            target: absent("held/result.txt"),
            bytes: b"admitted".to_vec(),
        })
        .expect("staged");
    assert!(files.authorize(&staged).expect("authorized"));

    fs::rename(root.path("held"), root.path("moved")).expect("rename admitted directory");
    std::os::unix::fs::symlink(&outside.0, root.path("held")).expect("retarget old name");

    files.commit(staged).expect("descriptor-relative commit");
    assert_eq!(fs::read(root.path("moved/result.txt")).expect("committed"), b"admitted");
    assert!(!outside.path("result.txt").exists());
}

#[test]
fn staging_is_invisible_and_abort_discards_the_host_resource() {
    let root = TempRoot::new("abort");
    let mut files = admitted(&root, true);
    let staged = files
        .stage(WorkspaceChange::Write {
            target: absent("created.txt"),
            bytes: b"created".to_vec(),
        })
        .expect("staged");

    assert!(!root.path("created.txt").exists());
    assert!(files.authorize(&staged).expect("authorized"));
    assert!(!root.path("created.txt").exists());
    files.abort(staged).expect("aborted");
    assert!(!root.path("created.txt").exists());
}

#[test]
fn generated_guest_imports_link_and_resource_drop_aborts() {
    let engine = Engine::default();
    let mut linker = Linker::<WorkspaceFiles>::new(&engine);
    add_to_linker(&mut linker).expect("workspace imports link");

    let root = TempRoot::new("guest-drop");
    let mut files = admitted(&root, true);
    let staged = files
        .stage(WorkspaceChange::Write {
            target: absent("dropped.txt"),
            bytes: b"never committed".to_vec(),
        })
        .expect("staged");
    let guest_resource = Resource::new_own(staged.rep());
    <WorkspaceFiles as bindings::trogonstack::trogonai_tool::workspace_mutate::HostStagedChange>::drop(
        &mut files,
        guest_resource,
    )
    .expect("resource drop");

    assert!(!root.path("dropped.txt").exists());
}

#[test]
fn commit_rechecks_preconditions_after_host_authorization() {
    let root = TempRoot::new("conflict");
    fs::write(root.path("note.txt"), b"old").expect("fixture");
    let mut files = admitted(&root, true);
    let revision = files.stat("main", "note.txt").expect("metadata").revision;
    let staged = files
        .stage(WorkspaceChange::Write {
            target: MutationTarget {
                workspace_id: "main".to_owned(),
                relative_path: "note.txt".to_owned(),
                expected: Precondition::Matches(revision),
            },
            bytes: b"new".to_vec(),
        })
        .expect("staged");
    assert!(files.authorize(&staged).expect("authorized"));

    fs::write(root.path("note.txt"), b"interloper").expect("concurrent change");
    assert_eq!(files.commit(staged), Err(WorkspaceFileError::Conflict));
    assert_eq!(fs::read(root.path("note.txt")).expect("readable"), b"interloper");
}

#[test]
fn denied_and_oversized_changes_never_touch_the_filesystem() {
    let root = TempRoot::new("limits");
    let mut denied = admitted(&root, false);
    let staged = denied
        .stage(WorkspaceChange::Write {
            target: absent("denied.txt"),
            bytes: b"no".to_vec(),
        })
        .expect("staged");
    assert!(!denied.authorize(&staged).expect("policy result"));
    assert_eq!(denied.commit(staged), Err(WorkspaceFileError::Denied));
    assert!(!root.path("denied.txt").exists());

    let mut allowed = admitted(&root, true);
    assert!(matches!(
        allowed.stage(WorkspaceChange::Write {
            target: absent("large.txt"),
            bytes: vec![0; 33],
        }),
        Err(WorkspaceFileError::LimitExceeded)
    ));
    assert!(!root.path("large.txt").exists());
}

#[test]
fn directory_pages_are_bounded_and_cursors_are_path_bound() {
    let root = TempRoot::new("directory");
    fs::create_dir(root.path("one")).expect("directory");
    fs::create_dir(root.path("two")).expect("directory");
    for name in ["a", "b", "c"] {
        fs::write(root.path(format!("one/{name}")), name).expect("fixture");
    }
    let files = admitted(&root, true);

    let first = files.directory("main", "one", None, u32::MAX).expect("page");
    assert_eq!(
        first
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(first.truncated);
    let cursor = first.next.expect("cursor");
    let second = files.directory("main", "one", Some(&cursor), 2).expect("next page");
    assert_eq!(second.entries[0].name, "c");
    assert_eq!(
        files.directory("main", "two", Some(&cursor), 2),
        Err(WorkspaceFileError::Conflict)
    );
}

#[cfg(unix)]
#[test]
fn copy_can_preserve_source_permissions_and_recursive_directories_are_explicit() {
    let root = TempRoot::new("copy");
    fs::write(root.path("source"), b"hello").expect("fixture");
    fs::set_permissions(root.path("source"), fs::Permissions::from_mode(0o751)).expect("mode");
    let mut files = admitted(&root, true);
    let source_revision = files.stat("main", "source").expect("metadata").revision;
    let directory = files
        .stage(WorkspaceChange::CreateDirectory {
            target: absent("nested/destination"),
            parents: true,
        })
        .expect("staged directory");
    assert!(files.authorize(&directory).expect("authorized"));
    files.commit(directory).expect("directory committed");

    let copy = files
        .stage(WorkspaceChange::Copy {
            source: MutationTarget {
                workspace_id: "main".to_owned(),
                relative_path: "source".to_owned(),
                expected: Precondition::Matches(source_revision),
            },
            destination: absent("nested/destination/copied"),
            permissions: CopyPermissions::PreserveSource,
        })
        .expect("staged copy");
    assert!(files.authorize(&copy).expect("authorized"));
    files.commit(copy).expect("copy committed");

    assert_eq!(
        fs::read(root.path("nested/destination/copied")).expect("readable"),
        b"hello"
    );
    assert_eq!(
        fs::metadata(root.path("nested/destination/copied"))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777,
        0o751
    );
}

#[test]
fn rename_moves_between_held_directories_without_reconstructing_a_native_path() {
    let root = TempRoot::new("cross-directory-rename");
    fs::create_dir(root.path("source")).expect("source directory");
    fs::create_dir(root.path("destination")).expect("destination directory");
    fs::write(root.path("source/note.txt"), b"moved").expect("fixture");
    let mut files = admitted(&root, true);
    let revision = files.stat("main", "source/note.txt").expect("metadata").revision;
    let staged = files
        .stage(WorkspaceChange::Rename {
            source: MutationTarget {
                workspace_id: "main".to_owned(),
                relative_path: "source/note.txt".to_owned(),
                expected: Precondition::Matches(revision),
            },
            destination: absent("destination/note.txt"),
        })
        .expect("staged");
    assert!(files.authorize(&staged).expect("authorized"));

    files.commit(staged).expect("renamed");

    assert!(!root.path("source/note.txt").exists());
    assert_eq!(
        fs::read(root.path("destination/note.txt")).expect("destination"),
        b"moved"
    );
}

#[cfg(unix)]
#[test]
fn atomic_replacement_preserves_the_admitted_target_permissions() {
    let root = TempRoot::new("replace-permissions");
    fs::write(root.path("note.txt"), b"old").expect("fixture");
    fs::set_permissions(root.path("note.txt"), fs::Permissions::from_mode(0o640)).expect("mode");
    let mut files = admitted(&root, true);
    let revision = files.stat("main", "note.txt").expect("metadata").revision;
    let staged = files
        .stage(WorkspaceChange::Write {
            target: MutationTarget {
                workspace_id: "main".to_owned(),
                relative_path: "note.txt".to_owned(),
                expected: Precondition::Matches(revision),
            },
            bytes: b"replacement".to_vec(),
        })
        .expect("staged");
    assert!(files.authorize(&staged).expect("authorized"));

    files.commit(staged).expect("committed");

    assert_eq!(fs::read(root.path("note.txt")).expect("content"), b"replacement");
    assert_eq!(
        fs::metadata(root.path("note.txt"))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777,
        0o640
    );
}
