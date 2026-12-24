//! Complete native directory snapshots at the exported workspace boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
use std::ffi::OsString;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt;
use trogonai_harness_host::DirectoryEntryLimit;
use trogonai_harness_types::FileKind;
use trogonai_harness_wasmtime_host::workspace_files::{
    CopyPermissions, MutationTarget, Precondition, WorkspaceChange, WorkspaceFileError, WorkspaceFileLimits,
    WorkspaceFiles, WorkspaceRevision,
};

const SNAPSHOT_CAPACITY: usize = 4096;
static NEXT_TEMP_ROOT: AtomicUsize = AtomicUsize::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        for _ in 0..64 {
            let sequence = NEXT_TEMP_ROOT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "trogonai-directory-snapshot-{}-{stamp}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("temporary root: {error}"),
            }
        }
        panic!("temporary root names remained occupied");
    }

    fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.0.join(relative)
    }

    fn populate(&self, relative: &str, count: usize, prefix: &str) {
        for index in 0..count {
            fs::write(self.path(relative).join(format!("{prefix}{index:04}")), b"").expect("fixture child");
        }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn admitted(root: &TempRoot, allow: bool) -> WorkspaceFiles {
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), move |_| allow);
    files.admit("main", &root.0).expect("admitted root");
    files
}

fn target(path: &str, expected: Precondition) -> MutationTarget {
    MutationTarget {
        workspace_id: "main".to_owned(),
        relative_path: path.to_owned(),
        expected,
    }
}

fn rename(revision: WorkspaceRevision) -> WorkspaceChange {
    WorkspaceChange::Rename {
        source: target("crowded", Precondition::Matches(revision)),
        destination: target("renamed", Precondition::Absent),
    }
}

fn crowded() -> TempRoot {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("crowded directory");
    root.populate("crowded", SNAPSHOT_CAPACITY + 1, "item-");
    root
}

#[test]
fn root_stat_refuses_an_incomplete_raw_snapshot() {
    let root = TempRoot::new();
    root.populate("", SNAPSHOT_CAPACITY + 1, "item-");
    assert_eq!(
        admitted(&root, true).stat("main", ""),
        Err(WorkspaceFileError::LimitExceeded)
    );
}

#[test]
fn nested_directory_stat_refuses_an_incomplete_raw_snapshot() {
    let root = crowded();
    assert_eq!(
        admitted(&root, true).stat("main", "crowded"),
        Err(WorkspaceFileError::LimitExceeded)
    );
}

#[test]
fn a_tiny_or_empty_page_cannot_bypass_complete_snapshot_capacity() {
    let root = crowded();
    let files = admitted(&root, true);
    for page_size in [0, 1, u32::MAX] {
        assert_eq!(
            files.directory("main", "crowded", None, page_size),
            Err(WorkspaceFileError::LimitExceeded),
            "page size {page_size}"
        );
    }
}

#[test]
fn listing_a_small_parent_refuses_an_oversized_child_revision() {
    let root = crowded();
    assert_eq!(
        admitted(&root, true).directory("main", "", None, 1),
        Err(WorkspaceFileError::LimitExceeded)
    );
}

#[test]
fn hidden_children_spend_raw_snapshot_capacity() {
    let root = TempRoot::new();
    root.populate("", SNAPSHOT_CAPACITY + 1, ".hidden-");
    let files = admitted(&root, true);
    assert_eq!(files.stat("main", ""), Err(WorkspaceFileError::LimitExceeded));
    assert_eq!(
        files.directory("main", "", None, 1),
        Err(WorkspaceFileError::LimitExceeded)
    );
}

#[test]
fn staging_directory_preconditions_refuses_capacity_before_conflict() {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("directory");
    root.populate("crowded", SNAPSHOT_CAPACITY, "item-");
    let mut files = admitted(&root, true);
    let revision = files.stat("main", "crowded").expect("complete revision").revision;
    fs::write(root.path("crowded/growth"), b"").expect("growth");
    assert_eq!(
        files.stage(rename(revision)).err(),
        Some(WorkspaceFileError::LimitExceeded)
    );
    assert!(root.path("crowded").is_dir());
    assert!(!root.path("renamed").exists());
}

#[test]
fn commit_revalidation_refuses_capacity_before_mutation() {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("directory");
    root.populate("crowded", SNAPSHOT_CAPACITY, "item-");
    let mut files = admitted(&root, true);
    let revision = files.stat("main", "crowded").expect("complete revision").revision;
    let staged = files.stage(rename(revision)).expect("staged while complete");
    let staged_rep = staged.rep();
    fs::write(root.path("crowded/growth"), b"").expect("growth");
    assert!(files.authorize(&staged).expect("authorization remains preview only"));
    assert_eq!(files.commit(staged), Err(WorkspaceFileError::LimitExceeded));
    assert!(root.path("crowded").is_dir());
    assert!(!root.path("renamed").exists());
    assert_eq!(
        files.abort(wasmtime::component::Resource::new_own(staged_rep)),
        Err(WorkspaceFileError::InvalidResource)
    );
}

#[test]
fn exact_capacity_remains_complete_and_lexical_pages_do_not_skip_children() {
    let root = TempRoot::new();
    root.populate("", SNAPSHOT_CAPACITY, "item-");
    let files = admitted(&root, true);
    assert_eq!(
        files.stat("main", "").expect("exact capacity").kind,
        FileKind::Directory
    );
    let mut names = Vec::new();
    let mut cursor = None;
    loop {
        let page = files
            .directory("main", "", cursor.as_deref(), u32::MAX)
            .expect("complete page");
        assert!(page.entries.len() <= WorkspaceFileLimits::default().directory_entries);
        names.extend(page.entries.into_iter().map(|entry| entry.name));
        assert_eq!(page.truncated, page.next.is_some());
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        names,
        (0..SNAPSHOT_CAPACITY)
            .map(|index| format!("item-{index:04}"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn named_file_and_small_subdirectory_do_not_inventory_a_wide_ancestor() {
    let root = crowded();
    fs::write(root.path("crowded/known.txt"), b"known").expect("named file");
    fs::create_dir(root.path("crowded/small")).expect("small directory");
    fs::write(root.path("crowded/small/only"), b"one").expect("small child");
    let mut files = admitted(&root, true);
    assert_eq!(files.stat("main", "crowded/known.txt").expect("named stat").len, 5);
    let file = files.open("main", "crowded/known.txt").expect("named open");
    assert_eq!(files.read(&file, 0, 5).expect("named read"), b"known");
    assert_eq!(
        files.stat("main", "crowded/small").expect("small stat").kind,
        FileKind::Directory
    );
    let page = files.directory("main", "crowded/small", None, 1).expect("small page");
    assert_eq!(page.entries[0].name, "only");
}

#[test]
fn denied_commit_precedes_snapshot_revalidation_after_growth() {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("directory");
    let mut files = admitted(&root, false);
    let revision = files.stat("main", "crowded").expect("complete revision").revision;
    let staged = files.stage(rename(revision)).expect("staged");
    root.populate("crowded", SNAPSHOT_CAPACITY + 1, "item-");
    assert!(!files.authorize(&staged).expect("denied"));
    assert_eq!(files.commit(staged), Err(WorkspaceFileError::Denied));
    assert!(root.path("crowded").is_dir());
    assert!(!root.path("renamed").exists());
}

#[test]
fn trusted_snapshot_capacity_is_independent_from_the_requested_page_size() {
    let root = TempRoot::new();
    root.populate("", 3, "item-");
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true)
        .with_directory_snapshot_limit(DirectoryEntryLimit::new(NonZeroUsize::new(2).expect("positive")));
    files.admit("main", &root.0).expect("admitted");
    assert_eq!(files.stat("main", ""), Err(WorkspaceFileError::LimitExceeded));
    assert_eq!(
        files.directory("main", "", None, 1),
        Err(WorkspaceFileError::LimitExceeded)
    );
    let mut generous = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true)
        .with_directory_snapshot_limit(DirectoryEntryLimit::new(NonZeroUsize::new(3).expect("positive")));
    generous.admit("main", &root.0).expect("admitted");
    assert!(generous.stat("main", "").is_ok());
    assert_eq!(
        generous
            .directory("main", "", None, 1)
            .expect("small page")
            .entries
            .len(),
        1
    );
}

#[test]
fn a_complete_revision_preserves_the_name_and_kind_digest_bytes() {
    let root = TempRoot::new();
    fs::write(root.path("a"), b"first").expect("file");
    fs::create_dir(root.path("b")).expect("directory");
    let files = admitted(&root, true);
    let before = files.stat("main", "").expect("complete root").revision;
    assert_eq!(
        before.content_bytes(),
        [
            20, 82, 188, 55, 105, 231, 4, 140, 167, 127, 44, 122, 160, 30, 186, 201, 73, 82, 75, 24, 235, 144, 88, 87,
            192, 240, 187, 0, 215, 192, 23, 198,
        ]
    );
    fs::write(root.path("a"), b"changed file content").expect("same name and kind");
    assert_eq!(files.stat("main", "").expect("same inventory").revision, before);
    let page = files.directory("main", "", None, 2).expect("complete child metadata");
    assert_eq!(
        page.entries.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(page.entries[1].metadata.kind, FileKind::Directory);
}

#[test]
fn cursors_remain_bound_to_workspace_path_and_complete_revision() {
    for mutation in ["add", "remove", "rename", "kind"] {
        let root = TempRoot::new();
        fs::create_dir(root.path("one")).expect("directory");
        fs::create_dir(root.path("two")).expect("directory");
        fs::write(root.path("one/a"), b"").expect("first file");
        fs::write(root.path("one/b"), b"").expect("second file");
        let mut files = admitted(&root, true);
        files.admit("other", &root.0).expect("another workspace");
        let cursor = files
            .directory("main", "one", None, 1)
            .expect("first page")
            .next
            .expect("cursor");
        assert_eq!(
            files.directory("other", "one", Some(&cursor), 1),
            Err(WorkspaceFileError::Conflict)
        );
        assert_eq!(
            files.directory("main", "two", Some(&cursor), 1),
            Err(WorkspaceFileError::Conflict)
        );
        match mutation {
            "add" => fs::write(root.path("one/c"), b"").expect("add child"),
            "remove" => fs::remove_file(root.path("one/b")).expect("remove child"),
            "rename" => fs::rename(root.path("one/b"), root.path("one/c")).expect("rename child"),
            "kind" => {
                fs::remove_file(root.path("one/b")).expect("remove file");
                fs::create_dir(root.path("one/b")).expect("replace with directory");
            }
            _ => unreachable!(),
        }
        assert_eq!(
            files.directory("main", "one", Some(&cursor), 1),
            Err(WorkspaceFileError::Conflict),
            "{mutation}"
        );
    }
}

#[test]
fn in_capacity_directory_rename_commits_and_visible_growth_still_conflicts() {
    for grow in [false, true] {
        let root = TempRoot::new();
        fs::create_dir(root.path("crowded")).expect("directory");
        fs::write(root.path("crowded/a"), b"").expect("child");
        let mut files = admitted(&root, true);
        let revision = files.stat("main", "crowded").expect("complete").revision;
        let staged = files.stage(rename(revision)).expect("staged");
        assert!(files.authorize(&staged).expect("authorized"));
        if grow {
            fs::write(root.path("crowded/b"), b"").expect("growth within capacity");
            assert_eq!(files.commit(staged), Err(WorkspaceFileError::Conflict));
            assert!(root.path("crowded").is_dir());
            assert!(!root.path("renamed").exists());
        } else {
            files.commit(staged).expect("complete rename");
            assert!(!root.path("crowded").exists());
            assert!(root.path("renamed/a").is_file());
        }
    }
}

#[test]
fn staging_every_directory_revision_route_refuses_an_incomplete_snapshot() {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("directory");
    root.populate("crowded", 2, "child-");
    fs::write(root.path("file"), b"file").expect("regular source");
    let generous = admitted(&root, true);
    let directory_revision = generous.stat("main", "crowded").expect("generous complete").revision;
    let file_revision = generous.stat("main", "file").expect("file revision").revision;
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true)
        .with_directory_snapshot_limit(DirectoryEntryLimit::new(NonZeroUsize::new(1).expect("positive")));
    files.admit("main", &root.0).expect("admitted");
    let directory_target = || target("crowded", Precondition::Matches(directory_revision.clone()));
    let file_target = || target("file", Precondition::Matches(file_revision.clone()));
    let absent_target = || target("new", Precondition::Absent);
    let changes = [
        WorkspaceChange::Remove(directory_target()),
        WorkspaceChange::Write {
            target: directory_target(),
            bytes: vec![],
        },
        WorkspaceChange::Rename {
            source: directory_target(),
            destination: absent_target(),
        },
        WorkspaceChange::Rename {
            source: file_target(),
            destination: directory_target(),
        },
        WorkspaceChange::Copy {
            source: directory_target(),
            destination: absent_target(),
            permissions: CopyPermissions::HostDefaults,
        },
        WorkspaceChange::Copy {
            source: file_target(),
            destination: directory_target(),
            permissions: CopyPermissions::HostDefaults,
        },
    ];
    for change in changes {
        let label = format!("{change:?}");
        assert_eq!(
            files.stage(change).err(),
            Some(WorkspaceFileError::LimitExceeded),
            "{label}"
        );
    }
    assert!(root.path("crowded").is_dir());
    assert_eq!(fs::read(root.path("file")).expect("unchanged regular source"), b"file");
    assert!(!root.path("new").exists());
}

#[test]
fn commit_revalidates_a_directory_destination_before_rename_effects() {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("destination directory");
    fs::create_dir(root.path("source")).expect("source directory");
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true)
        .with_directory_snapshot_limit(DirectoryEntryLimit::new(NonZeroUsize::new(1).expect("positive")));
    files.admit("main", &root.0).expect("admitted");
    let source = files.stat("main", "source").expect("source revision").revision;
    let destination = files.stat("main", "crowded").expect("destination revision").revision;
    let staged = files
        .stage(WorkspaceChange::Rename {
            source: target("source", Precondition::Matches(source)),
            destination: target("crowded", Precondition::Matches(destination)),
        })
        .expect("staged complete directories");
    assert!(files.authorize(&staged).expect("authorized"));
    root.populate("crowded", 2, "growth-");
    assert_eq!(files.commit(staged), Err(WorkspaceFileError::LimitExceeded));
    assert!(root.path("source").is_dir());
    assert!(root.path("crowded/growth-0000").is_file());
}

#[cfg(target_os = "linux")]
fn add_opaque_children(root: &TempRoot, relative: &str, count: usize) {
    for index in 0..count {
        let mut name = vec![0xff];
        name.extend_from_slice(format!("opaque-{index:04}").as_bytes());
        fs::write(root.path(relative).join(OsString::from_vec(name)), b"").expect("opaque native child");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn opaque_names_are_charged_before_utf8_projection() {
    let root = TempRoot::new();
    add_opaque_children(&root, "", SNAPSHOT_CAPACITY);
    let files = admitted(&root, true);
    let revision = files.stat("main", "").expect("exact raw capacity").revision;
    assert_eq!(
        revision.content_bytes(),
        trogonai_harness_types::ContentHash::of(&[]).as_bytes().to_owned()
    );
    assert!(
        files
            .directory("main", "", None, 1)
            .expect("complete empty projection")
            .entries
            .is_empty()
    );
    fs::write(root.path(OsString::from_vec(vec![0xfe])), b"").expect("raw growth");
    assert_eq!(files.stat("main", ""), Err(WorkspaceFileError::LimitExceeded));
    assert_eq!(
        files.directory("main", "", None, 1),
        Err(WorkspaceFileError::LimitExceeded)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_valid_cursor_is_refused_after_opaque_raw_growth() {
    let root = TempRoot::new();
    fs::write(root.path("a"), b"").expect("first file");
    fs::write(root.path("b"), b"").expect("second file");
    let files = admitted(&root, true);
    let cursor = files
        .directory("main", "", None, 1)
        .expect("first page")
        .next
        .expect("cursor");
    add_opaque_children(&root, "", SNAPSHOT_CAPACITY - 1);
    assert_eq!(
        files.directory("main", "", Some(&cursor), 1),
        Err(WorkspaceFileError::LimitExceeded)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn staging_refuses_opaque_growth_without_an_addressable_revision_change() {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("directory");
    fs::write(root.path("crowded/a"), b"").expect("first file");
    fs::write(root.path("crowded/b"), b"").expect("second file");
    let mut files = admitted(&root, true);
    let revision = files.stat("main", "crowded").expect("complete").revision;
    add_opaque_children(&root, "crowded", SNAPSHOT_CAPACITY - 1);
    assert_eq!(
        files.stage(rename(revision)).err(),
        Some(WorkspaceFileError::LimitExceeded)
    );
    assert!(root.path("crowded").is_dir());
    assert!(!root.path("renamed").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn commit_refuses_opaque_growth_without_an_addressable_revision_change() {
    let root = TempRoot::new();
    fs::create_dir(root.path("crowded")).expect("directory");
    fs::write(root.path("crowded/a"), b"").expect("first file");
    fs::write(root.path("crowded/b"), b"").expect("second file");
    let mut files = admitted(&root, true);
    let revision = files.stat("main", "crowded").expect("complete").revision;
    let staged = files.stage(rename(revision)).expect("staged");
    assert!(files.authorize(&staged).expect("authorized"));
    add_opaque_children(&root, "crowded", SNAPSHOT_CAPACITY - 1);
    assert_eq!(files.commit(staged), Err(WorkspaceFileError::LimitExceeded));
    assert!(root.path("crowded").is_dir());
    assert!(!root.path("renamed").exists());
}

fn names(entries: &trogonai_harness_wasmtime_host::workspace_files::NamedEntries) -> Vec<&str> {
    entries.entries.iter().map(|entry| entry.name.as_str()).collect()
}

#[test]
fn naming_entries_lists_a_parent_whose_revision_would_refuse_its_oversized_child() {
    let root = crowded();
    let files = admitted(&root, true);

    let named = files.entries("main", "", 200).expect("naming opens no child");

    assert_eq!(names(&named), ["crowded"]);
    assert_eq!(named.entries[0].kind, FileKind::Directory);
    assert!(!named.truncated);
    assert_eq!(
        files.directory("main", "", None, 1),
        Err(WorkspaceFileError::LimitExceeded),
        "a page that proves revisions still refuses the oversized child"
    );
}

#[test]
fn naming_a_directory_past_the_snapshot_capacity_is_a_cut_short_read() {
    let root = crowded();
    let files = admitted(&root, true);

    let named = files
        .entries("main", "crowded", 200)
        .expect("a bounded read of the names");

    assert_eq!(named.entries.len(), 200);
    assert!(named.truncated);
    let mut sorted = names(&named);
    sorted.sort_unstable();
    assert_eq!(names(&named), sorted, "names come back in name order");
}

#[test]
fn naming_reads_at_most_the_names_asked_for_within_the_host_ceiling() {
    let root = TempRoot::new();
    root.populate("", 5, "item-");
    let files = admitted(&root, true);

    let exact = files.entries("main", "", 5).expect("all five");
    assert_eq!(exact.entries.len(), 5);
    assert!(!exact.truncated);

    let short = files.entries("main", "", 3).expect("three of five");
    assert_eq!(short.entries.len(), 3);
    assert!(short.truncated);

    let none = files.entries("main", "", 0).expect("none of five");
    assert!(none.entries.is_empty());
    assert!(none.truncated, "a read of no names still says there were some");

    let ceiling = WorkspaceFileLimits::default().directory_entries;
    root.populate("", ceiling, "more-");
    let capped = files
        .entries("main", "", u32::MAX)
        .expect("capped at the host page ceiling");
    assert_eq!(capped.entries.len(), ceiling);
    assert!(capped.truncated);
}

#[test]
fn naming_refuses_an_escape_and_a_file() {
    let root = TempRoot::new();
    fs::write(root.path("note.txt"), b"x").expect("file");
    let files = admitted(&root, true);

    assert_eq!(files.entries("main", "..", 10), Err(WorkspaceFileError::EscapedRoot));
    assert_eq!(
        files.entries("main", "note.txt", 10),
        Err(WorkspaceFileError::WrongKind)
    );
}

#[cfg(unix)]
#[test]
fn naming_lists_a_file_whose_contents_cannot_be_read() {
    let root = TempRoot::new();
    fs::create_dir(root.path("restricted")).expect("directory");
    fs::write(root.path("restricted/locked.txt"), b"secret").expect("file");
    fs::set_permissions(root.path("restricted/locked.txt"), fs::Permissions::from_mode(0o000)).expect("locked");
    let files = admitted(&root, true);

    let named = files.entries("main", "restricted", 10);
    // Restored before asserting so the fixture can always be removed.
    fs::set_permissions(root.path("restricted/locked.txt"), fs::Permissions::from_mode(0o600)).expect("unlocked");

    let named = named.expect("naming reads no child");
    assert_eq!(names(&named), ["locked.txt"]);
    assert_eq!(named.entries[0].kind, FileKind::File);
}
