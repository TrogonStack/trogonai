#![allow(clippy::panic, clippy::unwrap_used)]
//! Picker loads cannot adopt or persist an incomplete workspace inventory.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem};
use trogonai_harness_host::{CancelToken, MapEnvironment};
use trogonai_harness_workspace::file_index_load::IndexLoadCache;
use trogonai_harness_workspace::{
    AccessScope, FileDiscovery, IndexCacheAttempt, IndexState, LoadOutcome, LoadStage, WorkspaceAccess, WorkspaceRoot,
    WorkspaceRuntime, load_index,
};

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").unwrap()
}

#[derive(Clone)]
struct ObservedPicker {
    files: MemoryFileSystem,
    listings: Arc<std::sync::Mutex<Vec<std::path::PathBuf>>>,
}

#[async_trait::async_trait]
impl trogonai_harness_host::FileSystem for ObservedPicker {
    async fn read(&self, path: &std::path::Path) -> Result<Vec<u8>, trogonai_harness_host::FsError> {
        self.files.read(path).await
    }
    async fn read_prefix_bounded(
        &self,
        path: &std::path::Path,
        limit: trogonai_harness_host::FileReadLimit,
    ) -> Result<Vec<u8>, trogonai_harness_host::FsError> {
        self.files.read_prefix_bounded(path, limit).await
    }
    async fn write(&self, path: &std::path::Path, bytes: &[u8]) -> Result<(), trogonai_harness_host::FsError> {
        self.files.write(path, bytes).await
    }
    async fn metadata(
        &self,
        path: &std::path::Path,
    ) -> Result<trogonai_harness_host::Metadata, trogonai_harness_host::FsError> {
        self.files.metadata(path).await
    }
    async fn read_dir(&self, _: &std::path::Path) -> Result<Vec<std::path::PathBuf>, trogonai_harness_host::FsError> {
        panic!("picker must not acquire an eager root readability listing");
    }
    async fn read_dir_bounded(
        &self,
        path: &std::path::Path,
        limit: trogonai_harness_host::DirectoryEntryLimit,
    ) -> Result<trogonai_harness_host::DirectoryBatch, trogonai_harness_host::FsError> {
        self.listings.lock().unwrap().push(path.to_path_buf());
        self.files.read_dir_bounded(path, limit).await
    }
    async fn remove(&self, path: &std::path::Path) -> Result<(), trogonai_harness_host::FsError> {
        self.files.remove(path).await
    }
    async fn remove_dir(&self, path: &std::path::Path) -> Result<(), trogonai_harness_host::FsError> {
        self.files.remove_dir(path).await
    }
    async fn create_dir_all(&self, path: &std::path::Path) -> Result<(), trogonai_harness_host::FsError> {
        self.files.create_dir_all(path).await
    }
    async fn rename(&self, from: &std::path::Path, to: &std::path::Path) -> Result<(), trogonai_harness_host::FsError> {
        self.files.rename(from, to).await
    }
    async fn canonicalize(&self, path: &std::path::Path) -> Result<std::path::PathBuf, trogonai_harness_host::FsError> {
        self.files.canonicalize(path).await
    }
    async fn read_link(
        &self,
        path: &std::path::Path,
    ) -> Result<Option<std::path::PathBuf>, trogonai_harness_host::FsError> {
        self.files.read_link(path).await
    }
    async fn entry_identity(
        &self,
        path: &std::path::Path,
    ) -> Result<trogonai_harness_types::FileIdentity, trogonai_harness_host::FsError> {
        self.files.entry_identity(path).await
    }
}

fn budget(units: usize) -> trogonai_harness_workspace::DiscoveryBudget {
    trogonai_harness_workspace::DiscoveryBudget::new(trogonai_harness_workspace::DiscoveryLimits::new(
        trogonai_harness_host::DirectoryEntryLimit::new(std::num::NonZeroUsize::new(2).unwrap()),
        std::num::NonZeroUsize::new(units).unwrap(),
    ))
}

#[test]
fn picker_files_and_directories_spend_the_same_operation_allowance() {
    block_on(async {
        let listings = Arc::default();
        let discovery = FileDiscovery::new(Arc::new(ObservedPicker {
            files: MemoryFileSystem::new().with_file("/w/kept.txt", "kept"),
            listings: Arc::clone(&listings),
        }));
        let mut budget = budget(4);
        let result = trogonai_harness_workspace::file_index_load::discover_scope_candidates_with_budget(
            &discovery,
            &AccessScope::primary_only(root()),
            &CancelToken::new(),
            &mut budget,
        )
        .await;
        assert_eq!(*listings.lock().unwrap(), [std::path::PathBuf::from("/w")]);
        assert_eq!(budget.used(), 2);
        assert!(
            matches!(result, Err(trogonai_harness_workspace::DiscoveryError::Incomplete(_))),
            "one completed file scan cannot reset the directory scan allowance: {result:?}"
        );
    });
}

#[test]
fn picker_roots_spend_the_same_operation_allowance() {
    block_on(async {
        let listings = Arc::default();
        let discovery = FileDiscovery::new(Arc::new(ObservedPicker {
            files: MemoryFileSystem::new()
                .with_file("/w/kept.txt", "kept")
                .with_file("/other/also.txt", "also"),
            listings: Arc::clone(&listings),
        }));
        let scope = AccessScope::new(root(), [WorkspaceRoot::new("/other").unwrap()]);
        let mut budget = budget(6);
        let result = trogonai_harness_workspace::file_index_load::discover_scope_candidates_with_budget(
            &discovery,
            &scope,
            &CancelToken::new(),
            &mut budget,
        )
        .await;
        assert_eq!(
            *listings.lock().unwrap(),
            [std::path::PathBuf::from("/w"), std::path::PathBuf::from("/w")]
        );
        assert_eq!(budget.used(), 4);
        assert!(
            matches!(result, Err(trogonai_harness_workspace::DiscoveryError::Incomplete(_))),
            "the second root cannot reset the first root's allowance: {result:?}"
        );
    });
}

#[test]
fn a_sufficient_shared_picker_budget_preserves_both_roots() {
    block_on(async {
        let discovery = FileDiscovery::new(Arc::new(
            MemoryFileSystem::new()
                .with_file("/w/kept.txt", "kept")
                .with_file("/other/also.txt", "also"),
        ));
        let scope = AccessScope::new(root(), [WorkspaceRoot::new("/other").unwrap()]);
        let mut budget = budget(32);
        let result = trogonai_harness_workspace::file_index_load::discover_scope_candidates_with_budget(
            &discovery,
            &scope,
            &CancelToken::new(),
            &mut budget,
        )
        .await
        .unwrap();
        let paths: Vec<_> = result.iter().map(|entry| entry.path()).collect();
        assert_eq!(paths, ["kept.txt", "/other/also.txt"]);
        assert!(budget.used() >= 4 && budget.used() <= 32);
    });
}

fn wide_files(count: usize) -> MemoryFileSystem {
    let files = MemoryFileSystem::new().with_directory("/w");
    (0..count).fold(files, |files, index| {
        files.with_file(format!("/w/file-{index:05}.txt"), "content")
    })
}

fn load_with_cache(files: MemoryFileSystem) -> (LoadOutcome, Vec<std::path::PathBuf>) {
    block_on(async {
        let discovery = FileDiscovery::new(Arc::new(files.clone()));
        let environment = MapEnvironment::new().with("HOME", "/home");
        let clock = FixedClock::default();
        let mut attempt = IndexCacheAttempt::default();
        let result = load_index(
            &discovery,
            &AccessScope::primary_only(root()),
            &CancelToken::new(),
            Some(IndexLoadCache {
                files: &files,
                environment: &environment,
                clock: &clock,
                attempt: &mut attempt,
            }),
        )
        .await;
        (result.outcome, files.paths())
    })
}

fn assert_failed_without_cache(files: MemoryFileSystem) {
    let (outcome, paths) = load_with_cache(files);
    assert!(
        matches!(&outcome, LoadOutcome::Failed(failure) if failure.stage == LoadStage::Discovery),
        "incomplete inventory must fail at discovery, got {outcome:?}"
    );
    assert!(
        paths.iter().all(|path| !path.starts_with("/home")),
        "failed discovery must not persist a partial cache: {paths:?}"
    );
}

#[test]
fn an_oversized_directory_does_not_become_a_ready_or_persisted_picker_index() {
    assert_failed_without_cache(wide_files(4097));
}

#[test]
fn an_unreadable_child_does_not_become_a_ready_or_persisted_picker_index() {
    assert_failed_without_cache(
        MemoryFileSystem::new()
            .with_file("/w/kept.txt", "kept")
            .with_file("/w/blocked/hidden.txt", "hidden")
            .with_refused("/w/blocked"),
    );
}

#[test]
fn the_runtime_does_not_adopt_an_incomplete_picker_index() {
    block_on(async {
        let mut runtime =
            WorkspaceRuntime::new(root(), WorkspaceAccess::empty(false), Arc::new(wide_files(4097)), true);
        runtime.refresh_file_index().await;
        assert_eq!(runtime.index_state(), IndexState::Failed);
        assert!(runtime.file_completions("file", 8).await.unwrap().is_empty());
    });
}

#[test]
fn a_complete_directory_still_populates_the_picker_and_cache() {
    let (outcome, paths) = load_with_cache(wide_files(4));
    let LoadOutcome::Ready(index) = outcome else {
        panic!("small readable workspace should load: {outcome:?}");
    };
    assert_eq!(index.search("file", 8).len(), 4);
    assert!(
        paths
            .iter()
            .any(|path| path.starts_with("/home/.trogonai-agent/file-index"))
    );
}

#[test]
fn a_denied_additional_root_cannot_be_cached_or_adopted_as_a_complete_index() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_file("/w/kept.txt", "kept")
            .with_file("/other/hidden.txt", "hidden")
            .with_refused("/other");
        let discovery = FileDiscovery::new(Arc::new(files.clone()));
        let scope = AccessScope::new(root(), [WorkspaceRoot::new("/other").unwrap()]);
        let environment = MapEnvironment::new().with("HOME", "/home");
        let clock = FixedClock::default();
        let mut attempt = IndexCacheAttempt::default();
        let result = load_index(
            &discovery,
            &scope,
            &CancelToken::new(),
            Some(IndexLoadCache {
                files: &files,
                environment: &environment,
                clock: &clock,
                attempt: &mut attempt,
            }),
        )
        .await;
        assert!(
            matches!(&result.outcome, LoadOutcome::Failed(failure)
                if matches!(&failure.error, trogonai_harness_workspace::DiscoveryError::Fs(trogonai_harness_host::FsError::PermissionDenied(path))
                    if path == std::path::Path::new("/other"))),
            "a present root with unknown contents cannot yield a complete index: {result:?}, paths={:?}",
            files.paths(),
        );
        assert!(files.paths().iter().all(|path| !path.starts_with("/home")));
    });
}
