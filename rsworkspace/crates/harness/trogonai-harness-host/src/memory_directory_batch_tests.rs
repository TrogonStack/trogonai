#[cfg(unix)]
use std::ffi::OsString;
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use futures_executor::block_on;

use crate::memory::MemoryFileSystem;
use crate::{
    Child, Directory, DirectoryCoverage, DirectoryEntryLimit, DirectoryTree, FilePermissions, FileSystem, FsError,
};

fn limit(entries: usize) -> DirectoryEntryLimit {
    DirectoryEntryLimit::new(NonZeroUsize::new(entries).unwrap())
}

async fn complete(files: &MemoryFileSystem, path: &str, expected: &[&str]) {
    let batch = files.read_dir_bounded(Path::new(path), limit(100)).await.unwrap();
    let expected: Vec<_> = expected.iter().map(PathBuf::from).collect();
    assert_eq!(batch.entries(), expected);
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    assert_eq!(files.read_dir(Path::new(path)).await.unwrap(), expected);
}

async fn child(directory: &dyn Directory, name: &str) -> Box<dyn Directory> {
    match directory.open_child(name).await.unwrap() {
        Child::Directory(directory) => directory,
        Child::SymLink => panic!("expected a directory"),
    }
}

#[test]
fn an_explicit_empty_root_and_directory_are_complete() {
    block_on(async {
        let files = MemoryFileSystem::new().with_directory("/");
        complete(&files, "/", &[]).await;
        let files = files.with_directory("/w/empty");
        complete(&files, "/", &["/w"]).await;
        complete(&files, "/w", &["/w/empty"]).await;
        complete(&files, "/w/empty", &[]).await;
        files.remove_dir(Path::new("/w/empty")).await.unwrap();
        complete(&files, "/", &["/w"]).await;
        complete(&files, "/w", &[]).await;
    });
}

#[test]
fn raw_limits_distinguish_exact_eof_from_a_real_extra_child() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_file("/w/c", "c")
            .with_file("/w/a", "a")
            .with_file("/w/b", "b");
        for (count, expected, coverage) in [
            (1, vec!["/w/a"], DirectoryCoverage::Limited),
            (2, vec!["/w/a", "/w/b"], DirectoryCoverage::Limited),
            (3, vec!["/w/a", "/w/b", "/w/c"], DirectoryCoverage::Complete),
        ] {
            let batch = files.read_dir_bounded(Path::new("/w"), limit(count)).await.unwrap();
            assert_eq!(batch.entries(), expected.iter().map(PathBuf::from).collect::<Vec<_>>());
            assert_eq!(batch.coverage(), coverage);
        }
        let batch = files
            .read_dir_bounded(Path::new("/w"), DirectoryEntryLimit::new(NonZeroUsize::MAX))
            .await
            .unwrap();
        assert_eq!(batch.entries().len(), 3);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    });
}

#[test]
fn shared_descendants_contribute_one_child_until_their_directory_is_removed() {
    block_on(async {
        let files = MemoryFileSystem::new().with_directory("/w/shared");
        for index in 0..1000 {
            files
                .write(Path::new(&format!("/w/shared/{index}")), b"body")
                .await
                .unwrap();
        }
        let identity = files.entry_identity(Path::new("/w/shared")).await.unwrap();
        let batch = files.read_dir_bounded(Path::new("/w"), limit(1)).await.unwrap();
        assert_eq!(batch.entries(), [PathBuf::from("/w/shared")]);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
        for index in 0..999 {
            files.remove(Path::new(&format!("/w/shared/{index}"))).await.unwrap();
        }
        complete(&files, "/w", &["/w/shared"]).await;
        assert_eq!(files.entry_identity(Path::new("/w/shared")).await.unwrap(), identity);
        files.remove(Path::new("/w/shared/999")).await.unwrap();
        complete(&files, "/w", &["/w/shared"]).await;
        complete(&files, "/w/shared", &[]).await;
        files.remove_dir(Path::new("/w/shared")).await.unwrap();
        complete(&files, "/w", &[]).await;
        assert!(matches!(
            files.read_dir_bounded(Path::new("/w/shared"), limit(1)).await,
            Err(FsError::NotFound(_))
        ));
    });
}

#[test]
fn overwrites_hardlinks_and_symbolic_links_do_not_leave_phantom_children() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w")
            .with_file("/w/file", "first")
            .with_file("/w/file", "replacement")
            .with_hard_link("/w/file", "/w/alias")
            .with_link("/w/link", "/elsewhere/first")
            .with_link("/w/link", "/elsewhere/second");
        assert_eq!(
            files.entry_identity(Path::new("/w/file")).await.unwrap(),
            files.entry_identity(Path::new("/w/alias")).await.unwrap()
        );
        complete(&files, "/w", &["/w/alias", "/w/file", "/w/link"]).await;
        files.write(Path::new("/w/file"), b"third").await.unwrap();
        files.remove(Path::new("/w/file")).await.unwrap();
        complete(&files, "/w", &["/w/alias", "/w/link"]).await;
        files.remove(Path::new("/w/alias")).await.unwrap();
        let root = files.root().await.unwrap();
        let directory = child(root.as_ref(), "w").await;
        directory.remove_child_file("link").await.unwrap();
        complete(&files, "/w", &[]).await;
    });
}

#[test]
fn explicit_directories_survive_descendants_and_repeated_creation_without_extra_references() {
    block_on(async {
        let files = MemoryFileSystem::new().with_directory("/w");
        files.create_dir_all(Path::new("/w/new/deep")).await.unwrap();
        files.create_dir_all(Path::new("/w/new/deep")).await.unwrap();
        files.write(Path::new("/w/new/deep/file"), b"data").await.unwrap();
        files.remove(Path::new("/w/new/deep/file")).await.unwrap();
        complete(&files, "/w/new/deep", &[]).await;
        files.remove_dir(Path::new("/w/new/deep")).await.unwrap();
        complete(&files, "/w", &["/w/new"]).await;
        files.remove_dir(Path::new("/w/new")).await.unwrap();
        complete(&files, "/w", &[]).await;
    });
}

#[test]
fn file_replacement_and_directory_rekey_preserve_current_children_and_identities() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w")
            .with_file("/w/from", "source")
            .with_file("/w/to", "destination")
            .with_file("/w/old/deep/file", "nested")
            .with_link("/w/old/link", "/outside")
            .with_directory("/w/old/empty");
        let identity = files.entry_identity(Path::new("/w/from")).await.unwrap();
        files.rename(Path::new("/w/from"), Path::new("/w/to")).await.unwrap();
        assert_eq!(files.entry_identity(Path::new("/w/to")).await.unwrap(), identity);
        files.remove(Path::new("/w/to")).await.unwrap();
        complete(&files, "/w", &["/w/old"]).await;
        let directory_identity = files.entry_identity(Path::new("/w/old")).await.unwrap();
        let nested_identity = files.entry_identity(Path::new("/w/old/deep/file")).await.unwrap();
        files.rename(Path::new("/w/old"), Path::new("/w/new")).await.unwrap();
        complete(&files, "/w", &["/w/new"]).await;
        complete(&files, "/w/new", &["/w/new/deep", "/w/new/empty", "/w/new/link"]).await;
        assert_eq!(
            files.entry_identity(Path::new("/w/new")).await.unwrap(),
            directory_identity
        );
        assert_eq!(
            files.entry_identity(Path::new("/w/new/deep/file")).await.unwrap(),
            nested_identity
        );
        assert!(matches!(
            files.read_dir_bounded(Path::new("/w/old"), limit(1)).await,
            Err(FsError::NotFound(_))
        ));
    });
}

#[test]
fn descriptor_creates_staged_writes_moves_and_removals_keep_the_same_index() {
    block_on(async {
        let files = MemoryFileSystem::new().with_directory("/w");
        let root = files.root().await.unwrap();
        let directory = child(root.as_ref(), "w").await;
        directory.create_child_dir("left").await.unwrap();
        directory.create_child_dir("right").await.unwrap();
        let left = child(directory.as_ref(), "left").await;
        let right = child(directory.as_ref(), "right").await;
        let mut staged = left
            .create_child_file("stage", FilePermissions::DEFAULT_FILE)
            .await
            .unwrap();
        staged.write_all(b"first").await.unwrap();
        staged.write_all(b"second").await.unwrap();
        complete(&files, "/w/left", &["/w/left/stage"]).await;
        left.rename_child("stage", "ready").await.unwrap();
        complete(&files, "/w/left", &["/w/left/ready"]).await;
        let identity = left.child_identity("ready").await.unwrap();
        left.rename_child_to("ready", right.as_ref(), "arrived", false)
            .await
            .unwrap();
        complete(&files, "/w/left", &[]).await;
        complete(&files, "/w/right", &["/w/right/arrived"]).await;
        assert_eq!(right.child_identity("arrived").await.unwrap(), identity);
        assert!(matches!(
            directory.remove_child_dir("right").await,
            Err(FsError::NotEmpty(_))
        ));
        right.remove_child_file("arrived").await.unwrap();
        directory.remove_child_dir("left").await.unwrap();
        directory.remove_child_dir("right").await.unwrap();
        complete(&files, "/w", &[]).await;
    });
}

#[test]
fn descriptor_replacement_links_and_directory_moves_update_only_actual_names() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w/left")
            .with_directory("/w/right")
            .with_file("/w/left/source", "source")
            .with_file("/w/right/destination", "destination")
            .with_file("/w/left/tree/deep/file", "nested")
            .with_directory("/w/left/tree/empty")
            .with_link("/w/left/link", "/outside");
        let root = files.root().await.unwrap();
        let directory = child(root.as_ref(), "w").await;
        let left = child(directory.as_ref(), "left").await;
        let right = child(directory.as_ref(), "right").await;
        assert!(matches!(
            left.rename_child_to("source", right.as_ref(), "destination", false)
                .await,
            Err(FsError::AlreadyExists(_))
        ));
        complete(&files, "/w/left", &["/w/left/link", "/w/left/source", "/w/left/tree"]).await;
        left.rename_child_to("source", right.as_ref(), "destination", true)
            .await
            .unwrap();
        left.rename_child_to("link", right.as_ref(), "link", false)
            .await
            .unwrap();
        left.rename_child_to("tree", right.as_ref(), "tree", false)
            .await
            .unwrap();
        complete(&files, "/w/left", &[]).await;
        complete(
            &files,
            "/w/right",
            &["/w/right/destination", "/w/right/link", "/w/right/tree"],
        )
        .await;
        complete(&files, "/w/right/tree", &["/w/right/tree/deep", "/w/right/tree/empty"]).await;
        right.remove_child_file("link").await.unwrap();
        complete(&files, "/w/right", &["/w/right/destination", "/w/right/tree"]).await;
    });
}

#[test]
fn failures_preserve_refusal_kind_and_do_not_turn_absence_into_empty_coverage() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_file("/w/file", "content")
            .with_link("/w/link", "/elsewhere")
            .with_directory("/locked")
            .with_refused("/locked");
        assert!(matches!(
            files.read_dir_bounded(Path::new("/w/file"), limit(1)).await,
            Err(FsError::WrongKind(_))
        ));
        // A link to nothing is followed to nothing, as on a real host.
        for path in ["/missing", "/w/link"] {
            assert!(matches!(
                files.read_dir_bounded(Path::new(path), limit(1)).await,
                Err(FsError::NotFound(_))
            ));
        }
        assert!(matches!(
            files.read_dir_bounded(Path::new("/locked"), limit(1)).await,
            Err(FsError::PermissionDenied(_))
        ));
        complete(&files, "/w", &["/w/file", "/w/link"]).await;
    });
}

#[cfg(unix)]
#[test]
fn non_utf8_children_are_retained_and_spend_the_raw_budget() {
    block_on(async {
        let name = Path::new("/w").join(OsString::from_vec(vec![0xff]));
        let files = MemoryFileSystem::new().with_bytes(&name, b"bytes".to_vec());
        let batch = files.read_dir_bounded(Path::new("/w"), limit(1)).await.unwrap();
        assert_eq!(batch.entries(), [name]);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    });
}

#[test]
fn overlapping_seed_names_keep_each_namespace_contribution_until_removed() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w")
            .with_directory("/w/name")
            .with_directory("/w/name")
            .with_file("/w/name", "file")
            .with_link("/w/name", "/outside");
        complete(&files, "/w", &["/w/name"]).await;
        files.remove(Path::new("/w/name")).await.unwrap();
        complete(&files, "/w", &["/w/name"]).await;
        let root = files.root().await.unwrap();
        let directory = child(root.as_ref(), "w").await;
        directory.remove_child_file("name").await.unwrap();
        complete(&files, "/w/name", &[]).await;
        files.remove_dir(Path::new("/w/name")).await.unwrap();
        complete(&files, "/w", &[]).await;
    });
}

#[test]
fn legacy_empty_path_existence_is_preserved_without_fabricating_bounded_coverage() {
    block_on(async {
        let files = MemoryFileSystem::new().with_file("/w/file", "body");
        assert_eq!(files.read_dir(Path::new("")).await.unwrap(), [PathBuf::from("/")]);
        assert!(matches!(
            files.read_dir_bounded(Path::new(""), limit(1)).await,
            Err(FsError::NotFound(_))
        ));
    });
}
