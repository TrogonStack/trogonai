//! An approved external target reaches its one file or directory and nothing
//! beside or below it.

use trogonai_harness_contracts::permission::ResolvedReadTarget;

use super::*;

/// The target as the core would hand it over: the object at `path` opened
/// without following a link, with the canonical path and identity read from
/// that same open resource.
fn approved(path: &Path) -> ApprovedReadTarget {
    let canonical = fs::canonicalize(path).expect("canonical path");
    held_as(&canonical, &canonical)
}

/// Opens `object` and labels it `label`, as a core that got the pairing wrong
/// would.
fn held_as(object: &Path, label: &Path) -> ApprovedReadTarget {
    let (identity, held) = if fs::symlink_metadata(object).expect("metadata").is_dir() {
        let directory: Arc<dyn Directory> = Arc::from(files().open_absolute_directory(object).expect("open directory"));
        let identity = block_on(directory.identity()).expect("identity");
        (identity, HeldReadResource::Directory(directory))
    } else {
        let root = block_on(NativeDirectoryTree::new().root()).expect("root");
        let file: Arc<dyn OpenedRegularFile> =
            Arc::from(block_on(root.open_read_only_regular(object, FinalSymlinkPolicy::NoFollow)).expect("open file"));
        let identity = block_on(file.state()).expect("state").identity;
        (identity, HeldReadResource::File(file))
    };
    ApprovedReadTarget::new(
        ResolvedReadTarget {
            canonical_path: label.to_path_buf(),
            identity,
        },
        held,
    )
}

/// Reads all of `path` through the admitted target, as the guest would.
fn read_through(files: &mut WorkspaceFiles, path: &str) -> String {
    let opened = files.open("external-0", path).expect("open");
    let bytes = files.read(&opened, 0, 4096).expect("read");
    files.drop_file(opened).expect("drop");
    String::from_utf8(bytes).expect("utf-8")
}

fn files() -> WorkspaceFiles {
    WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true)
}

/// A directory holding the approved file, a sibling, and a subdirectory.
fn outside() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join("approved.txt"), "approved").expect("fixture");
    fs::write(directory.path().join("sibling.txt"), "sibling").expect("fixture");
    fs::create_dir(directory.path().join("below")).expect("fixture");
    fs::write(directory.path().join("below/child.txt"), "child").expect("fixture");
    directory
}

#[test]
fn an_approved_file_is_reached_by_its_own_name_and_named_by_its_canonical_path() {
    let outside = outside();
    let target = approved(&outside.path().join("approved.txt"));
    let mut files = files();

    let admitted = files.admit_target("external-0", &target).expect("admitted");

    assert_eq!(admitted.relative_path, "approved.txt");
    assert_eq!(admitted.shown, target.target().canonical_path.display().to_string());
    assert_eq!(files.admitted_target(), Some(&admitted));
    assert_eq!(
        files.stat("external-0", "approved.txt").expect("stat").kind,
        FileKind::File
    );
    assert!(files.open("external-0", "approved.txt").is_ok());
}

#[test]
fn a_file_beside_an_approved_file_is_not_reached() {
    let outside = outside();
    let mut files = files();
    files
        .admit_target("external-0", &approved(&outside.path().join("approved.txt")))
        .expect("admitted");

    for path in ["sibling.txt", ".", "below/child.txt", "below"] {
        assert_eq!(
            files.open("external-0", path).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
        assert_eq!(
            files.stat("external-0", path).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
    }
    assert_eq!(
        files.entries("external-0", ".", 10).err(),
        Some(WorkspaceFileError::EscapedRoot)
    );
}

#[test]
fn an_approved_directory_is_named_but_none_of_its_children_is_opened() {
    let outside = outside();
    let mut files = files();
    let admitted = files
        .admit_target("external-0", &approved(outside.path()))
        .expect("admitted");

    assert_eq!(admitted.relative_path, ".");
    let names = files.entries("external-0", ".", 10).expect("entries");
    assert_eq!(
        names
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["approved.txt", "below", "sibling.txt"]
    );
    for path in ["approved.txt", "below", "below/child.txt"] {
        assert_eq!(
            files.open("external-0", path).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
        assert_eq!(
            files.entries("external-0", path, 10).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
    }
    // A page proves each child's revision by opening it, so it is refused
    // even for the directory itself.
    assert_eq!(
        files.directory("external-0", ".", None, 10).err(),
        Some(WorkspaceFileError::PermissionDenied)
    );
}

#[test]
fn an_approved_target_cannot_be_staged_against_or_searched() {
    let outside = outside();
    let mut files = files();
    files
        .admit_target("external-0", &approved(&outside.path().join("approved.txt")))
        .expect("admitted");

    let staged = files.stage(WorkspaceChange::Write {
        target: MutationTarget {
            workspace_id: "external-0".to_owned(),
            relative_path: "approved.txt".to_owned(),
            expected: Precondition::Absent,
        },
        bytes: b"replaced".to_vec(),
    });
    assert_eq!(staged.err(), Some(WorkspaceFileError::Denied));
    assert_eq!(
        files.root_path("external-0").err(),
        Some(WorkspaceFileError::PermissionDenied)
    );
    assert_eq!(
        files.duplicate_root("external-0").err(),
        Some(WorkspaceFileError::PermissionDenied)
    );
    assert_eq!(
        fs::read_to_string(outside.path().join("approved.txt")).expect("read"),
        "approved"
    );
}

#[test]
fn a_file_replaced_since_approval_is_not_admitted() {
    let outside = outside();
    let path = outside.path().join("approved.txt");
    let target = approved(&path);
    // Deleted and recreated under the same name: the new file may well get
    // the freed inode, which device and inode alone could not tell apart. The
    // held file is what is checked, and it no longer has a name at all.
    fs::remove_file(&path).expect("remove");
    fs::write(&path, "a different file under the approved name").expect("replace");
    let mut files = files();

    assert_eq!(
        files.admit_target("external-0", &target).err(),
        Some(WorkspaceFileError::Conflict)
    );
    assert_eq!(files.admitted_target(), None);
}

#[test]
fn a_file_replaced_after_admission_is_still_read_as_the_approved_file() {
    let outside = outside();
    let path = outside.path().join("approved.txt");
    let mut files = files();
    files.admit_target("external-0", &approved(&path)).expect("admitted");

    fs::remove_file(&path).expect("remove");
    fs::write(&path, "a different file under the approved name").expect("replace");

    assert_eq!(read_through(&mut files, "approved.txt"), "approved");
    assert_eq!(
        files.stat("external-0", "approved.txt").expect("stat").len,
        "approved".len() as u64
    );
}

#[test]
fn a_directory_replaced_after_admission_still_lists_the_approved_directory() {
    let outside = outside();
    let approved_directory = outside.path().join("below");
    let mut files = files();
    files
        .admit_target("external-0", &approved(&approved_directory))
        .expect("admitted");

    fs::rename(&approved_directory, outside.path().join("moved")).expect("move away");
    fs::create_dir(&approved_directory).expect("recreate");
    fs::write(approved_directory.join("planted.txt"), "planted").expect("plant");

    let names = files.entries("external-0", ".", 10).expect("entries");
    assert_eq!(
        names
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["child.txt"]
    );
}

#[test]
fn a_label_that_does_not_name_the_held_file_is_not_admitted() {
    let outside = outside();
    let link = outside.path().join("link");
    std::os::unix::fs::symlink(outside.path().join("below"), &link).expect("link");
    let real = fs::canonicalize(outside.path().join("below/child.txt")).expect("canonical");
    let mut files = files();

    // The guest is shown the label, so a label naming anything but the held
    // file (here a spelling through a link) is refused.
    let mislabelled = held_as(&real, &link.join("child.txt"));
    assert_eq!(
        files.admit_target("external-0", &mislabelled).err(),
        Some(WorkspaceFileError::Conflict)
    );
    let sibling = held_as(&real, &outside.path().join("sibling.txt"));
    assert_eq!(
        files.admit_target("external-0", &sibling).err(),
        Some(WorkspaceFileError::Conflict)
    );
    assert_eq!(files.admitted_target(), None);
}

/// A search of `relative` through the external id.
fn external_search(
    query: crate::workspace_search::SearchQuery,
    relative: &str,
) -> crate::workspace_search::SearchInput {
    crate::workspace_search::SearchInput {
        workspace_id: "external-0".to_owned(),
        relative_path: relative.to_owned(),
        query,
        glob_filter: None,
        max_result_bytes: 64 * 1024,
        cursor: None,
        max_entries: 100,
        grep: crate::workspace_search::GrepOptions::default(),
    }
}

fn needle() -> crate::workspace_search::SearchQuery {
    crate::workspace_search::SearchQuery::Grep(crate::workspace_search::GrepPattern {
        text: "i".to_owned(),
        regular_expression: false,
        case_insensitive: false,
    })
}

async fn found(
    files: &WorkspaceFiles,
    input: crate::workspace_search::SearchInput,
) -> Result<Vec<String>, crate::workspace_search::WorkspaceSearchError> {
    let page = files.prepare_search(input)?.run().await?;
    Ok(page.hits.into_iter().map(|hit| hit.path).collect())
}

#[tokio::test]
async fn an_approved_search_directory_is_searched_below_it_and_reached_by_nothing_else() {
    let outside = outside();
    let mut files = files();
    let admitted = files
        .admit_search_target("external-0", &approved(outside.path()))
        .expect("admitted");

    assert_eq!(admitted.relative_path, ".");
    assert_eq!(files.search_target(), Some(&admitted));
    assert_eq!(
        found(&files, external_search(needle(), ".")).await,
        Ok(vec!["below/child.txt".to_owned(), "sibling.txt".to_owned()])
    );
    assert_eq!(
        found(
            &files,
            external_search(
                crate::workspace_search::SearchQuery::Glob("**/*.txt".to_owned()),
                "below",
            ),
        )
        .await,
        Ok(vec!["below/child.txt".to_owned()])
    );
    // The grant is for searching: nothing is opened, stated, listed or
    // staged through it.
    for path in [".", "approved.txt", "below/child.txt"] {
        assert_eq!(
            files.open("external-0", path).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
        assert_eq!(
            files.stat("external-0", path).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
    }
    assert!(files.entries("external-0", ".", 10).is_err());
    assert_eq!(
        found(&files, external_search(needle(), "..")).await.err(),
        Some(crate::workspace_search::WorkspaceSearchError::File(
            WorkspaceFileError::EscapedRoot
        ))
    );
}

#[tokio::test]
async fn an_approved_search_file_is_searched_alone_from_the_held_handle() {
    let outside = outside();
    let path = outside.path().join("approved.txt");
    let mut files = files();
    let admitted = files
        .admit_search_target("external-0", &approved(&path))
        .expect("admitted");

    assert_eq!(admitted.relative_path, "approved.txt");
    // The file is replaced after approval; the search still reads the file
    // that was judged, never the name.
    fs::rename(&path, outside.path().join("judged.txt")).expect("move aside");
    fs::write(&path, "planted").expect("plant");
    let grep = |text: &str| {
        crate::workspace_search::SearchQuery::Grep(crate::workspace_search::GrepPattern {
            text: text.to_owned(),
            regular_expression: false,
            case_insensitive: false,
        })
    };
    assert_eq!(
        found(&files, external_search(grep("approved"), "approved.txt")).await,
        Ok(vec!["approved.txt".to_owned()])
    );
    assert_eq!(
        found(&files, external_search(grep("planted"), "approved.txt")).await,
        Ok(Vec::new())
    );
    for beside in ["sibling.txt", ".", "below"] {
        assert_eq!(
            found(&files, external_search(grep("i"), beside)).await.err(),
            Some(crate::workspace_search::WorkspaceSearchError::File(
                WorkspaceFileError::EscapedRoot
            )),
            "{beside}"
        );
    }
}

#[tokio::test]
async fn a_target_lent_for_reads_is_not_searched_and_is_not_a_search_target() {
    let outside = outside();
    let mut files = files();
    files
        .admit_target("external-0", &approved(outside.path()))
        .expect("admitted");

    assert_eq!(files.search_target(), None);
    assert_eq!(
        found(&files, external_search(needle(), ".")).await.err(),
        Some(crate::workspace_search::WorkspaceSearchError::File(
            WorkspaceFileError::PermissionDenied
        ))
    );
}
