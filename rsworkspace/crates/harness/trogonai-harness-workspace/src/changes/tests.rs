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
    only_writes: bool,
    birth: FileBirth,
}

impl Stubborn {
    fn refusing(inner: MemoryFileSystem, paths: &[&str]) -> Self {
        Self {
            inner,
            refused: Mutex::new(paths.iter().map(PathBuf::from).collect()),
            only_writes: false,
            birth: FileBirth::Unreported,
        }
    }

    /// Refuses to write these paths and lets everything else through.
    fn refusing_writes(inner: MemoryFileSystem, paths: &[&str]) -> Self {
        Self {
            only_writes: true,
            ..Self::refusing(inner, paths)
        }
    }

    /// Refuses nothing from here on.
    fn relent(&self) {
        self.refused.lock().expect("poisoned").clear();
    }

    fn refuses(&self, path: &Path) -> bool {
        !self.only_writes && self.names(path)
    }

    fn names(&self, path: &Path) -> bool {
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
        if self.names(path) {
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
        let identity = self.inner.entry_identity(path).await?;
        Ok(FileIdentity {
            birth: self.birth,
            ..identity
        })
    }
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn contents(files: &MemoryFileSystem, path: &str) -> Option<String> {
    files.snapshot(path)
}

/// Moves an entry and records the move, as a session that tracks it would.
fn moved(files: &MemoryFileSystem, from: &str, to: &str) -> ChangeTracker {
    let (from, to) = (PathBuf::from(from), PathBuf::from(to));
    let mut tracker = ChangeTracker::new();
    block_on(async {
        let moved = MovedEntry::capture(files, &from).await;
        let overwritten = Preimage::capture(files, &to).await;
        files.rename(&from, &to).await.expect("a move");
        tracker.record(
            at(1),
            FileChange::Renamed {
                from,
                to,
                moved,
                overwritten,
            },
        );
    });
    tracker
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
            moved: MovedEntry::default(),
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
            moved: block_on(MovedEntry::capture(&files, Path::new("/w/new.txt"))),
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
            moved: block_on(MovedEntry::capture(&files, Path::new("/w/new.txt"))),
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
            moved: block_on(MovedEntry::capture(&files, Path::new("/w/dest.txt"))),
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
fn a_change_the_host_refused_stays_until_it_is_cleared() {
    let files = MemoryFileSystem::new();
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old-missing.txt"),
            to: PathBuf::from("/w/new-missing.txt"),
            moved: MovedEntry::default(),
            overwritten: Preimage::Contents(b"unused".to_vec()),
        },
    );

    let refused = block_on(tracker.undo_last(&files));
    assert!(
        matches!(refused, Err(UndoError::Host(FsError::NotFound(_)))),
        "{refused:?}"
    );
    assert_eq!(tracker.len(), 1, "nothing was taken back");

    tracker.clear();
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

#[test]
fn a_file_put_where_the_moved_one_was_is_not_moved_back_in_its_place() {
    let files = MemoryFileSystem::new().with_file("/w/old.txt", "moved");
    let mut tracker = moved(&files, "/w/old.txt", "/w/new.txt");
    block_on(files.remove(Path::new("/w/new.txt"))).expect("a removal");
    block_on(files.write(Path::new("/w/new.txt"), b"someone else's")).expect("a replacement");

    let refused = block_on(tracker.undo_last(&files));

    assert!(matches!(refused, Err(UndoError::Replaced(_))), "{refused:?}");
    assert_eq!(contents(&files, "/w/new.txt").as_deref(), Some("someone else's"));
    assert_eq!(contents(&files, "/w/old.txt"), None);
    assert_eq!(tracker.len(), 1, "nothing was taken back, so the record stays");
}

#[test]
fn a_dangling_link_put_where_the_moved_file_was_counts_as_a_replacement() {
    let files = MemoryFileSystem::new().with_file("/w/old.txt", "moved");
    let mut tracker = moved(&files, "/w/old.txt", "/w/new.txt");
    block_on(files.remove(Path::new("/w/new.txt"))).expect("a removal");
    let files = files.with_link("/w/new.txt", "/w/nowhere");

    let refused = block_on(tracker.undo_last(&files));

    assert!(matches!(refused, Err(UndoError::Replaced(_))), "{refused:?}");
    assert_eq!(tracker.len(), 1, "nothing was taken back, so the record stays");
}

#[test]
fn a_move_taken_half_back_is_finished_by_the_next_undo() {
    let inner = MemoryFileSystem::new()
        .with_file("/w/old.txt", "moved")
        .with_file("/w/new.txt", "overwritten");
    let mut tracker = moved(&inner, "/w/old.txt", "/w/new.txt");
    let files = Stubborn::refusing_writes(inner.clone(), &["/w/new.txt"]);

    let refused = block_on(tracker.undo_last(&files));
    assert!(
        matches!(refused, Err(UndoError::Host(FsError::PermissionDenied(_)))),
        "{refused:?}"
    );
    assert_eq!(contents(&inner, "/w/old.txt").as_deref(), Some("moved"));
    assert_eq!(contents(&inner, "/w/new.txt"), None);

    files.relent();
    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("the rest of the restore"),
        Undone::Restored(PathBuf::from("/w/new.txt"))
    );
    assert_eq!(contents(&inner, "/w/old.txt").as_deref(), Some("moved"));
    assert_eq!(contents(&inner, "/w/new.txt").as_deref(), Some("overwritten"));
    assert!(tracker.is_empty());
}

#[test]
fn a_moved_file_put_back_by_a_later_undo_is_still_recognised() {
    let files = MemoryFileSystem::new().with_file("/w/old.txt", "moved");
    let mut tracker = moved(&files, "/w/old.txt", "/w/new.txt");
    let path = PathBuf::from("/w/new.txt");
    let previous = block_on(Preimage::capture(&files, &path));
    block_on(files.remove(&path)).expect("a removal");
    tracker.record(at(2), FileChange::Deleted { path, previous });

    block_on(tracker.undo_last(&files)).expect("the delete taken back");
    block_on(tracker.undo_last(&files)).expect("the move taken back");

    assert_eq!(contents(&files, "/w/old.txt").as_deref(), Some("moved"));
    assert_eq!(contents(&files, "/w/new.txt"), None);
}

#[test]
fn a_moved_directory_is_recognised_and_one_made_in_its_place_is_not() {
    let files = MemoryFileSystem::new().with_file("/w/old/kept.txt", "kept");
    let mut tracker = moved(&files, "/w/old", "/w/new");
    block_on(tracker.undo_last(&files)).expect("the move taken back");
    assert_eq!(contents(&files, "/w/old/kept.txt").as_deref(), Some("kept"));

    let mut tracker = moved(&files, "/w/old", "/w/new");
    block_on(files.rename(Path::new("/w/new"), Path::new("/w/elsewhere"))).expect("a second move");
    block_on(files.create_dir_all(Path::new("/w/new"))).expect("another directory");

    let refused = block_on(tracker.undo_last(&files));
    assert!(matches!(refused, Err(UndoError::Replaced(_))), "{refused:?}");
    assert!(!block_on(files.exists(Path::new("/w/old"))));
}

#[test]
fn an_inode_number_decides_for_a_file_only_when_its_birth_is_known() {
    let path = Path::new("/w/new.txt");
    let still_recognised = |birth| {
        let files = Stubborn {
            birth,
            ..Stubborn::refusing(MemoryFileSystem::new().with_file(path, "moved"), &[])
        };
        block_on(async {
            let moved = MovedEntry::capture(&files, path).await;
            files.write(path, b"edited in place").await.expect("an edit");
            moved.is_at(&files, path).await
        })
    };

    assert!(!still_recognised(FileBirth::Unreported));
    assert!(still_recognised(FileBirth::At {
        seconds: 1,
        nanoseconds: 0,
    }));
}

#[test]
fn a_move_over_a_file_nobody_captured_is_taken_back_and_says_what_is_missing() {
    let files = MemoryFileSystem::new().with_file("/w/new.txt", "moved");
    let moved = block_on(MovedEntry::capture(&files, Path::new("/w/new.txt")));
    let mut tracker = ChangeTracker::new();
    tracker.record(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            moved,
            overwritten: Preimage::Uncaptured,
        },
    );

    let refused = block_on(tracker.undo_last(&files));

    assert!(
        matches!(&refused, Err(UndoError::NotCaptured(path)) if path == Path::new("/w/new.txt")),
        "{refused:?}"
    );
    assert_eq!(contents(&files, "/w/old.txt").as_deref(), Some("moved"));
    assert!(tracker.is_empty(), "no later attempt could do better");
}

#[test]
fn an_observed_write_is_taken_back_while_the_file_still_holds_what_it_wrote() {
    let files = MemoryFileSystem::new().with_file("/w/note.txt", "agent");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/note.txt"),
            previous: Preimage::Contents(b"original".to_vec()),
        },
        &files,
    ));

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("a restore"),
        Undone::Restored(PathBuf::from("/w/note.txt"))
    );
    assert_eq!(contents(&files, "/w/note.txt").as_deref(), Some("original"));
}

#[test]
fn an_observed_write_leaves_a_later_user_edit_alone() {
    let files = MemoryFileSystem::new().with_file("/w/note.txt", "agent");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/note.txt"),
            previous: Preimage::Contents(b"original".to_vec()),
        },
        &files,
    ));
    block_on(files.write(Path::new("/w/note.txt"), b"user edit")).expect("a user edit");

    let refused = block_on(tracker.undo_last(&files));

    assert!(
        matches!(&refused, Err(UndoError::ChangedSince(path)) if path == Path::new("/w/note.txt")),
        "{refused:?}"
    );
    assert_eq!(contents(&files, "/w/note.txt").as_deref(), Some("user edit"));
    assert_eq!(
        tracker.len(),
        1,
        "the blocked record stays until the caller discards it"
    );

    assert!(tracker.discard_last().is_some());
    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("nothing left"),
        Undone::Nothing
    );
}

#[test]
fn an_observed_delete_leaves_a_file_created_since_alone() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Deleted {
            path: PathBuf::from("/w/deleted.txt"),
            previous: Preimage::Contents(b"old".to_vec()),
        },
        &files,
    ));
    block_on(files.write(Path::new("/w/deleted.txt"), b"new user file")).expect("a later create");

    let refused = block_on(tracker.undo_last(&files));

    assert!(
        matches!(&refused, Err(UndoError::ChangedSince(path)) if path == Path::new("/w/deleted.txt")),
        "{refused:?}"
    );
    assert_eq!(contents(&files, "/w/deleted.txt").as_deref(), Some("new user file"));
    assert_eq!(tracker.len(), 1);
}

#[test]
fn an_observed_rename_leaves_a_new_entry_at_the_old_name_alone() {
    let files = MemoryFileSystem::new().with_file("/w/new.txt", "moved");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            moved: block_on(MovedEntry::capture(&files, Path::new("/w/new.txt"))),
            overwritten: Preimage::Absent,
        },
        &files,
    ));
    block_on(files.write(Path::new("/w/old.txt"), b"user created")).expect("a later create");

    let refused = block_on(tracker.undo_last(&files));

    assert!(
        matches!(&refused, Err(UndoError::ChangedSince(path)) if path == Path::new("/w/old.txt")),
        "{refused:?}"
    );
    assert_eq!(contents(&files, "/w/old.txt").as_deref(), Some("user created"));
    assert_eq!(contents(&files, "/w/new.txt").as_deref(), Some("moved"));
    assert_eq!(tracker.len(), 1);
}

#[test]
fn an_observed_rename_still_undoes_when_the_destination_is_unchanged() {
    let files = MemoryFileSystem::new().with_file("/w/old.txt", "moved");
    let moved = block_on(MovedEntry::capture(&files, Path::new("/w/old.txt")));
    block_on(files.rename(Path::new("/w/old.txt"), Path::new("/w/new.txt"))).expect("a move");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            moved,
            overwritten: Preimage::Absent,
        },
        &files,
    ));

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("the unchanged rename is undoable"),
        Undone::Restored(PathBuf::from("/w/old.txt"))
    );
    assert_eq!(contents(&files, "/w/old.txt").as_deref(), Some("moved"));
    assert!(contents(&files, "/w/new.txt").is_none());
}

#[test]
fn an_observed_rename_rejects_a_replacement_at_the_destination() {
    let files = MemoryFileSystem::new().with_file("/w/old.txt", "moved");
    let moved = block_on(MovedEntry::capture(&files, Path::new("/w/old.txt")));
    block_on(files.rename(Path::new("/w/old.txt"), Path::new("/w/new.txt"))).expect("a move");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            moved,
            overwritten: Preimage::Absent,
        },
        &files,
    ));
    block_on(files.write(Path::new("/w/new.txt"), b"user replacement")).expect("a replacement");

    let refused = block_on(tracker.undo_last(&files));
    assert!(matches!(refused, Err(UndoError::Replaced(path)) if path == Path::new("/w/new.txt")));
    assert_eq!(contents(&files, "/w/new.txt").as_deref(), Some("user replacement"));
}

#[test]
fn an_observed_rename_keeps_the_moved_entry_identity_check() {
    let inner = MemoryFileSystem::new().with_file("/w/old.txt", "moved");
    let files = Stubborn {
        birth: FileBirth::At {
            seconds: 1,
            nanoseconds: 0,
        },
        ..Stubborn::refusing(inner.clone(), &[])
    };
    let moved = block_on(MovedEntry::capture(&files, Path::new("/w/old.txt")));
    block_on(files.rename(Path::new("/w/old.txt"), Path::new("/w/new.txt"))).expect("a move");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            moved,
            overwritten: Preimage::Absent,
        },
        &files,
    ));
    block_on(files.write(Path::new("/w/new.txt"), b"updated in place")).expect("an in-place edit");

    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("the same moved entry is still recognised"),
        Undone::Restored(PathBuf::from("/w/old.txt"))
    );
}

#[test]
fn an_observed_move_taken_half_back_is_finished_by_the_next_undo() {
    let inner = MemoryFileSystem::new().with_file("/w/new.txt", "moved");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            moved: block_on(MovedEntry::capture(&inner, Path::new("/w/new.txt"))),
            overwritten: Preimage::Contents(b"overwritten".to_vec()),
        },
        &inner,
    ));
    let files = Stubborn::refusing_writes(inner.clone(), &["/w/new.txt"]);

    let refused = block_on(tracker.undo_last(&files));
    assert!(
        matches!(refused, Err(UndoError::Host(FsError::PermissionDenied(_)))),
        "{refused:?}"
    );
    assert_eq!(contents(&inner, "/w/old.txt").as_deref(), Some("moved"));
    assert_eq!(contents(&inner, "/w/new.txt"), None);

    files.relent();
    assert_eq!(
        block_on(tracker.undo_last(&files)).expect("the rest of the restore"),
        Undone::Restored(PathBuf::from("/w/new.txt"))
    );
    assert_eq!(contents(&inner, "/w/old.txt").as_deref(), Some("moved"));
    assert_eq!(contents(&inner, "/w/new.txt").as_deref(), Some("overwritten"));
    assert!(tracker.is_empty());
}

#[test]
fn an_observed_change_whose_result_was_never_read_is_not_undone() {
    let big = vec![b'a'; MAX_CAPTURED_BYTES as usize];
    let files = MemoryFileSystem::new().with_directory("/w");
    block_on(files.write(Path::new("/w/big.bin"), &big)).expect("the agent's file");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/big.bin"),
            previous: Preimage::Absent,
        },
        &files,
    ));
    let replaced = vec![b'u'; MAX_CAPTURED_BYTES as usize];
    block_on(files.write(Path::new("/w/big.bin"), &replaced)).expect("a later user replacement");

    let refused = block_on(tracker.undo_last(&files));

    assert!(
        matches!(&refused, Err(UndoError::Unverified(path)) if path == Path::new("/w/big.bin")),
        "{refused:?}"
    );
    assert_eq!(
        block_on(files.read(Path::new("/w/big.bin"))).expect("the user's file is still there"),
        replaced
    );
    assert_eq!(
        tracker.len(),
        1,
        "the blocked record stays until the caller discards it"
    );
}

#[test]
fn an_observed_delete_leaves_a_dangling_link_made_since_alone() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Deleted {
            path: PathBuf::from("/w/gone.txt"),
            previous: Preimage::Contents(b"old".to_vec()),
        },
        &files,
    ));
    let files = files.with_link("/w/gone.txt", "/w/nowhere.txt");

    let refused = block_on(tracker.undo_last(&files));

    assert!(
        matches!(&refused, Err(UndoError::ChangedSince(path)) if path == Path::new("/w/gone.txt")),
        "{refused:?}"
    );
    assert_eq!(
        block_on(files.read_link(Path::new("/w/gone.txt"))).expect("a link query"),
        Some(PathBuf::from("/w/nowhere.txt")),
        "the user's link is left as it was"
    );
    assert_eq!(
        contents(&files, "/w/nowhere.txt"),
        None,
        "nothing is written through it"
    );
    assert_eq!(tracker.len(), 1);
}

#[test]
fn an_observed_rename_leaves_a_dangling_link_at_the_old_name_alone() {
    let files = MemoryFileSystem::new().with_file("/w/old.txt", "moved");
    let moved = block_on(MovedEntry::capture(&files, Path::new("/w/old.txt")));
    block_on(files.rename(Path::new("/w/old.txt"), Path::new("/w/new.txt"))).expect("a move");
    let mut tracker = ChangeTracker::new();
    block_on(tracker.record_observed(
        at(1),
        FileChange::Renamed {
            from: PathBuf::from("/w/old.txt"),
            to: PathBuf::from("/w/new.txt"),
            moved,
            overwritten: Preimage::Absent,
        },
        &files,
    ));
    let files = files.with_link("/w/old.txt", "/w/nowhere.txt");

    let refused = block_on(tracker.undo_last(&files));

    assert!(
        matches!(&refused, Err(UndoError::ChangedSince(path)) if path == Path::new("/w/old.txt")),
        "{refused:?}"
    );
    assert_eq!(
        block_on(files.read_link(Path::new("/w/old.txt"))).expect("a link query"),
        Some(PathBuf::from("/w/nowhere.txt"))
    );
    assert_eq!(contents(&files, "/w/new.txt").as_deref(), Some("moved"));
}

#[test]
fn committed_writes_to_one_path_are_each_undone_in_turn() {
    let files = MemoryFileSystem::new().with_file("/w/note.txt", "second");
    let mut tracker = ChangeTracker::new();
    tracker.record_committed(
        at(1),
        FileChange::Written {
            path: PathBuf::from("/w/note.txt"),
            previous: Preimage::Contents(b"original".to_vec()),
        },
        ContentHash::of(b"first"),
    );
    tracker.record_committed(
        at(2),
        FileChange::Written {
            path: PathBuf::from("/w/note.txt"),
            previous: Preimage::Contents(b"first".to_vec()),
        },
        ContentHash::of(b"second"),
    );

    block_on(tracker.undo_last(&files)).expect("the second write is undone");
    assert_eq!(contents(&files, "/w/note.txt").as_deref(), Some("first"));
    block_on(tracker.undo_last(&files)).expect("the first write is undone");
    assert_eq!(contents(&files, "/w/note.txt").as_deref(), Some("original"));
}
