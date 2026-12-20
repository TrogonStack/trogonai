use futures_executor::block_on;
use trogonai_harness_host::private_state::counting::CountingPrivateDir;

use super::*;
use crate::scratch::TempTree;

/// Opens the scratch tree, resolving it first.
///
/// The platform's temporary root reaches through a symlink on Darwin, and
/// [`open_private_dir`] refuses to follow one. Resolving the path before the
/// walk rather than during it is the point: what a caller vouches for is a
/// path it already knows, and the walk proves nothing changed since.
fn open(tree: &TempTree) -> Arc<dyn PrivateDirHandle> {
    let root = tree.root().canonicalize().expect("the scratch tree was just created");
    open_private_dir(&root).expect("the scratch tree is a plain directory")
}

/// The failure a call was expected to produce.
///
/// `expect_err` wants the success type to be printable, and an open handle
/// is not: a directory descriptor has nothing to say about itself that would
/// help read a test failure.
fn refused<T, E>(result: Result<T, E>) -> E {
    match result {
        Ok(_) => panic!("the call was expected to be refused and was not"),
        Err(error) => error,
    }
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a static leaf name")
}

#[test]
fn an_absolute_path_opens_as_the_directory_it_names() {
    let tree = TempTree::new("open");
    let stat = block_on(open(&tree).stat()).expect("an open directory can describe itself");
    assert_eq!(stat.kind, FileKind::Directory);
}

#[test]
fn a_relative_path_is_refused_rather_than_resolved_against_the_working_directory() {
    let error = refused(open_private_dir(Path::new("etc")));
    assert!(matches!(error, OpenDirError::NotAbsolute(_)));
}

#[test]
fn the_private_roots_seam_opens_the_same_directory_the_free_function_does() {
    let tree = TempTree::new("private-roots");
    let root = tree.root().canonicalize().expect("the scratch tree exists");

    let stat = block_on(
        NativePrivateRoots
            .open_dir(&root)
            .expect("the scratch tree is a plain directory")
            .stat(),
    )
    .expect("an open directory can describe itself");

    assert_eq!(stat.kind, FileKind::Directory);
}

#[test]
fn the_private_roots_seam_refuses_what_the_free_function_refuses() {
    let error = NativePrivateRoots
        .open_dir(Path::new("etc"))
        .err()
        .expect("a relative path is not a root");
    assert!(matches!(error, PrivateStateError::NotAbsolute(_)));
}

#[test]
fn a_path_that_walks_up_or_stands_still_is_refused_rather_than_walked() {
    let tree = TempTree::new("traversal");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    std::fs::create_dir(root.join("real")).expect("the scratch tree is writable");

    for path in [
        root.join("real").join("..").join("real"),
        root.join("real").join("."),
        root.join(".").join("real"),
    ] {
        let error = refused(open_private_dir(&path));
        assert!(
            matches!(error, OpenDirError::Traversal(_)),
            "{} was walked instead of refused",
            path.display()
        );
    }
}

#[test]
fn a_symlink_in_the_path_fails_the_walk_instead_of_redirecting_it() {
    let tree = TempTree::new("symlink-walk");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    std::fs::create_dir_all(root.join("real").join("child")).expect("the scratch tree is writable");
    std::fs::write(root.join("plain"), b"not a directory").expect("the scratch tree is writable");
    std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("the scratch tree is writable");

    let followed = refused(open_private_dir(&root.join("link").join("child")));
    assert_eq!(
        followed,
        OpenDirError::Symlink {
            path: root.join("link").join("child"),
            link: root.join("link"),
        }
    );

    assert_eq!(
        refused(open_private_dir(&root.join("missing"))),
        OpenDirError::Host(HostFailureError::NotFound)
    );
    assert_eq!(
        refused(open_private_dir(&root.join("plain"))),
        OpenDirError::Host(HostFailureError::WrongKind)
    );
}

#[test]
fn a_created_child_directory_gets_exactly_the_mode_asked_for() {
    let tree = TempTree::new("child-dir-mode");
    let dir = open(&tree);
    let asked = Mode::new(0o770);

    let opened = block_on(dir.open_or_create_child_dir(&leaf("state"), asked)).expect("the scratch tree is writable");
    assert!(opened.was_created());

    let stat = block_on(opened.into_handle().stat()).expect("the directory is open");
    assert_eq!(
        stat.mode.bits(),
        asked.bits(),
        "the umask was allowed to narrow the mode"
    );
}

#[test]
fn a_child_directory_already_there_is_opened_rather_than_replaced() {
    let tree = TempTree::new("child-dir-existing");
    let dir = open(&tree);
    let name = leaf("state");

    let first = block_on(dir.open_or_create_child_dir(&name, Mode::PRIVATE_DIR)).expect("the scratch tree is writable");
    assert!(first.was_created());
    block_on(
        first
            .into_handle()
            .open_or_create_child_file(&leaf("kept"), Mode::PRIVATE_FILE),
    )
    .expect("the new directory is writable");

    let second =
        block_on(dir.open_or_create_child_dir(&name, Mode::PRIVATE_DIR)).expect("the directory is still there");
    assert!(!second.was_created());
    assert!(
        block_on(second.into_handle().stat_child(&leaf("kept")))
            .expect("the directory is open")
            .is_some(),
        "the existing directory was replaced"
    );
}

#[test]
fn a_symlink_where_a_child_directory_should_be_is_refused() {
    let tree = TempTree::new("child-dir-symlink");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    std::fs::create_dir(root.join("real")).expect("the scratch tree is writable");
    std::os::unix::fs::symlink(root.join("real"), root.join("state")).expect("the scratch tree is writable");

    let error = refused(block_on(
        open(&tree).open_or_create_child_dir(&leaf("state"), Mode::PRIVATE_DIR),
    ));
    assert!(
        matches!(error, HostFailureError::Symlink | HostFailureError::WrongKind),
        "a symlink was opened as the directory it points at: {error:?}"
    );
}

#[test]
fn a_created_child_file_is_private_and_reported_as_created() {
    let tree = TempTree::new("child-file");
    let dir = open(&tree);

    let opened = block_on(dir.open_or_create_child_file(&leaf("token"), Mode::PRIVATE_FILE))
        .expect("the scratch tree is writable");
    assert!(opened.was_created());
    let stat = block_on(opened.into_handle().stat()).expect("the file is open");
    assert!(stat.is_private_file(), "the file is not 0600 and alone");

    let again =
        block_on(dir.open_or_create_child_file(&leaf("token"), Mode::PRIVATE_FILE)).expect("the file is still there");
    assert!(!again.was_created());
}

#[test]
fn writing_a_file_replaces_its_contents_rather_than_appending_to_them() {
    let tree = TempTree::new("write");
    let dir = open(&tree);
    let mut file = block_on(dir.open_or_create_child_file(&leaf("notes"), Mode::PRIVATE_FILE))
        .expect("the scratch tree is writable")
        .into_handle();

    block_on(file.write_all(b"the long first version")).expect("the file is writable");
    block_on(file.write_all(b"short")).expect("the file is writable");
    block_on(file.sync()).expect("the file is writable");

    let written = std::fs::read(tree.path("notes")).expect("the file is there");
    assert_eq!(written, b"short");
}

#[test]
fn a_temporary_child_is_named_after_its_base_and_nothing_else_holds_the_name() {
    let tree = TempTree::new("temp-child");
    let dir = open(&tree);
    let base = leaf("settings.json");

    let (first, _) = block_on(dir.create_temp_child(&base, Mode::PRIVATE_FILE)).expect("the scratch tree is writable");
    let (second, _) = block_on(dir.create_temp_child(&base, Mode::PRIVATE_FILE)).expect("the scratch tree is writable");

    assert!(first.as_str().starts_with(".settings.json.tmp."));
    assert_ne!(first, second, "two temporary names collided");
    assert_eq!(
        first.as_str().len(),
        ".settings.json.tmp.".len() + 32,
        "the suffix is not sixteen bytes of hex"
    );
}

#[test]
fn renaming_a_child_puts_it_over_the_name_it_was_given() {
    let tree = TempTree::new("rename");
    let dir = open(&tree);
    let mut staged = block_on(dir.open_or_create_child_file(&leaf("staged"), Mode::PRIVATE_FILE))
        .expect("the scratch tree is writable")
        .into_handle();
    block_on(staged.write_all(b"new")).expect("the file is writable");
    block_on(dir.open_or_create_child_file(&leaf("live"), Mode::PRIVATE_FILE)).expect("the scratch tree is writable");

    block_on(dir.rename_child(&leaf("staged"), &leaf("live"))).expect("both names are here");

    assert_eq!(
        std::fs::read(tree.path("live")).expect("the name is still there"),
        b"new"
    );
    assert!(
        block_on(dir.stat_child(&leaf("staged")))
            .expect("the directory is open")
            .is_none()
    );
}

#[test]
fn a_child_is_removed_whether_it_is_a_file_or_a_directory() {
    let tree = TempTree::new("remove");
    let dir = open(&tree);
    block_on(dir.open_or_create_child_file(&leaf("file"), Mode::PRIVATE_FILE)).expect("the scratch tree is writable");
    block_on(dir.open_or_create_child_dir(&leaf("dir"), Mode::PRIVATE_DIR)).expect("the scratch tree is writable");

    block_on(dir.remove_child(&leaf("file"))).expect("the file is there");
    block_on(dir.remove_child(&leaf("dir"))).expect("the directory is there and empty");

    assert_eq!(
        block_on(dir.remove_child(&leaf("file"))).expect_err("it is gone"),
        HostFailureError::NotFound
    );
}

#[test]
fn a_name_that_is_not_there_stats_as_nothing_and_a_symlink_stats_as_something() {
    let tree = TempTree::new("stat-child");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    std::os::unix::fs::symlink(root.join("nowhere"), root.join("dangling")).expect("the scratch tree is writable");
    let dir = open(&tree);

    assert_eq!(
        block_on(dir.stat_child(&leaf("missing"))).expect("the directory is open"),
        None
    );
    let dangling = block_on(dir.stat_child(&leaf("dangling")))
        .expect("the directory is open")
        .expect("a link to nothing is still something being there");
    assert_eq!(dangling.kind, FileKind::Other);
}

#[test]
fn a_linked_child_is_reached_through_the_link_and_the_link_outlives_the_write() {
    let tree = TempTree::new("linked-child");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    let outside = root.join("outside.json");
    std::fs::write(&outside, b"before").expect("the scratch tree is writable");
    std::os::unix::fs::symlink(&outside, root.join("linked")).expect("the scratch tree is writable");
    let dir = open(&tree);
    let name = leaf("linked");

    assert!(
        matches!(block_on(dir.open_child_file(&name)), Err(HostFailureError::Symlink)),
        "a link is not opened blindly"
    );

    let reading = block_on(dir.open_linked_child_file(&name))
        .expect("the link is followed when it is asked for")
        .expect("the link reaches a file");
    assert_eq!(block_on(reading.read_all(64)).expect("the target reads"), b"before");

    let mut writing = block_on(dir.open_existing_linked_child_file(&name))
        .expect("the link is followed when it is asked for")
        .expect("the link reaches a file");
    block_on(writing.write_all(b"after")).expect("the target is writable");

    assert_eq!(std::fs::read(&outside).expect("the target is still there"), b"after");
    assert!(
        std::fs::symlink_metadata(root.join("linked"))
            .expect("the name is still there")
            .file_type()
            .is_symlink(),
        "writing through a link is writing to what it points at, not over it"
    );
}

#[test]
fn a_lock_one_handle_holds_is_refused_to_another() {
    let tree = TempTree::new("lock");
    let dir = open(&tree);
    let name = leaf("lock");

    let held = block_on(dir.open_or_create_child_file(&name, Mode::PRIVATE_FILE))
        .expect("the scratch tree is writable")
        .into_handle();
    let other = block_on(dir.open_or_create_child_file(&name, Mode::PRIVATE_FILE))
        .expect("the file is there")
        .into_handle();

    assert!(block_on(held.try_lock()).expect("locks work here"));
    assert!(
        !block_on(other.try_lock()).expect("locks work here"),
        "two handles took the same lock"
    );

    held.unlock();
    assert!(
        block_on(other.try_lock()).expect("locks work here"),
        "the lock was not released"
    );
}

#[test]
fn a_directory_can_be_told_to_flush_its_names() {
    let tree = TempTree::new("sync");
    let dir = open(&tree);
    block_on(dir.open_or_create_child_file(&leaf("named"), Mode::PRIVATE_FILE)).expect("the scratch tree is writable");
    block_on(dir.sync()).expect("a directory on this filesystem can be synced");
}

#[test]
fn a_child_that_is_not_there_is_reported_missing_rather_than_made() {
    let tree = TempTree::new("open-existing");
    let dir = open(&tree);

    assert!(
        block_on(dir.open_child_dir(&leaf("state")))
            .expect("the directory is open")
            .is_none()
    );
    assert!(
        block_on(dir.open_child_file(&leaf("api-key")))
            .expect("the directory is open")
            .is_none()
    );
    assert!(
        tree.root().read_dir().expect("the tree is there").count() == 0,
        "reading what is not there left something behind"
    );
}

#[test]
fn a_symlink_where_a_child_was_expected_is_refused_rather_than_followed() {
    let tree = TempTree::new("open-existing-symlink");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    std::fs::create_dir(root.join("real")).expect("the scratch tree is writable");
    std::fs::write(root.join("plain"), b"contents").expect("the scratch tree is writable");
    std::os::unix::fs::symlink(root.join("real"), root.join("dir-link")).expect("the scratch tree is writable");
    std::os::unix::fs::symlink(root.join("plain"), root.join("file-link")).expect("the scratch tree is writable");
    let dir = open(&tree);

    // A symlink where a directory was asked for is `ENOTDIR` on Darwin and
    // `ELOOP` on Linux: the platform reports whichever check it made first,
    // and what matters is that neither followed it.
    let followed = refused(block_on(dir.open_child_dir(&leaf("dir-link"))));
    assert!(
        matches!(followed, HostFailureError::Symlink | HostFailureError::WrongKind),
        "a symlink was opened as a directory: {followed:?}"
    );
    assert_eq!(
        refused(block_on(dir.open_child_file(&leaf("file-link")))),
        HostFailureError::Symlink
    );
    assert_eq!(
        refused(block_on(dir.open_child_dir(&leaf("plain")))),
        HostFailureError::WrongKind
    );
}

#[test]
fn a_file_reads_whole_or_is_refused_for_being_longer_than_the_limit() {
    let tree = TempTree::new("read-limit");
    let dir = open(&tree);
    let name = leaf("api-key");
    let mut file = block_on(dir.open_or_create_child_file(&name, Mode::PRIVATE_FILE))
        .expect("the scratch tree is writable")
        .into_handle();
    block_on(file.write_all(b"stored")).expect("the file is open for writing");

    let opened = block_on(dir.open_child_file(&name))
        .expect("the directory is open")
        .expect("the file was just written");
    assert_eq!(
        block_on(opened.read_all(b"stored".len())).expect("the whole file fits"),
        b"stored"
    );
    assert_eq!(
        refused(block_on(opened.read_all(b"stored".len() - 1))),
        HostFailureError::TooLarge,
        "a file that does not fit was truncated instead of refused"
    );
    assert_eq!(
        block_on(opened.read_all(usize::MAX)).expect("a limit nothing exceeds"),
        b"stored"
    );
}

#[test]
fn a_file_its_owner_cannot_write_can_still_be_read() {
    let tree = TempTree::new("read-only-file");
    let dir = open(&tree);
    let name = leaf("api-key");
    let mut file = block_on(dir.open_or_create_child_file(&name, Mode::PRIVATE_FILE))
        .expect("the scratch tree is writable")
        .into_handle();
    block_on(file.write_all(b"stored")).expect("the file is open for writing");
    block_on(file.set_permissions(Mode::new(0o400))).expect("the file is ours to restrict");
    drop(file);

    let opened = block_on(dir.open_child_file(&name))
        .expect("a file only its owner may read is still a file to read")
        .expect("the file is there");
    assert_eq!(
        block_on(opened.read_all(64)).expect("the file is open for reading"),
        b"stored"
    );
}

#[test]
fn a_directory_lists_the_names_the_filesystem_holds_for_it() {
    let tree = TempTree::new("children");
    let dir = open(&tree);
    block_on(dir.open_or_create_child_file(&leaf("settings.json"), Mode::PRIVATE_FILE)).expect("a file can be created");
    block_on(dir.open_or_create_child_dir(&leaf("backups"), Mode::PRIVATE_DIR)).expect("a directory can be created");

    let mut names = block_on(dir.children()).expect("a directory can be listed");
    names.sort();

    assert_eq!(
        names.iter().map(LeafName::as_str).collect::<Vec<_>>(),
        ["backups", "settings.json"]
    );
}

#[test]
fn the_places_a_directory_holds_for_itself_are_not_names_in_it() {
    let tree = TempTree::new("children-dots");

    let names = block_on(open(&tree).children()).expect("a directory can be listed");

    assert!(names.is_empty(), "{names:?}");
}

#[test]
fn a_file_replaced_rather_than_written_into_is_a_different_entry() {
    let tree = TempTree::new("stat-identity");
    let dir = open(&tree);
    std::fs::write(tree.root().join("state.json"), b"first").expect("the scratch tree is writable");

    let before = block_on(dir.stat_child(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");
    std::fs::write(tree.root().join("temp"), b"second").expect("the scratch tree is writable");
    std::fs::rename(tree.root().join("temp"), tree.root().join("state.json")).expect("the scratch tree is writable");
    let after = block_on(dir.stat_child(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");

    assert_ne!(before.inode, after.inode);
    assert_ne!(before.size, after.size);
    assert!(before.inode != 0 && after.inode != 0);
}

#[test]
fn a_file_says_when_it_last_changed() {
    let tree = TempTree::new("stat-times");
    let dir = open(&tree);
    std::fs::write(tree.root().join("state.json"), b"first").expect("the scratch tree is writable");

    let stat = block_on(dir.stat_child(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");

    // The scratch tree was made moments ago, so both moments are this
    // century and neither is the epoch.
    assert!(stat.modified_ns > 1_500_000_000_000_000_000);
    assert!(stat.changed_ns > 1_500_000_000_000_000_000);
}

#[test]
fn a_window_of_a_file_is_read_without_reading_what_is_before_it() {
    let tree = TempTree::new("read-range");
    let dir = open(&tree);
    std::fs::write(tree.root().join("log"), b"0123456789").expect("the scratch tree is writable");
    let file = block_on(dir.open_child_file(&leaf("log")))
        .expect("the directory is open")
        .expect("the file is there");

    assert_eq!(block_on(file.read_range(3, 4)).expect("a window"), b"3456");
    assert_eq!(block_on(file.read_range(8, 100)).expect("a window past the end"), b"89");
    assert!(
        block_on(file.read_range(50, 4))
            .expect("an offset past the end")
            .is_empty()
    );
}

#[test]
fn a_record_written_where_the_last_one_ended_leaves_what_is_before_it_alone() {
    let tree = TempTree::new("write-at");
    let dir = open(&tree);
    std::fs::write(tree.root().join("ledger"), b"first\n").expect("the scratch tree is writable");
    let mut file = block_on(dir.open_or_create_child_file(&leaf("ledger"), Mode::PRIVATE_FILE))
        .expect("the directory is open")
        .into_handle();

    block_on(file.write_at(6, b"second\n")).expect("a record can be appended");

    assert_eq!(
        std::fs::read(tree.root().join("ledger")).expect("the file is readable"),
        b"first\nsecond\n"
    );
}

#[test]
fn the_stat_a_handle_gives_is_the_stat_the_name_gives() {
    let tree = TempTree::new("stat-agree");
    let dir = open(&tree);
    std::fs::write(tree.root().join("state.json"), b"contents").expect("the scratch tree is writable");

    let by_name = block_on(dir.stat_child(&leaf("state.json")))
        .expect("the directory is open")
        .expect("the file is there");
    let by_handle = block_on(
        block_on(dir.open_child_file(&leaf("state.json")))
            .expect("the directory is open")
            .expect("the file is there")
            .stat(),
    )
    .expect("the file is open");

    assert_eq!(by_name, by_handle);
}

#[test]
fn a_staged_directory_is_moved_whole_into_the_place_it_belongs() {
    let tree = TempTree::new("promote");
    let root = open(&tree);
    let staging = block_on(root.open_or_create_child_dir(&leaf("staging"), Mode::PRIVATE_DIR))
        .expect("the scratch tree is writable")
        .into_handle();
    block_on(staging.open_or_create_child_file(&leaf("record.json"), Mode::PRIVATE_FILE))
        .expect("the staging directory is writable");

    block_on(staging.rename_child_into(&leaf("record.json"), root.as_ref(), &leaf("record.json")))
        .expect("both directories are on this filesystem");

    assert!(
        block_on(staging.stat_child(&leaf("record.json")))
            .expect("the staging directory is readable")
            .is_none()
    );
    assert!(
        block_on(root.stat_child(&leaf("record.json")))
            .expect("the scratch tree is readable")
            .is_some()
    );
}

#[test]
fn a_move_from_an_unwrapped_directory_into_a_wrapped_one_reaches_the_host() {
    let tree = TempTree::new("promote-wrapped");
    let root = open(&tree);
    let staging = block_on(root.open_or_create_child_dir(&leaf("staging"), Mode::PRIVATE_DIR))
        .expect("the scratch tree is writable")
        .into_handle();
    block_on(staging.open_or_create_child_file(&leaf("record.json"), Mode::PRIVATE_FILE))
        .expect("the staging directory is writable");
    let wrapped = CountingPrivateDir::wrap(Arc::clone(&root));

    block_on(staging.rename_child_into(&leaf("record.json"), wrapped.as_ref(), &leaf("record.json")))
        .expect("both directories are on this filesystem");

    assert!(
        block_on(root.stat_child(&leaf("record.json")))
            .expect("the scratch tree is readable")
            .is_some()
    );
}

#[test]
fn a_name_already_taken_refuses_an_exclusive_rename_rather_than_replacing_it() {
    let tree = TempTree::new("exclusive_rename");
    let root = open(&tree);
    block_on(root.open_or_create_child_dir(&leaf("s1"), Mode::PRIVATE_DIR)).expect("the scratch tree is writable");
    let staging = block_on(root.open_or_create_child_dir(&leaf("creating+a"), Mode::PRIVATE_DIR))
        .expect("the scratch tree is writable")
        .into_handle();
    block_on(staging.open_or_create_child_file(&leaf("events.jsonl"), Mode::PRIVATE_FILE))
        .expect("the staging directory is writable");

    let failure =
        block_on(root.rename_child_exclusive(&leaf("creating+a"), &leaf("s1"))).expect_err("the name is already taken");

    assert_eq!(failure, HostFailureError::AlreadyExists);
    assert!(
        block_on(root.stat_child(&leaf("creating+a")))
            .expect("the scratch tree is readable")
            .is_some(),
        "a refused rename leaves the staged directory where it was"
    );
}

#[test]
fn everything_under_an_abandoned_directory_goes_with_it() {
    let tree = TempTree::new("abandoned");
    let root = open(&tree);
    let abandoned = block_on(root.open_or_create_child_dir(&leaf("abandoned"), Mode::PRIVATE_DIR))
        .expect("the scratch tree is writable")
        .into_handle();
    block_on(abandoned.open_or_create_child_file(&leaf("record.json"), Mode::PRIVATE_FILE))
        .expect("the abandoned directory is writable");
    let deeper = block_on(abandoned.open_or_create_child_dir(&leaf("images"), Mode::PRIVATE_DIR))
        .expect("the abandoned directory is writable")
        .into_handle();
    block_on(deeper.open_or_create_child_file(&leaf("shot.png"), Mode::PRIVATE_FILE))
        .expect("the nested directory is writable");

    block_on(root.remove_child_tree(&leaf("abandoned"))).expect("the scratch tree is writable");

    assert!(
        block_on(root.stat_child(&leaf("abandoned")))
            .expect("the scratch tree is readable")
            .is_none()
    );
}

#[test]
fn a_symlinked_directory_is_reported_as_a_symlink_that_names_the_path_and_the_link() {
    let tree = TempTree::new("symlink-message");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    std::fs::create_dir_all(root.join("real")).expect("the scratch tree is writable");
    std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("the scratch tree is writable");
    let path = root.join("link").join("profile");

    let expected = || (path.clone(), root.join("link"));

    let (path, link) = expected();
    assert_eq!(
        refused(open_private_dir(&path)),
        OpenDirError::Symlink {
            path: path.clone(),
            link: link.clone(),
        }
    );
    assert_eq!(
        refused(NativePrivateRoots.open_dir(&path)),
        PrivateStateError::Symlink { path, link }
    );
}

#[test]
fn a_profile_behind_a_symlinked_ancestor_is_reported_as_a_symlink() {
    let tree = TempTree::new("symlink-profile");
    let root = tree.root().canonicalize().expect("the scratch tree exists");
    std::fs::create_dir_all(root.join("real")).expect("the scratch tree is writable");
    std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("the scratch tree is writable");
    let profile = trogonai_harness_types::Profile::at(root.join("link").join("profile"));

    let error = refused(open_profile_parent(&profile, None, true));

    assert_eq!(
        error,
        OpenDirError::Symlink {
            path: root.join("link").join("profile"),
            link: root.join("link"),
        }
    );
}
