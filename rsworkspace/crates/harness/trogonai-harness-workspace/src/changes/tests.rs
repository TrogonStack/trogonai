use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::Metadata;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_types::FileIdentity;

use super::*;

/// A host that refuses one path, so a failed undo can be observed.
#[derive(Debug)]
struct Stubborn {
    inner: MemoryFileSystem,
    refused: Mutex<Vec<PathBuf>>,
}

impl Stubborn {
    fn refusing(inner: MemoryFileSystem, paths: &[&str]) -> Self {
        Self {
            inner,
            refused: Mutex::new(paths.iter().map(PathBuf::from).collect()),
        }
    }

    fn refuses(&self, path: &Path) -> bool {
        self.refused
            .lock()
            .expect("poisoned")
            .iter()
            .any(|refused| refused == path)
    }

    fn denied(path: &Path) -> FsError {
        FsError::PermissionDenied(path.to_path_buf())
    }
}

#[async_trait]
impl FileSystem for Stubborn {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        if self.refuses(path) {
            return Err(Self::denied(path));
        }
        self.inner.read(path).await
    }

    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        if self.refuses(path) {
            return Err(Self::denied(path));
        }
        self.inner.write(path, contents).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(path).await
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(path).await
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        if self.refuses(path) {
            return Err(Self::denied(path));
        }
        self.inner.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        if self.refuses(path) {
            return Err(Self::denied(path));
        }
        self.inner.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        if self.refuses(path) {
            return Err(Self::denied(path));
        }
        self.inner.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        if self.refuses(from) || self.refuses(to) {
            return Err(Self::denied(from));
        }
        self.inner.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.inner.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.inner.read_link(path).await
    }

    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.inner.entry_identity(path).await
    }
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn contents(files: &MemoryFileSystem, path: &str) -> Option<String> {
    files.snapshot(path)
}

#[test]
fn nothing_recorded_is_nothing_to_undo() {
    let files = MemoryFileSystem::new();
    let mut tracker = ChangeTracker::new();
    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("no host work"),
        Undone::Nothing
    );
}

#[test]
fn clearing_leaves_the_tracker_ready_to_record_again() {
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/a.txt"),
            to: PathBuf::from("/w/b.txt"),
            overwritten: Preimage::Contents(b"before".to_vec()),
        },
    );
    tracker.clear();
    assert!(tracker.is_empty());

    tracker.record(
        at(2),
        FileChange::Written {
            path: PathBuf::from("/w/reused.txt"),
            previous: Preimage::Absent,
        },
    );
    assert_eq!(tracker.len(), 1);
    assert_eq!(tracker.changes()[0].change().path(), Path::new("/w/reused.txt"));
}

#[test]
fn the_oldest_change_is_forgotten_rather_than_the_newest_refused() {
    let mut tracker = ChangeTracker::new();
    for index in 0..=MAX_TRACKED_CHANGES {
        tracker.record(
            at(index as u64),
            FileChange::Written {
                path: PathBuf::from(format!("/tracked/file-{index}")),
                previous: Preimage::Absent,
            },
        );
    }

    assert_eq!(tracker.len(), MAX_TRACKED_CHANGES);
    assert_eq!(
        tracker.changes()[0].change().path(),
        Path::new("/tracked/file-1"),
        "the stack keeps its order after an eviction"
    );
    assert_eq!(
        tracker.changes()[MAX_TRACKED_CHANGES - 1].change().path(),
        Path::new("/tracked/file-100"),
    );
}

#[test]
fn a_written_file_goes_back_to_what_it_held() {
    let files = MemoryFileSystem::new().with_file("/w/restore.txt", "modified");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/restore.txt"),
            previous: Preimage::Contents(b"original".to_vec()),
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/restore.txt"))
    );
    assert_eq!(contents(&files, "/w/restore.txt").as_deref(), Some("original"));
}

#[test]
fn a_file_that_was_not_there_before_is_taken_away_again() {
    let files = MemoryFileSystem::new().with_file("/w/new.txt", "new content");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Edited {
            path: PathBuf::from("/w/new.txt"),
            previous: Preimage::Absent,
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a removal"),
        Undone::Removed(PathBuf::from("/w/new.txt"))
    );
    assert_eq!(contents(&files, "/w/new.txt"), None);
}

#[test]
fn a_file_already_gone_still_reports_that_it_was_taken_away() {
    let files = MemoryFileSystem::new();
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/already-absent.txt"),
            previous: Preimage::Absent,
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a removal"),
        Undone::Removed(PathBuf::from("/w/already-absent.txt"))
    );
}

#[test]
fn a_deleted_file_comes_back_with_its_contents() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Deleted {
            path: PathBuf::from("/w/deleted.txt"),
            previous: Preimage::Contents(b"restored".to_vec()),
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/deleted.txt"))
    );
    assert_eq!(contents(&files, "/w/deleted.txt").as_deref(), Some("restored"));
}

#[test]
fn a_deleted_file_comes_back_after_its_directory_was_removed() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Deleted {
            path: PathBuf::from("/w/gone/deleted.txt"),
            previous: Preimage::Contents(b"restored".to_vec()),
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/gone/deleted.txt"))
    );
    assert_eq!(contents(&files, "/w/gone/deleted.txt").as_deref(), Some("restored"));
}

#[test]
fn a_written_file_comes_back_after_its_directory_was_removed() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/gone/written.txt"),
            previous: Preimage::Contents(b"original".to_vec()),
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/gone/written.txt"))
    );
    assert_eq!(contents(&files, "/w/gone/written.txt").as_deref(), Some("original"));
}

#[test]
fn a_moved_file_goes_back_after_the_directory_it_came_from_was_removed() {
    let files = MemoryFileSystem::new().with_file("/w/new.txt", "moved");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/gone/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            overwritten: Preimage::Absent,
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/gone/old.txt"))
    );
    assert_eq!(contents(&files, "/w/gone/old.txt").as_deref(), Some("moved"));
    assert_eq!(contents(&files, "/w/new.txt"), None);
}

#[test]
fn a_deletion_of_something_that_was_not_there_undoes_to_nothing() {
    let files = MemoryFileSystem::new();
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Deleted {
            path: PathBuf::from("/w/deleted.txt"),
            previous: Preimage::Absent,
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("nothing to do"),
        Undone::Nothing
    );
    assert!(tracker.is_empty());
}

#[test]
fn a_moved_file_goes_back_to_the_name_it_came_from() {
    let files = MemoryFileSystem::new().with_file("/w/new.txt", "moved");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            overwritten: Preimage::Absent,
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/old.txt"))
    );
    assert_eq!(contents(&files, "/w/old.txt").as_deref(), Some("moved"));
    assert_eq!(contents(&files, "/w/new.txt"), None);
}

#[test]
fn a_move_that_replaced_a_file_puts_that_file_back_too() {
    let files = MemoryFileSystem::new().with_file("/w/dest.txt", "source-bytes");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/source.txt"),
            to: PathBuf::from("/w/dest.txt"),
            overwritten: Preimage::Contents(b"dest-preimage".to_vec()),
        },
    );

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/source.txt"))
    );
    assert_eq!(contents(&files, "/w/source.txt").as_deref(), Some("source-bytes"));
    assert_eq!(contents(&files, "/w/dest.txt").as_deref(), Some("dest-preimage"));
}

#[test]
fn a_change_the_host_refused_still_leaves_the_stack() {
    let files = MemoryFileSystem::new();
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old-missing.txt"),
            to: PathBuf::from("/w/new-missing.txt"),
            overwritten: Preimage::Contents(b"unused".to_vec()),
        },
    );

    assert!(block_on(tracker.undo_last(&files)).is_err());
    assert!(
        tracker.is_empty(),
        "a failing undo is never retried into the same failure"
    );
    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("nothing left"),
        Undone::Nothing
    );
}

#[test]
fn a_restore_the_host_refused_is_never_reported_as_a_restore() {
    let files = Stubborn::refusing(MemoryFileSystem::new(), &["/w/missing-parent/file.txt"]);
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/missing-parent/file.txt"),
            previous: Preimage::Contents(b"content".to_vec()),
        },
    );

    let refused = block_on(tracker.undo_last(&files));
    assert!(
        matches!(refused, Err(UndoError::Host(FsError::PermissionDenied(_)))),
        "an uncaptured preimage must refuse restoration without truncating the file: {refused:?}",
    );
}

#[test]
fn a_file_that_was_never_read_is_not_undone_by_deleting_it() {
    let files = MemoryFileSystem::new().with_file("/w/big.bin", "still here");
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/big.bin"),
            previous: Preimage::Uncaptured,
        },
    );

    let refused = block_on(tracker.undo_last(&files));
    assert!(
        matches!(refused, Err(UndoError::NotCaptured(_))),
        "an uncaptured preimage must not be treated as an absent file: {refused:?}",
    );
    assert_eq!(
        contents(&files, "/w/big.bin").as_deref(),
        Some("still here"),
        "a file nobody could capture is a file nobody may delete",
    );
}

#[test]
fn a_missing_file_and_an_unreadable_one_are_captured_differently() {
    let files = Stubborn::refusing(
        MemoryFileSystem::new().with_file("/w/locked.txt", "secret"),
        &["/w/locked.txt"],
    );

    assert_eq!(
        block_on(Preimage::capture(&files, Path::new("/w/gone.txt"))),
        Preimage::Absent
    );
    assert_eq!(
        block_on(Preimage::capture(&files, Path::new("/w/locked.txt"))),
        Preimage::Uncaptured
    );
}

#[test]
fn a_file_at_the_size_limit_is_recorded_as_one_nobody_captured() {
    let big = vec![b'x'; MAX_CAPTURED_BYTES as usize];
    let files = MemoryFileSystem::new().with_directory("/w");
    block_on(files.write(Path::new("/w/limit.bin"), &big)).expect("a seeded file");

    assert_eq!(
        block_on(Preimage::capture(&files, Path::new("/w/limit.bin"))),
        Preimage::Uncaptured,
        "a file that was never present must retain that outcome",
    );
    assert_eq!(
        block_on(Preimage::capture(&files, Path::new("/w/small.txt"))),
        Preimage::Absent
    );
}
