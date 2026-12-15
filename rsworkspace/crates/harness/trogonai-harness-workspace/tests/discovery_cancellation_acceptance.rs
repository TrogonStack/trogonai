#![allow(clippy::unwrap_used)]
//! Cancellation while classifying the final acquired entry must remain cancellation.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{
    CancelToken, DirectoryBatch, DirectoryEntryLimit, FileReadLimit, FileSystem, FsError, Metadata,
};
use trogonai_harness_types::FileIdentity;
use trogonai_harness_workspace::{DiscoveryError, DiscoveryOptions, FileDiscovery, WorkspaceRoot};

struct CancelAfterClassifying {
    files: MemoryFileSystem,
    cancel: CancelToken,
    classified: Arc<AtomicUsize>,
}

#[async_trait]
impl FileSystem for CancelAfterClassifying {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.files.read(path).await
    }

    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        self.files.read_prefix(path, limit).await
    }

    async fn read_prefix_bounded(&self, path: &Path, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.files.read_prefix_bounded(path, limit).await
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        self.files.write(path, bytes).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        let result = self.files.metadata(path).await;
        if path == Path::new("/w/keep.txt") && result.is_ok() {
            self.classified.fetch_add(1, Ordering::SeqCst);
            self.cancel.cancel();
        }
        result
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.files.read_dir(path).await
    }

    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        self.files.read_dir_bounded(path, limit).await
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.files.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.files.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.files.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.files.read_link(path).await
    }

    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.files.entry_identity(path).await
    }
}

fn assert_cancelled(options: DiscoveryOptions) {
    let cancel = CancelToken::new();
    let classified = Arc::new(AtomicUsize::new(0));
    let discovery = FileDiscovery::new(Arc::new(CancelAfterClassifying {
        files: MemoryFileSystem::new().with_file("/w/keep.txt", "kept"),
        cancel: cancel.clone(),
        classified: Arc::clone(&classified),
    }));
    let result = block_on(discovery.files(&WorkspaceRoot::new("/w").unwrap(), &options, &cancel));
    assert_eq!(
        classified.load(Ordering::SeqCst),
        1,
        "the real final entry metadata must have been acquired"
    );
    assert!(
        matches!(result, Err(DiscoveryError::Cancelled)),
        "cancelled classification must not publish a completed view: {result:?}"
    );
}

#[test]
fn final_ignore_aware_classification_cancellation_cannot_publish_success() {
    assert_cancelled(DiscoveryOptions::new());
}

#[test]
fn final_legacy_classification_cancellation_remains_cancelled() {
    assert_cancelled(DiscoveryOptions::new().without_ignore_rules());
}
