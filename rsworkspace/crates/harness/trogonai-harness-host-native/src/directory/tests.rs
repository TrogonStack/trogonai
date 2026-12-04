use super::*;
use crate::scratch::TempTree;
use futures_executor::block_on;
use std::os::unix::fs::PermissionsExt as _;
use trogonai_harness_host::FileSystem;

/// Opens a handle on a directory under the temporary tree.
fn open(tree: &TempTree, relative: &str) -> Box<dyn Directory> {
    let mut dir = block_on(NativeDirectoryTree.root()).expect("root opens");
    // The platform's temporary root can itself sit behind a link, and this
    // walk refuses to follow one. Resolving it first keeps the test about
    // the names it created.
    let absolute = std::fs::canonicalize(tree.path(relative)).expect("resolvable");
    for name in absolute.components().filter_map(|component| match component {
        std::path::Component::Normal(name) => name.to_str(),
        _ => None,
    }) {
        dir = match block_on(dir.open_child(name)).expect("directory") {
            Child::Directory(next) => next,
            Child::SymLink => panic!("{name} is a link"),
        };
    }
    dir
}

#[test]
fn a_child_directory_opens_as_a_directory() {
    let tree = TempTree::new("dir-child");
    std::fs::create_dir(tree.path("inner")).expect("creatable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.open_child("inner")).expect("opens"),
        Child::Directory(_)
    ));
}

/// The property the whole traversal rests on: a link standing where a
/// directory is expected is reported, never walked through. Darwin and Linux
/// report different errnos for it, and both have to land here.
#[test]
fn a_link_in_a_directorys_place_is_reported_rather_than_followed() {
    let tree = TempTree::new("dir-link");
    std::fs::create_dir(tree.path("real")).expect("creatable");
    std::os::unix::fs::symlink("real", tree.path("link")).expect("linkable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.open_child("link")).expect("opens"),
        Child::SymLink
    ));
    assert_eq!(
        block_on(root.read_child_link("link")).expect("readable"),
        PathBuf::from("real")
    );
}

#[test]
fn a_dangling_link_is_still_reported_as_a_link() {
    let tree = TempTree::new("dir-dangling");
    std::os::unix::fs::symlink("nowhere", tree.path("link")).expect("linkable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.open_child("link")).expect("opens"),
        Child::SymLink
    ));
}

#[test]
fn a_plain_file_where_a_directory_was_expected_is_the_wrong_kind() {
    let tree = TempTree::new("dir-file");
    std::fs::write(tree.path("note.txt"), b"x").expect("writable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.open_child("note.txt")),
        Err(FsError::WrongKind(_))
    ));
}

#[test]
fn a_free_name_is_reported_as_missing() {
    let tree = TempTree::new("dir-missing");
    let root = open(&tree, "");
    assert!(matches!(block_on(root.open_child("absent")), Err(FsError::NotFound(_))));
}

#[test]
fn reading_a_link_off_something_that_is_not_one_is_the_wrong_kind() {
    let tree = TempTree::new("dir-notlink");
    std::fs::write(tree.path("note.txt"), b"x").expect("writable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.read_child_link("note.txt")),
        Err(FsError::WrongKind(_))
    ));
}

/// A handle and a path have to name the same file by the same number, or an
/// authorization recorded through one never matches a check made through the
/// other.
#[test]
fn a_handles_identity_matches_the_one_read_through_the_path() {
    let tree = TempTree::new("dir-identity");
    std::fs::create_dir(tree.path("inner")).expect("creatable");

    let root = open(&tree, "");
    let handle = match block_on(root.open_child("inner")).expect("opens") {
        Child::Directory(inner) => inner,
        Child::SymLink => panic!("not a link"),
    };

    let through_handle = block_on(handle.identity()).expect("identifiable");
    let through_path = block_on(crate::NativeFileSystem.entry_identity(&tree.path("inner"))).expect("identifiable");
    assert_eq!(through_handle, through_path);
    assert_eq!(
        block_on(root.child_identity("inner")).expect("identifiable"),
        through_path
    );
}

/// ext4 hands a freed inode number to the next file at once, so a check
/// that compared device and inode alone would take the new file for the old.
#[test]
fn a_file_recreated_under_its_old_name_is_a_different_file() {
    let tree = TempTree::new("dir-identity-recreated");
    std::fs::write(tree.path("named"), b"first").expect("writable");
    let root = open(&tree, "");
    let first = block_on(root.child_identity("named")).expect("identifiable");

    std::fs::remove_file(tree.path("named")).expect("removable");
    // ext4 stamps birth times from the kernel's coarse clock, which moves
    // once per tick (at most 10 ms). A file recreated within the same tick
    // reuses the inode and the birth time, and nothing an unprivileged
    // caller can read tells the two apart. This holds the identity to what
    // it can promise: a recreation once the filesystem's clock has moved.
    std::thread::sleep(std::time::Duration::from_millis(25));
    std::fs::write(tree.path("named"), b"second").expect("writable");

    let second = block_on(root.child_identity("named")).expect("identifiable");
    assert_ne!(first, second);
    assert_eq!(
        block_on(root.child_state("named")).expect("identifiable").identity,
        second
    );
    let opened =
        block_on(root.open_read_only_regular(Path::new("named"), FinalSymlinkPolicy::NoFollow)).expect("opens");
    assert_eq!(block_on(opened.state()).expect("identifiable").identity, second);
    assert_eq!(entry_identity(&tree.path("named")).expect("identifiable"), second);
}

/// Writing a file in place keeps it the same file: its birth time is not a
/// modification time.
#[test]
fn a_file_written_in_place_keeps_its_identity() {
    let tree = TempTree::new("dir-identity-rewritten");
    std::fs::write(tree.path("named"), b"first").expect("writable");
    let root = open(&tree, "");
    let before = block_on(root.child_identity("named")).expect("identifiable");

    std::fs::write(tree.path("named"), b"second, and longer").expect("writable");

    assert_eq!(block_on(root.child_identity("named")).expect("identifiable"), before);
}

#[test]
fn a_listing_names_every_child_and_says_what_each_one_is() {
    let tree = TempTree::new("dir-listing");
    std::fs::create_dir(tree.path("inner")).expect("creatable");
    std::fs::write(tree.path("note.txt"), b"x").expect("writable");
    std::os::unix::fs::symlink("inner", tree.path("link")).expect("linkable");

    let root = open(&tree, "");
    let mut listed = block_on(root.children()).expect("readable");
    listed.sort_by(|left, right| left.name.cmp(&right.name));

    assert_eq!(
        listed,
        vec![
            ChildEntry {
                name: "inner".to_owned(),
                kind: FileKind::Directory,
            },
            ChildEntry {
                name: "link".to_owned(),
                kind: FileKind::SymLink,
            },
            ChildEntry {
                name: "note.txt".to_owned(),
                kind: FileKind::File,
            },
        ]
    );
}

#[test]
fn a_bounded_child_read_stops_at_the_limit() {
    let tree = TempTree::new("dir-read");
    std::fs::write(tree.path("note.txt"), b"abcdefgh").expect("writable");

    let root = open(&tree, "");
    assert_eq!(
        block_on(root.read_child_prefix("note.txt", 3)).expect("readable"),
        b"abc"
    );
    assert_eq!(
        block_on(root.read_child_prefix("note.txt", 64)).expect("readable"),
        b"abcdefgh"
    );
}

/// The name was a file when the listing saw it. Reading it has to fail
/// rather than read whatever a link put in its place, because the caller
/// already decided this name was inside the area it may touch.
#[test]
fn a_bounded_child_read_refuses_a_link_and_a_directory() {
    let tree = TempTree::new("dir-read-kinds");
    std::fs::create_dir(tree.path("inner")).expect("creatable");
    std::fs::write(tree.path("note.txt"), b"x").expect("writable");
    std::os::unix::fs::symlink("note.txt", tree.path("link")).expect("linkable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.read_child_prefix("link", 64)),
        Err(FsError::WrongKind(_))
    ));
    assert!(matches!(
        block_on(root.read_child_prefix("inner", 64)),
        Err(FsError::WrongKind(_))
    ));
    assert!(matches!(
        block_on(root.read_child_prefix("absent", 64)),
        Err(FsError::NotFound(_))
    ));
}

#[test]
fn a_read_only_regular_file_accepts_hardlinks() {
    let tree = TempTree::new("regular-hardlink");
    std::fs::write(tree.path("target"), b"metadata").expect("writable");
    std::fs::hard_link(tree.path("target"), tree.path("alias")).expect("linkable");

    let root = open(&tree, "");
    let opened = block_on(root.open_read_only_regular(Path::new("target"), FinalSymlinkPolicy::NoFollow))
        .expect("hardlinks are safe for a read-only open");

    assert_eq!(block_on(opened.read_prefix(64)).expect("readable"), b"metadata");
}

#[test]
fn final_symlink_policy_refuses_or_follows_the_link_as_requested() {
    let tree = TempTree::new("regular-symlink");
    std::fs::write(tree.path("target"), b"metadata").expect("writable");
    std::os::unix::fs::symlink("target", tree.path("link")).expect("linkable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.open_read_only_regular(Path::new("link"), FinalSymlinkPolicy::NoFollow)),
        Err(FsError::WrongKind(_))
    ));

    let followed = block_on(root.open_read_only_regular(Path::new("link"), FinalSymlinkPolicy::Follow))
        .expect("the caller chose to follow the link");
    assert_eq!(block_on(followed.read_prefix(64)).expect("readable"), b"metadata");
    assert_eq!(
        block_on(followed.path_evidence()).expect("the descriptor reports its target"),
        tree.path("target").canonicalize().expect("the target exists")
    );
}

#[test]
fn a_deleted_open_file_keeps_its_bytes_but_loses_path_evidence() {
    let tree = TempTree::new("regular-deleted");
    std::fs::write(tree.path("target"), b"metadata").expect("writable");

    let root = open(&tree, "");
    let opened = block_on(root.open_read_only_regular(Path::new("target"), FinalSymlinkPolicy::NoFollow))
        .expect("the file exists");
    std::fs::remove_file(tree.path("target")).expect("removable");

    assert_eq!(block_on(opened.path_evidence()), Err(HandlePathUnavailableError));
    assert_eq!(
        block_on(opened.read_prefix(64)).expect("the descriptor remains open"),
        b"metadata"
    );
}

#[test]
fn a_directory_is_refused_without_waiting_for_file_bytes() {
    let tree = TempTree::new("regular-wrong-kind");
    std::fs::create_dir(tree.path("directory")).expect("creatable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.open_read_only_regular(Path::new("directory"), FinalSymlinkPolicy::Follow)),
        Err(FsError::WrongKind(_))
    ));
}

/// A final link identifies as the link, not as what it points at, which is
/// what keeps a swap of the link visible.
#[test]
fn a_childs_identity_describes_the_link_rather_than_its_target() {
    let tree = TempTree::new("dir-link-identity");
    std::fs::write(tree.path("note.txt"), b"x").expect("writable");
    std::os::unix::fs::symlink("note.txt", tree.path("link.txt")).expect("linkable");

    let root = open(&tree, "");
    let link = block_on(root.child_identity("link.txt")).expect("identifiable");
    let file = block_on(root.child_identity("note.txt")).expect("identifiable");
    assert_eq!(link.kind, trogonai_harness_types::FileKind::SymLink);
    assert_ne!(link.inode, file.inode);
}

#[test]
fn a_staged_name_is_claimed_or_the_creation_fails() {
    let tree = TempTree::new("dir-stage-exclusive");
    std::fs::write(tree.path("taken"), b"x").expect("writable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.create_child_file("taken", FilePermissions::DEFAULT_FILE)),
        Err(FsError::AlreadyExists(_))
    ));
    block_on(root.create_child_file("free", FilePermissions::DEFAULT_FILE)).expect("the name is free");
}

/// The property the whole staging sequence rests on: once the file is open,
/// what the handle reaches no longer depends on the name it was opened
/// under.
#[test]
fn a_staged_handle_keeps_reaching_its_file_after_the_name_moves() {
    let tree = TempTree::new("dir-stage-detach");

    let root = open(&tree, "");
    let mut staged =
        block_on(root.create_child_file("stage", FilePermissions::DEFAULT_FILE)).expect("the name is free");
    block_on(staged.write_all(b"content")).expect("writable");
    block_on(staged.sync()).expect("syncable");
    let staged_identity = block_on(staged.state()).expect("describable").identity;

    block_on(root.rename_child("stage", "final")).expect("movable");

    assert_eq!(block_on(staged.read_all()).expect("readable"), b"content");
    assert_eq!(
        block_on(root.child_state("final")).expect("it is there").identity,
        staged_identity,
        "a rename gives a file another name, not another identity"
    );
    assert_eq!(std::fs::read(tree.path("final")).expect("readable"), b"content");
}

/// A second name on the staged file is the one thing a map-backed double
/// cannot show, and the reason the commit checks it: it means someone else
/// found the file before it was named.
#[test]
fn a_second_name_on_a_staged_file_is_visible_on_the_handle() {
    let tree = TempTree::new("dir-stage-names");

    let root = open(&tree, "");
    let staged = block_on(root.create_child_file("stage", FilePermissions::DEFAULT_FILE)).expect("the name is free");
    assert_eq!(block_on(staged.state()).expect("describable").names, 1);

    std::fs::hard_link(tree.path("stage"), tree.path("also")).expect("linkable");
    assert_eq!(block_on(staged.state()).expect("describable").names, 2);
}

/// Creation asks for the bits and the process mask narrows them, so a file
/// that has to end up carrying the destination's bits is set afterwards.
#[test]
fn bits_set_through_the_handle_are_the_bits_the_file_carries() {
    let tree = TempTree::new("dir-stage-permissions");

    let root = open(&tree, "");
    let mut staged =
        block_on(root.create_child_file("stage", FilePermissions::DEFAULT_FILE)).expect("the name is free");
    block_on(staged.set_permissions(FilePermissions::from_mode(0o640))).expect("settable");

    assert_eq!(
        block_on(staged.state()).expect("describable").permissions,
        FilePermissions::from_mode(0o640)
    );
    assert_eq!(
        std::fs::metadata(tree.path("stage"))
            .expect("it is there")
            .permissions()
            .mode()
            & 0o7777,
        0o640
    );
}

#[test]
fn a_created_directory_is_refused_where_one_already_answers() {
    let tree = TempTree::new("dir-create");

    let root = open(&tree, "");
    block_on(root.create_child_dir("inner")).expect("nothing is there");
    assert!(matches!(
        block_on(root.create_child_dir("inner")),
        Err(FsError::AlreadyExists(_))
    ));
    assert!(tree.path("inner").is_dir());
}

#[test]
fn a_directory_that_still_holds_a_name_is_left_where_it_is() {
    let tree = TempTree::new("dir-remove");
    std::fs::create_dir(tree.path("full")).expect("creatable");
    std::fs::write(tree.path("full/inner"), b"x").expect("writable");
    std::fs::create_dir(tree.path("empty")).expect("creatable");

    let root = open(&tree, "");
    assert!(matches!(
        block_on(root.remove_child_dir("full")),
        Err(FsError::NotEmpty(_))
    ));
    block_on(root.remove_child_dir("empty")).expect("nothing is in it");
    assert!(!tree.path("empty").exists());
}
