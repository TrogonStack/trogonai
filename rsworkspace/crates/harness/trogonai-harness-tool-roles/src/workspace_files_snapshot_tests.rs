use std::any::Any;
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use trogonai_harness_host::{DirectoryChildrenBatch, EntryState, FsError, StagedFile};

use super::*;

#[derive(Clone)]
struct ObservedDirectory {
    batches: Arc<Mutex<VecDeque<Result<DirectoryChildrenBatch, FsError>>>>,
    acquisitions: Arc<AtomicUsize>,
    descriptions: Arc<AtomicUsize>,
}

impl ObservedDirectory {
    fn new(batches: impl IntoIterator<Item = Result<DirectoryChildrenBatch, FsError>>) -> Self {
        Self {
            batches: Arc::new(Mutex::new(batches.into_iter().collect())),
            acquisitions: Arc::new(AtomicUsize::new(0)),
            descriptions: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait]
impl Directory for ObservedDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(self.clone()))
    }

    async fn open_child(&self, _: &str) -> Result<Child, FsError> {
        panic!("unexpected child open")
    }

    async fn child_identity(&self, _: &str) -> Result<FileIdentity, FsError> {
        panic!("unexpected child identity")
    }

    async fn read_child_link(&self, _: &str) -> Result<std::path::PathBuf, FsError> {
        panic!("unexpected link read")
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        panic!("eager inventory is forbidden")
    }

    async fn children_bounded(&self, _: DirectoryEntryLimit) -> Result<DirectoryChildrenBatch, FsError> {
        self.acquisitions.fetch_add(1, Ordering::SeqCst);
        self.batches
            .lock()
            .expect("batches")
            .pop_front()
            .expect("unexpected additional acquisition")
    }

    async fn read_child_prefix(&self, _: &str, _: usize) -> Result<Vec<u8>, FsError> {
        panic!("unexpected child read")
    }

    async fn open_read_only_regular(
        &self,
        _: &Path,
        _: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        panic!("unexpected file open")
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        Ok(FileIdentity {
            birth: trogonai_harness_types::FileBirth::Unreported,
            device: 1,
            inode: 1,
            kind: FileKind::Directory,
        })
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        assert_eq!(name, "new");
        self.descriptions.fetch_add(1, Ordering::SeqCst);
        Ok(EntryState {
            identity: FileIdentity {
                birth: trogonai_harness_types::FileBirth::Unreported,
                device: 1,
                inode: 2,
                kind: FileKind::SymLink,
            },
            size: 0,
            names: 1,
            permissions: FilePermissions::DEFAULT_FILE,
        })
    }

    async fn create_child_dir(&self, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }

    async fn remove_child_dir(&self, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }

    async fn remove_child_file(&self, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }

    async fn create_child_file(&self, _: &str, _: FilePermissions) -> Result<Box<dyn StagedFile>, FsError> {
        panic!("unexpected mutation")
    }

    async fn rename_child(&self, _: &str, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }

    async fn rename_child_to(&self, _: &str, _: &dyn Directory, _: &str, _: bool) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }
}

fn empty() -> DirectoryChildrenBatch {
    DirectoryChildrenBatch::new(Vec::new(), 0, DirectoryCoverage::Complete)
}

fn child(coverage: DirectoryCoverage) -> DirectoryChildrenBatch {
    DirectoryChildrenBatch::new(
        vec![ChildEntry {
            name: "new".to_owned(),
            kind: FileKind::SymLink,
        }],
        1,
        coverage,
    )
}

fn with_observed_root(directory: ObservedDirectory) -> WorkspaceFiles {
    // Private insertion isolates interleavings that native admission cannot inject.
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true)
        .with_directory_snapshot_limit(DirectoryEntryLimit::new(NonZeroUsize::new(1).expect("positive")));
    files.roots.insert("main".to_owned(), Arc::new(directory));
    files
}

#[test]
fn a_page_discards_results_when_its_after_snapshot_is_incomplete() {
    let directory = ObservedDirectory::new([
        Ok(child(DirectoryCoverage::Complete)),
        Ok(child(DirectoryCoverage::Limited)),
    ]);
    let files = with_observed_root(directory.clone());
    assert_eq!(
        files.directory("main", "", None, 1),
        Err(WorkspaceFileError::LimitExceeded)
    );
    assert_eq!(directory.acquisitions.load(Ordering::SeqCst), 2);
    assert_eq!(directory.descriptions.load(Ordering::SeqCst), 1);
}

#[test]
fn a_page_discards_results_when_its_complete_after_revision_changes() {
    let directory = ObservedDirectory::new([Ok(empty()), Ok(child(DirectoryCoverage::Complete))]);
    let files = with_observed_root(directory.clone());
    assert_eq!(files.directory("main", "", None, 1), Err(WorkspaceFileError::Conflict));
    assert_eq!(directory.acquisitions.load(Ordering::SeqCst), 2);
}

#[test]
fn an_unchanged_page_reuses_its_before_snapshot_and_acquires_only_twice() {
    let directory = ObservedDirectory::new([Ok(empty()), Ok(empty())]);
    let files = with_observed_root(directory.clone());
    let page = files.directory("main", "", None, 1).expect("complete");
    assert!(page.entries.is_empty());
    assert!(!page.truncated);
    assert!(page.next.is_none());
    assert_eq!(directory.acquisitions.load(Ordering::SeqCst), 2);
}

#[test]
fn unsupported_bounded_acquisition_does_not_fall_back_to_eager_inventory() {
    let directory = ObservedDirectory::new([Err(FsError::Unsupported)]);
    assert_eq!(
        with_observed_root(directory).stat("main", ""),
        Err(WorkspaceFileError::Failed)
    );
}

#[test]
fn a_complete_batch_cannot_underreport_its_projected_children() {
    let batch = DirectoryChildrenBatch::new(
        child(DirectoryCoverage::Complete).into_entries(),
        0,
        DirectoryCoverage::Complete,
    );
    let directory = ObservedDirectory::new([Ok(batch)]);
    assert_eq!(
        with_observed_root(directory).stat("main", ""),
        Err(WorkspaceFileError::LimitExceeded)
    );
}

#[test]
fn a_complete_batch_cannot_hide_excess_raw_children_behind_empty_utf8_projection() {
    let batch = DirectoryChildrenBatch::new(Vec::new(), 2, DirectoryCoverage::Complete);
    let directory = ObservedDirectory::new([Ok(batch)]);
    assert_eq!(
        with_observed_root(directory).stat("main", ""),
        Err(WorkspaceFileError::LimitExceeded)
    );
}
