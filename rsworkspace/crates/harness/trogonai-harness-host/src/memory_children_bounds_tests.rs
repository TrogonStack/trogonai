use super::*;

use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use crate::{DirectoryCoverage, DirectoryEntryLimit};
use futures_executor::block_on;

fn limit(count: usize) -> DirectoryEntryLimit {
    DirectoryEntryLimit::new(NonZeroUsize::new(count).unwrap())
}

async fn child(directory: &dyn Directory, name: &str) -> Box<dyn Directory> {
    match directory.open_child(name).await.unwrap() {
        Child::Directory(directory) => directory,
        Child::SymLink => panic!("expected a directory"),
    }
}

#[test]
fn held_memory_snapshots_keep_raw_boundaries_and_unfollowed_kinds() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_file("/w/a-file", "bytes")
            .with_directory("/w/b-dir")
            .with_link("/w/c-link", "/elsewhere");
        let root = files.root().await.unwrap();
        let held = child(root.as_ref(), "w").await;
        for (count, coverage) in [
            (1, DirectoryCoverage::Limited),
            (2, DirectoryCoverage::Limited),
            (3, DirectoryCoverage::Complete),
        ] {
            let batch = held.children_bounded(limit(count)).await.unwrap();
            assert_eq!(batch.raw_entries(), count);
            assert_eq!(batch.entries().len(), count);
            assert_eq!(batch.coverage(), coverage);
        }
        let batch = held
            .children_bounded(DirectoryEntryLimit::new(NonZeroUsize::MAX))
            .await
            .unwrap();
        assert_eq!(batch.raw_entries(), 3);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
        assert_eq!(
            batch.entries().iter().map(|entry| entry.kind).collect::<Vec<_>>(),
            [FileKind::File, FileKind::Directory, FileKind::SymLink]
        );
    });
}

#[test]
fn descendant_fanout_spends_one_immediate_slot_and_empty_is_complete() {
    block_on(async {
        let files = (0..1000).fold(MemoryFileSystem::new().with_directory("/w/empty"), |files, n| {
            files.with_file(format!("/w/shared/{n}"), "body")
        });
        let root = files.root().await.unwrap();
        let held = child(root.as_ref(), "w").await;
        let batch = held.children_bounded(limit(2)).await.unwrap();
        assert_eq!(batch.raw_entries(), 2);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
        assert_eq!(
            batch.entries().iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["empty", "shared"]
        );
        let empty = child(held.as_ref(), "empty").await;
        let batch = empty.children_bounded(limit(1)).await.unwrap();
        assert_eq!(batch.raw_entries(), 0);
        assert!(batch.entries().is_empty());
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    });
}

#[cfg(unix)]
#[test]
fn opaque_memory_names_spend_capacity_before_text_projection() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_bytes(Path::new("/w").join(OsString::from_vec(vec![0x80])), b"one".to_vec())
            .with_bytes(Path::new("/w").join(OsString::from_vec(vec![0x81])), b"two".to_vec());
        let root = files.root().await.unwrap();
        let held = child(root.as_ref(), "w").await;
        for (count, coverage) in [(1, DirectoryCoverage::Limited), (2, DirectoryCoverage::Complete)] {
            let batch = held.children_bounded(limit(count)).await.unwrap();
            assert!(batch.entries().is_empty());
            assert_eq!(batch.raw_entries(), count);
            assert_eq!(batch.coverage(), coverage);
        }
    });
}

#[test]
fn descriptor_mutations_keep_bounded_children_in_sync_with_the_index() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w")
            .with_directory("/w/left")
            .with_directory("/w/right");
        let root = files.root().await.unwrap();
        let held = child(root.as_ref(), "w").await;
        let left = child(held.as_ref(), "left").await;
        let right = child(held.as_ref(), "right").await;
        let mut stage = left
            .create_child_file("stage", FilePermissions::DEFAULT_FILE)
            .await
            .unwrap();
        stage.write_all(b"payload").await.unwrap();
        assert_eq!(
            left.children_bounded(limit(1)).await.unwrap().entries()[0].name,
            "stage"
        );
        left.rename_child_to("stage", right.as_ref(), "moved", false)
            .await
            .unwrap();
        assert_eq!(left.children_bounded(limit(1)).await.unwrap().raw_entries(), 0);
        assert_eq!(
            right.children_bounded(limit(1)).await.unwrap().entries()[0].name,
            "moved"
        );
        right.remove_child_file("moved").await.unwrap();
        held.remove_child_dir("left").await.unwrap();
        held.remove_child_dir("right").await.unwrap();
        let batch = held.children_bounded(limit(1)).await.unwrap();
        assert!(batch.entries().is_empty());
        assert_eq!(batch.raw_entries(), 0);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    });
}

#[test]
fn held_memory_acquisition_keeps_refusal_and_lists_a_removed_directory_as_empty() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w/locked")
            .with_refused("/w/locked")
            .with_directory("/w/removed");
        let root = files.root().await.unwrap();
        let held = child(root.as_ref(), "w").await;
        let locked = child(held.as_ref(), "locked").await;
        assert!(matches!(
            locked.children_bounded(limit(1)).await,
            Err(FsError::PermissionDenied(_))
        ));
        let removed = child(held.as_ref(), "removed").await;
        held.remove_child_dir("removed").await.unwrap();
        // As on a real host, the handle keeps the removed directory alive and
        // empty.
        let batch = removed.children_bounded(limit(1)).await.unwrap();
        assert!(batch.entries().is_empty());
        assert_eq!(batch.raw_entries(), 0);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    });
}

#[test]
fn overlapping_memory_names_keep_existing_symlink_precedence() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w/name")
            .with_file("/w/name", "file")
            .with_link("/w/name", "/elsewhere");
        let root = files.root().await.unwrap();
        let held = child(root.as_ref(), "w").await;
        let batch = held.children_bounded(limit(1)).await.unwrap();
        assert_eq!(batch.raw_entries(), 1);
        assert_eq!(batch.entries()[0].kind, FileKind::SymLink);
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    });
}
