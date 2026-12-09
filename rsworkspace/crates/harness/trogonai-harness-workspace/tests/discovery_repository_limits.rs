#![allow(clippy::unwrap_used)]
//! Repository discovery must reject exhausted metadata and decoded-index budgets.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{DirectoryBatch, DirectoryEntryLimit, FileReadLimit, FileSystem, FsError, Metadata};
use trogonai_harness_types::FileIdentity;
use trogonai_harness_workspace::{DiscoveryOptions, FileDiscovery, Source, WorkspaceRoot};

const ROOT: &str = "/w";
const INCLUDED: &str = "/w/.git/extra";
const METADATA_ATTEMPTS: usize = 65_536;
const CONFIG_DIRECTORY: &str = "/w/.git/configs";

fn index(paths: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(paths.len()).unwrap().to_be_bytes());
    for path in paths {
        let start = bytes.len();
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&0o100_644_u32.to_be_bytes());
        bytes.extend_from_slice(&[0; 32]);
        bytes.extend_from_slice(&u16::try_from(path.len().min(0xfff)).unwrap().to_be_bytes());
        bytes.extend_from_slice(path.as_bytes());
        bytes.push(0);
        while !(bytes.len() - start).is_multiple_of(8) {
            bytes.push(0);
        }
    }
    bytes.extend_from_slice(&[0xab; 20]);
    bytes
}

fn repository(paths: &[&str]) -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_directory("/w/.git/objects")
        .with_directory("/w/.git/refs")
        .with_bytes("/w/.git/index", index(paths))
        .with_file("/w/.gitignore", "keep.txt\n")
        .with_file("/w/keep.txt", "tracked despite the ignore rule\n")
}

struct ObservedFiles {
    files: MemoryFileSystem,
    included_metadata: Arc<AtomicUsize>,
}

#[async_trait]
impl FileSystem for ObservedFiles {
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
        if path.starts_with(CONFIG_DIRECTORY) {
            self.included_metadata.fetch_add(1, Ordering::SeqCst);
        }
        self.files.metadata(path).await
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

#[test]
fn an_index_path_above_the_decoded_path_ceiling_refuses_the_whole_discovery() {
    let oversized = "q".repeat(2049);
    let files = repository(&["keep.txt", &oversized]);
    let result = block_on(FileDiscovery::new(Arc::new(files)).files(
        &WorkspaceRoot::new(ROOT).unwrap(),
        &DiscoveryOptions::new(),
        &trogonai_harness_host::CancelToken::new(),
    ));
    assert!(
        result.is_err(),
        "an oversized tracked path must not become a complete tracked view: {result:?}"
    );
}

#[test]
fn configuration_include_fanout_is_refused_before_the_metadata_attempt_ceiling() {
    let mut config = String::from("[include]\n");
    let mut files = repository(&["keep.txt"]);
    for parent in 0..256 {
        config.push_str(&format!("path = configs/parent-{parent}.inc\n"));
        let mut included = String::from("[include]\n");
        for child in 0..256 {
            let name = format!("parent-{parent}-child-{child}.inc");
            included.push_str(&format!("path = {name}\n"));
            files = files.with_file(Path::new(CONFIG_DIRECTORY).join(name), "");
        }
        assert!(included.len() < 1024 * 1024);
        files = files.with_file(
            Path::new(CONFIG_DIRECTORY).join(format!("parent-{parent}.inc")),
            included,
        );
    }
    assert!(config.len() < 1024 * 1024);
    files = files.with_file("/w/.git/config", config);
    let observed = Arc::new(AtomicUsize::new(0));
    let result = block_on(
        FileDiscovery::new(Arc::new(ObservedFiles {
            files,
            included_metadata: Arc::clone(&observed),
        }))
        .files(
            &WorkspaceRoot::new(ROOT).unwrap(),
            &DiscoveryOptions::new(),
            &trogonai_harness_host::CancelToken::new(),
        ),
    );
    let attempts = observed.load(Ordering::SeqCst);
    assert!(
        result.is_err(),
        "metadata fanout completed after {attempts} include metadata probes: {result:?}"
    );
    assert!(attempts <= METADATA_ATTEMPTS, "observed {attempts} include probes");
}

#[test]
fn a_healthy_repository_retains_tracked_ignore_overrides_and_optional_missing_metadata() {
    let files = repository(&["keep.txt"])
        .with_file("/w/.git/config", "[include]\npath = extra\npath = absent\n")
        .with_file(INCLUDED, "[core]\nignorecase = false\n");
    let result = block_on(FileDiscovery::new(Arc::new(files)).files(
        &WorkspaceRoot::new(ROOT).unwrap(),
        &DiscoveryOptions::new(),
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    assert_eq!(result.source, Source::Repository);
    assert_eq!(
        result.paths.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
        ["keep.txt"]
    );
    assert!(!result.incomplete());
}

#[test]
fn an_index_path_at_the_decoded_path_ceiling_preserves_the_complete_view() {
    let exact = "q".repeat(2048);
    let result = block_on(FileDiscovery::new(Arc::new(repository(&["keep.txt", &exact]))).files(
        &WorkspaceRoot::new(ROOT).unwrap(),
        &DiscoveryOptions::new(),
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    assert_eq!(result.source, Source::Repository);
    assert_eq!(
        result.paths.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
        ["keep.txt"]
    );
    assert!(!result.incomplete());
}

#[test]
fn a_long_admitted_workspace_prefix_does_not_become_a_decoded_index_name() {
    let root = format!("/{}", "r".repeat(trogonai_harness_workspace::MAX_PATH_BYTES - 100));
    let files = MemoryFileSystem::new()
        .with_file(Path::new(&root).join(".git/HEAD"), "ref: refs/heads/main\n")
        .with_directory(Path::new(&root).join(".git/objects"))
        .with_directory(Path::new(&root).join(".git/refs"))
        .with_bytes(Path::new(&root).join(".git/index"), index(&["keep.txt"]))
        .with_file(Path::new(&root).join("keep.txt"), "kept");
    let result = block_on(FileDiscovery::new(Arc::new(files)).files(
        &WorkspaceRoot::new(&root).unwrap(),
        &DiscoveryOptions::new(),
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    assert_eq!(result.source, Source::Repository);
    assert_eq!(
        result.paths.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
        ["keep.txt"]
    );
    assert!(!result.incomplete());
}

#[test]
fn a_present_repository_without_its_required_head_reports_unknown_coverage() {
    let files = MemoryFileSystem::new()
        .with_directory("/w/.git/objects")
        .with_directory("/w/.git/refs")
        .with_file("/w/keep.txt", "kept");
    let result = block_on(FileDiscovery::new(Arc::new(files)).files(
        &WorkspaceRoot::new(ROOT).unwrap(),
        &DiscoveryOptions::new(),
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    assert_eq!(result.source, Source::Recursive);
    assert_eq!(
        result.paths.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
        ["keep.txt"]
    );
    assert!(
        result
            .coverage
            .count(trogonai_harness_workspace::DiscoveryGap::RepositoryMetadataUnavailable)
            > 0,
        "missing required HEAD must not become complete: {result:?}"
    );
    assert!(result.incomplete());
}
