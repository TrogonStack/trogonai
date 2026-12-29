use super::*;
use crate::scratch::TempTree;
use futures_executor::block_on;
use std::os::unix::fs::PermissionsExt;
use trogonai_harness_types::FileKind;

#[test]
fn a_file_written_and_read_back_carries_the_same_bytes() {
    let tree = TempTree::new("fs-roundtrip");
    let path = tree.path("note.txt");
    block_on(NativeFileSystem.write(&path, b"hello")).expect("writable");
    assert_eq!(
        block_on(NativeFileSystem.read_to_string(&path)).expect("readable"),
        "hello"
    );
}

#[test]
fn a_bounded_read_stops_at_the_ceiling_and_says_nothing_about_the_rest() {
    let tree = TempTree::new("fs-prefix");
    let path = tree.path("long.txt");
    block_on(NativeFileSystem.write(&path, b"abcdefgh")).expect("writable");

    assert_eq!(
        block_on(NativeFileSystem.read_prefix(&path, 3)).expect("readable"),
        b"abc",
        "the ceiling is a ceiling, not a request the platform may exceed"
    );
    assert_eq!(
        block_on(NativeFileSystem.read_prefix(&path, 8)).expect("readable"),
        b"abcdefgh",
        "a file exactly the size of the ceiling comes back whole"
    );
    assert_eq!(
        block_on(NativeFileSystem.read_prefix(&path, 64)).expect("readable"),
        b"abcdefgh"
    );
}

#[test]
fn a_window_read_seeks_rather_than_reading_up_to_where_it_was_asked_to_start() {
    let tree = TempTree::new("fs-range");
    let path = tree.path("long.txt");
    block_on(NativeFileSystem.write(&path, b"abcdefgh")).expect("writable");

    assert_eq!(
        block_on(NativeFileSystem.read_range(&path, 2, 3)).expect("readable"),
        b"cde"
    );
    assert_eq!(
        block_on(NativeFileSystem.read_range(&path, 6, 100)).expect("readable"),
        b"gh",
        "a window reaching past the end is short rather than refused"
    );
    assert!(
        block_on(NativeFileSystem.read_range(&path, 99, 4))
            .expect("readable")
            .is_empty(),
        "arriving at the end reads the same whichever way it was reached"
    );
}

#[test]
fn a_window_read_of_a_missing_file_fails_the_way_an_unbounded_one_does() {
    let tree = TempTree::new("fs-range-missing");
    assert!(matches!(
        block_on(NativeFileSystem.read_range(&tree.path("absent.txt"), 0, 8)),
        Err(FsError::NotFound(_))
    ));
}

#[cfg(unix)]
#[test]
fn a_window_read_of_a_pipe_is_refused_without_waiting_for_a_writer() {
    let tree = TempTree::new("fs-range-fifo");
    let pipe = tree.path("pipe");
    nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::from_bits_truncate(0o600)).expect("a named pipe");

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(block_on(NativeFileSystem.read_range(&pipe, 0, 8)));
    });
    let read = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a pipe with no writer must not hold the read");

    assert!(matches!(read, Err(FsError::WrongKind(_))), "{read:?}");
}

#[cfg(unix)]
#[test]
fn a_bounded_read_of_a_pipe_is_refused_without_waiting_for_a_writer() {
    let tree = TempTree::new("fs-prefix-fifo");
    let pipe = tree.path("pipe");
    nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::from_bits_truncate(0o600)).expect("a named pipe");

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(block_on(NativeFileSystem.read_prefix(&pipe, 8)));
    });
    let read = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a pipe with no writer must not hold the read");

    assert!(matches!(read, Err(FsError::WrongKind(_))), "{read:?}");
}

#[test]
fn a_window_read_of_a_directory_is_refused() {
    let tree = TempTree::new("fs-range-directory");
    let directory = tree.path("directory");
    fs::create_dir(&directory).expect("a directory");

    assert!(matches!(
        block_on(NativeFileSystem.read_range(&directory, 0, 8)),
        Err(FsError::WrongKind(_))
    ));
}

#[test]
fn a_bounded_read_of_a_missing_file_fails_the_way_an_unbounded_one_does() {
    let tree = TempTree::new("fs-prefix-missing");
    assert!(matches!(
        block_on(NativeFileSystem.read_prefix(&tree.path("absent.txt"), 8)),
        Err(FsError::NotFound(_))
    ));
}

#[test]
fn a_missing_file_is_reported_as_missing_rather_than_as_something_else() {
    let tree = TempTree::new("fs-missing");
    let path = tree.path("absent.txt");
    assert!(matches!(
        block_on(NativeFileSystem.read(&path)),
        Err(FsError::NotFound(_))
    ));
    assert!(!block_on(NativeFileSystem.exists(&path)));
}

#[test]
fn a_directory_read_as_a_file_is_the_wrong_kind_rather_than_missing() {
    let tree = TempTree::new("fs-kind");
    assert!(matches!(
        block_on(NativeFileSystem.read(tree.root())),
        Err(FsError::WrongKind(_))
    ));
}

#[test]
fn a_directorys_children_are_listed_in_the_same_order_every_time() {
    let tree = TempTree::new("fs-listing");
    for name in ["c.txt", "a.txt", "b.txt"] {
        fs::write(tree.path(name), b"x").expect("writable");
    }
    let listed = block_on(NativeFileSystem.read_dir(tree.root())).expect("readable");
    assert_eq!(listed, vec![tree.path("a.txt"), tree.path("b.txt"), tree.path("c.txt")]);
}

#[test]
fn metadata_tells_a_directory_from_a_file() {
    let tree = TempTree::new("fs-metadata");
    fs::write(tree.path("note.txt"), b"hello").expect("writable");

    let directory = block_on(NativeFileSystem.metadata(tree.root())).expect("readable");
    assert!(directory.is_dir);

    let file = block_on(NativeFileSystem.metadata(&tree.path("note.txt"))).expect("readable");
    assert!(!file.is_dir);
    assert_eq!(file.len, 5);
    assert!(file.modified.is_some());
}

#[test]
fn a_rename_replaces_whatever_the_new_name_held() {
    let tree = TempTree::new("fs-rename");
    fs::write(tree.path("from"), b"new").expect("writable");
    fs::write(tree.path("to"), b"old").expect("writable");
    block_on(NativeFileSystem.rename(&tree.path("from"), &tree.path("to"))).expect("renamable");
    assert_eq!(fs::read_to_string(tree.path("to")).expect("readable"), "new");
    assert!(!block_on(NativeFileSystem.exists(&tree.path("from"))));
}

#[test]
fn a_path_that_is_not_a_link_reports_no_link_rather_than_failing() {
    let tree = TempTree::new("fs-notlink");
    fs::write(tree.path("note.txt"), b"hello").expect("writable");
    assert_eq!(
        block_on(NativeFileSystem.read_link(&tree.path("note.txt"))).expect("answerable"),
        None
    );
    assert_eq!(
        block_on(NativeFileSystem.read_link(&tree.path("absent"))).expect("answerable"),
        None
    );
}

#[cfg(unix)]
#[test]
fn a_link_pointing_at_nothing_is_an_entry_that_exists_and_a_file_that_does_not() {
    let tree = TempTree::new("fs-dangling");
    let link = tree.path("dangling");
    std::os::unix::fs::symlink(tree.path("absent"), &link).expect("linkable");

    assert_eq!(
        block_on(NativeFileSystem.read_link(&link)).expect("answerable"),
        Some(tree.path("absent"))
    );
    assert!(!block_on(NativeFileSystem.exists(&link)));
    assert!(block_on(NativeFileSystem.entry_exists(&link)).expect("answerable"));
    assert!(matches!(
        block_on(NativeFileSystem.canonicalize(&link)),
        Err(FsError::NotFound(_))
    ));
}

#[cfg(unix)]
#[test]
fn one_file_under_two_names_is_one_file() {
    let tree = TempTree::new("fs-identity-hardlink");
    fs::write(tree.path("original"), b"hello").expect("writable");
    fs::hard_link(tree.path("original"), tree.path("other")).expect("linkable");

    let original = block_on(NativeFileSystem.entry_identity(&tree.path("original"))).expect("it is there");
    let other = block_on(NativeFileSystem.entry_identity(&tree.path("other"))).expect("it is there");
    assert_eq!(original, other, "the same file reached by two names is the same file");
    assert_eq!(original.kind, FileKind::File);
}

#[cfg(unix)]
#[test]
fn a_link_is_reported_as_the_link_and_not_as_what_it_points_at() {
    let tree = TempTree::new("fs-identity-nofollow");
    fs::write(tree.path("target"), b"hello").expect("writable");
    std::os::unix::fs::symlink(tree.path("target"), tree.path("link")).expect("linkable");

    let link = block_on(NativeFileSystem.entry_identity(&tree.path("link"))).expect("the link is there");
    let target = block_on(NativeFileSystem.entry_identity(&tree.path("target"))).expect("it is there");
    assert_eq!(link.kind, FileKind::SymLink);
    assert_ne!(
        link, target,
        "following the link here would hide the swap identity exists to catch"
    );
}

#[cfg(unix)]
#[test]
fn a_link_pointing_at_nothing_still_names_an_entry() {
    let tree = TempTree::new("fs-identity-dangling");
    std::os::unix::fs::symlink(tree.path("absent"), tree.path("dangling")).expect("linkable");

    let identity = block_on(NativeFileSystem.entry_identity(&tree.path("dangling")))
        .expect("the entry is there even though the file is not");
    assert_eq!(identity.kind, FileKind::SymLink);
}

#[cfg(unix)]
#[test]
fn a_directory_reports_itself_as_one() {
    let tree = TempTree::new("fs-identity-dir");
    fs::create_dir(tree.path("inside")).expect("creatable");

    let identity = block_on(NativeFileSystem.entry_identity(&tree.path("inside"))).expect("it is there");
    assert!(identity.is_directory());
    assert_ne!(
        identity,
        block_on(NativeFileSystem.entry_identity(tree.root())).expect("it is there"),
        "a directory is not the directory holding it"
    );
}

#[cfg(unix)]
#[test]
fn nothing_that_is_not_there_has_an_identity() {
    let tree = TempTree::new("fs-identity-missing");
    assert!(matches!(
        block_on(NativeFileSystem.entry_identity(&tree.path("absent"))),
        Err(FsError::NotFound(_))
    ));
}

#[cfg(unix)]
#[test]
fn canonicalising_resolves_the_link_rather_than_reporting_the_name() {
    let tree = TempTree::new("fs-canonical");
    fs::write(tree.path("target"), b"hello").expect("writable");
    std::os::unix::fs::symlink(tree.path("target"), tree.path("link")).expect("linkable");

    let resolved = block_on(NativeFileSystem.canonicalize(&tree.path("link"))).expect("the target exists");
    let expected = block_on(NativeFileSystem.canonicalize(&tree.path("target"))).expect("the target exists");
    assert_eq!(resolved, expected);
}

#[cfg(unix)]
#[test]
fn canonicalising_distinguishes_a_non_directory_from_a_missing_path() {
    let tree = TempTree::new("fs-canonical-not-dir");
    fs::write(tree.path("file"), b"contents").expect("writable");

    assert!(matches!(
        block_on(NativeFileSystem.canonicalize(&tree.path("file/child"))),
        Err(FsError::WrongKind(_))
    ));
}

#[cfg(unix)]
#[test]
fn canonicalising_rejects_a_step_up_from_a_file_inside_a_symlink_target() {
    let tree = TempTree::new("fs-canonical-link-parent");
    fs::write(tree.path("file"), b"contents").expect("writable");
    let link = tree.path("link");
    std::os::unix::fs::symlink("file/../file", &link).expect("linkable");

    assert!(matches!(
        block_on(NativeFileSystem.canonicalize(&link)),
        Err(FsError::WrongKind(path)) if path == link
    ));
}

#[cfg(unix)]
#[test]
fn canonicalising_a_symlink_loop_does_not_report_a_missing_path() {
    let tree = TempTree::new("fs-canonical-loop");
    std::os::unix::fs::symlink("loop", tree.path("loop")).expect("linkable");

    assert!(matches!(
        block_on(NativeFileSystem.canonicalize(&tree.path("loop/child"))),
        Err(FsError::Other { .. })
    ));
}

#[test]
fn an_atomic_write_leaves_no_temporary_beside_the_file_it_replaced() {
    let tree = TempTree::new("fs-atomic");
    let path = tree.path("settings.json");
    fs::write(&path, b"old").expect("writable");

    NativeFileSystem.write_atomic(&path, b"new").expect("replaceable");
    assert_eq!(fs::read_to_string(&path).expect("readable"), "new");
    assert_eq!(
        block_on(NativeFileSystem.read_dir(tree.root())).expect("readable"),
        vec![path]
    );
}

#[test]
fn an_atomic_write_creates_a_file_that_was_not_there() {
    let tree = TempTree::new("fs-atomic-new");
    let path = tree.path("settings.json");
    NativeFileSystem.write_atomic(&path, b"new").expect("creatable");
    assert_eq!(fs::read_to_string(&path).expect("readable"), "new");
}

#[cfg(unix)]
#[test]
fn an_atomic_write_over_an_unwritable_file_is_refused_rather_than_unlinking_it() {
    let tree = TempTree::new("fs-atomic-readonly");
    let path = tree.path("locked.json");
    fs::write(&path, b"old").expect("writable");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).expect("chmodable");

    assert!(matches!(
        NativeFileSystem.write_atomic(&path, b"new"),
        Err(FsError::PermissionDenied(_))
    ));
    assert_eq!(fs::read_to_string(&path).expect("readable"), "old");
}

#[test]
fn an_atomic_write_into_a_directory_that_does_not_exist_leaves_nothing_behind() {
    let tree = TempTree::new("fs-atomic-nodir");
    let path = tree.path("missing/settings.json");
    assert!(NativeFileSystem.write_atomic(&path, b"new").is_err());
    assert_eq!(
        block_on(NativeFileSystem.read_dir(tree.root())).expect("readable"),
        Vec::<PathBuf>::new()
    );
}

#[cfg(unix)]
#[test]
fn a_copy_carries_the_sources_permissions_so_an_executable_stays_executable() {
    let tree = TempTree::new("fs-copy-mode");
    let from = tree.path("script.sh");
    let to = tree.path("installed.sh");
    fs::write(&from, b"#!/bin/sh\n").expect("writable");
    fs::set_permissions(&from, fs::Permissions::from_mode(0o755)).expect("chmodable");

    NativeFileSystem.copy_atomic(&from, &to).expect("copyable");
    assert_eq!(fs::read_to_string(&to).expect("readable"), "#!/bin/sh\n");
    assert_eq!(fs::metadata(&to).expect("readable").permissions().mode() & 0o777, 0o755);
}

#[cfg(unix)]
#[test]
fn permissions_can_be_carried_onto_a_file_that_was_written_rather_than_copied() {
    let tree = TempTree::new("fs-copy-permissions");
    let from = tree.path("trogonai");
    let to = tree.path("trogonai.new");
    fs::write(&from, b"#!/bin/sh\n").expect("writable");
    fs::set_permissions(&from, fs::Permissions::from_mode(0o755)).expect("chmodable");
    block_on(NativeFileSystem.write(&to, b"#!/bin/sh\n")).expect("writable");
    assert_ne!(
        fs::metadata(&to).expect("readable").permissions().mode() & 0o111,
        0o111,
        "a written file is not executable to begin with"
    );

    block_on(NativeFileSystem.copy_permissions(&from, &to)).expect("chmodable");

    assert_eq!(fs::metadata(&to).expect("readable").permissions().mode() & 0o777, 0o755);
}

#[cfg(unix)]
#[test]
fn carrying_permissions_from_a_source_that_is_not_there_is_reported_as_missing() {
    let tree = TempTree::new("fs-copy-permissions-missing");
    let to = tree.path("trogonai");
    fs::write(&to, b"").expect("writable");
    assert!(matches!(
        block_on(NativeFileSystem.copy_permissions(&tree.path("absent"), &to)),
        Err(FsError::NotFound(_))
    ));
}

#[test]
fn copying_a_directory_is_refused_as_the_wrong_kind() {
    let tree = TempTree::new("fs-copy-dir");
    assert!(matches!(
        NativeFileSystem.copy_atomic(tree.root(), &tree.path("copy")),
        Err(FsError::WrongKind(_))
    ));
}

#[test]
fn copying_from_a_missing_source_is_reported_as_missing() {
    let tree = TempTree::new("fs-copy-missing");
    assert!(matches!(
        NativeFileSystem.copy_atomic(&tree.path("absent"), &tree.path("copy")),
        Err(FsError::NotFound(_))
    ));
}

#[test]
fn creating_a_directory_that_already_exists_is_success() {
    let tree = TempTree::new("fs-mkdir");
    let nested = tree.path("a/b/c");
    NativeFileSystem.create_dir_all(&nested).expect("creatable");
    NativeFileSystem.create_dir_all(&nested).expect("already there");
    assert!(block_on(NativeFileSystem.metadata(&nested)).expect("readable").is_dir);
}

#[test]
fn a_removed_file_is_gone() {
    let tree = TempTree::new("fs-remove");
    let path = tree.path("note.txt");
    fs::write(&path, b"hello").expect("writable");
    block_on(NativeFileSystem.remove(&path)).expect("removable");
    assert!(!block_on(NativeFileSystem.exists(&path)));
}

#[test]
fn a_file_that_is_not_utf8_is_reported_as_such_rather_than_as_a_read_failure() {
    let tree = TempTree::new("fs-utf8");
    let path = tree.path("binary");
    fs::write(&path, [0xff, 0xfe]).expect("writable");
    assert!(matches!(
        block_on(NativeFileSystem.read_to_string(&path)),
        Err(FsError::NotUtf8(_))
    ));
}
