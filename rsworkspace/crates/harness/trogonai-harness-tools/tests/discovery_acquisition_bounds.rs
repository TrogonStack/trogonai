#![allow(clippy::unwrap_used)]
//! Registered discovery bounds raw directory work and preserves honest coverage.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::{
    Capabilities, DirectoryBatch, DirectoryCoverage, DirectoryEntryLimit, FileReadLimit, FileSystem, FsError, Host,
    Metadata, NoSecretStore, NoUrlOpener,
};
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher, OutputLimit};
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_types::{ContentHash, FileIdentity, SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

const DIRECTORY_LIMIT: usize = 4096;
const AGGREGATE_LIMIT: usize = 65_536;

#[derive(Clone, Debug)]
struct Acquisition {
    retained: usize,
    lookahead: usize,
    requested: Option<usize>,
}

#[derive(Clone, Debug, Default)]
struct Evidence {
    acquisitions: Vec<Acquisition>,
    refused: usize,
}

impl Evidence {
    fn work(&self) -> usize {
        self.refused
            + self
                .acquisitions
                .iter()
                .map(|read| 1 + read.retained + read.lookahead)
                .sum::<usize>()
    }

    fn max_retained(&self) -> usize {
        self.acquisitions.iter().map(|read| read.retained).max().unwrap_or(0)
    }
}

struct ObservedFiles {
    files: MemoryFileSystem,
    refused_directory: Option<PathBuf>,
    evidence: Arc<Mutex<Evidence>>,
    cancel: trogonai_harness_host::CancelToken,
    cancel_after_acquisition: bool,
}

impl ObservedFiles {
    fn refuses(&self, path: &Path) -> Result<(), FsError> {
        if self.refused_directory.as_deref() == Some(path) {
            self.evidence.lock().unwrap().refused += 1;
            return Err(FsError::PermissionDenied(path.to_path_buf()));
        }
        Ok(())
    }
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

    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        self.files.read_range(path, offset, len).await
    }

    async fn read_range_bounded(&self, path: &Path, offset: u64, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.files.read_range_bounded(path, offset, limit).await
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        self.files.write(path, bytes).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.files.metadata(path).await
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.refuses(path)?;
        // Indexed acquisition avoids benchmarking Memory's eager descendant scan;
        // the caller still eagerly receives every real immediate child.
        let batch = self
            .files
            .read_dir_bounded(path, DirectoryEntryLimit::new(NonZeroUsize::MAX))
            .await?;
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
        self.evidence.lock().unwrap().acquisitions.push(Acquisition {
            retained: batch.entries().len(),
            lookahead: 0,
            requested: None,
        });
        if self.cancel_after_acquisition {
            self.cancel.cancel();
        }
        Ok(batch.into_entries())
    }

    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        self.refuses(path)?;
        let batch = self.files.read_dir_bounded(path, limit).await?;
        self.evidence.lock().unwrap().acquisitions.push(Acquisition {
            retained: batch.entries().len(),
            lookahead: usize::from(batch.coverage() == DirectoryCoverage::Limited),
            requested: Some(limit.get()),
        });
        if self.cancel_after_acquisition {
            self.cancel.cancel();
        }
        Ok(batch)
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

fn repository(files: MemoryFileSystem) -> MemoryFileSystem {
    repository_at(files, "/w")
}

fn repository_at(files: MemoryFileSystem, root: &str) -> MemoryFileSystem {
    files
        .with_file(format!("{root}/.git/HEAD"), "ref: refs/heads/main\n")
        .with_file(
            format!("{root}/.git/config"),
            "[core]\nrepositoryformatversion = 1\n[extensions]\nobjectformat = sha256\n",
        )
        .with_directory(format!("{root}/.git/objects"))
        .with_directory(format!("{root}/.git/refs"))
        .with_bytes(format!("{root}/.git/index"), index(&[]))
}

fn index(paths: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(paths.len()).unwrap().to_be_bytes());
    for path in paths {
        let start = bytes.len();
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&0o100_644_u32.to_be_bytes());
        bytes.extend_from_slice(&[0; 44]);
        bytes.extend_from_slice(&u16::try_from(path.len()).unwrap().to_be_bytes());
        bytes.extend_from_slice(path.as_bytes());
        bytes.push(0);
        while !(bytes.len() - start).is_multiple_of(8) {
            bytes.push(0);
        }
    }
    let digest = ContentHash::of(&bytes);
    bytes.extend_from_slice(digest.as_bytes());
    bytes
}

fn wide(tool: &str) -> MemoryFileSystem {
    let repository_aware = tool != "semantic_search";
    let count = DIRECTORY_LIMIT + usize::from(!repository_aware);
    let files = (0..count).fold(MemoryFileSystem::new().with_directory("/w"), |files, i| {
        files.with_file(
            format!("/w/entry-{i:05}.txt"),
            format!("alpha {}\n", "evidence ".repeat(12)),
        )
    });
    if repository_aware { repository(files) } else { files }
}

fn empty_tree() -> MemoryFileSystem {
    static FILES: OnceLock<MemoryFileSystem> = OnceLock::new();
    FILES
        .get_or_init(|| {
            let mut files = repository(MemoryFileSystem::new());
            for parent in 0..128 {
                for child in 0..256 {
                    files = files.with_directory(format!("/w/group-{parent:03}/empty-{child:03}"));
                }
            }
            files
        })
        .clone()
}

fn arguments(tool: &str, matches: bool) -> Value {
    match tool {
        "semantic_search" => {
            json!({"query":if matches {"alpha"} else {"ABSENT_NEEDLE"}, "path":"."})
        }
        _ => unreachable!(),
    }
}

fn dispatch(
    tool: &str,
    args: Value,
    files: MemoryFileSystem,
    refused_directory: Option<&str>,
    limit: OutputLimit,
) -> (DispatchOutcome, Evidence) {
    dispatch_observed(tool, args, files, refused_directory, limit, false)
}

fn dispatch_observed(
    tool: &str,
    args: Value,
    files: MemoryFileSystem,
    refused_directory: Option<&str>,
    limit: OutputLimit,
    cancel_after_acquisition: bool,
) -> (DispatchOutcome, Evidence) {
    let evidence = Arc::new(Mutex::new(Evidence::default()));
    let cancel = trogonai_harness_host::CancelToken::new();
    let observed = Arc::new(ObservedFiles {
        files: files.clone(),
        refused_directory: refused_directory.map(PathBuf::from),
        evidence: Arc::clone(&evidence),
        cancel: cancel.clone(),
        cancel_after_acquisition,
    });
    let host = Host::builder(
        Capabilities::SANDBOXED,
        Arc::new(FixedClock::new()),
        observed,
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_directories(Arc::new(files))
    .build();
    let context = ToolContext {
        host,
        cancel,
        trace_parent: None,
        session_id: SessionId::new("discovery-bounds-session").unwrap(),
        call_id: ToolCallId::new("discovery-bounds-call").unwrap(),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let call = ToolCall::local(context.call_id.clone(), ToolName::new(tool).unwrap(), args.to_string());
    let dispatcher = Dispatcher::new(builtin_registry("/managed/skills"), Arc::new(AllowAll)).with_limit(limit);
    let specs = dispatcher.advertised(&context.host, context.mode);
    let advertised = specs.iter().find(|spec| spec.name == call.name).unwrap();
    assert_eq!(advertised.input_schema["properties"]["path"]["type"], "string");
    let result = block_on(dispatcher.dispatch(&call, &context));
    let seen = evidence.lock().unwrap().clone();
    (result, seen)
}

fn assert_notice(result: &DispatchOutcome, reason: &str) {
    assert!(result.is_success(), "{}", result.content);
    let heading = result.content.lines().next().unwrap_or_default();
    assert!(
        heading.contains("discovery") && heading.contains("incomplete") && heading.contains(reason),
        "missing leading discovery {reason} coverage: {}",
        result.content
    );
}

fn assert_bound(evidence: &Evidence) {
    assert!(
        evidence.max_retained() <= DIRECTORY_LIMIT,
        "retained {} immediate children; per-directory ceiling is {DIRECTORY_LIMIT}",
        evidence.max_retained()
    );
    assert!(
        evidence.work() <= AGGREGATE_LIMIT,
        "performed {} acquisition work units; aggregate ceiling is {AGGREGATE_LIMIT}",
        evidence.work()
    );
    assert!(evidence.acquisitions.iter().all(|read| read.requested.is_some()));
}

macro_rules! wide_case {
    ($name:ident, $tool:literal) => {
        #[test]
        fn $name() {
            let (result, seen) = dispatch(
                $tool,
                arguments($tool, false),
                wide($tool),
                None,
                OutputLimit::DEFAULT,
            );
            assert!(result.is_success(), "{}", result.content);
            assert_bound(&seen);
            assert_notice(&result, "per-directory");
        }
    };
}
wide_case!(semantic_fallback_bounds_a_wide_directory, "semantic_search");

macro_rules! aggregate_case {
    ($name:ident, $tool:literal) => {
        #[test]
        fn $name() {
            let (result, seen) = dispatch(
                $tool,
                arguments($tool, false),
                empty_tree(),
                None,
                OutputLimit::DEFAULT,
            );
            assert!(result.is_success(), "{}", result.content);
            assert_eq!(seen.max_retained(), 256);
            assert_bound(&seen);
            assert_notice(&result, "aggregate");
        }
    };
}
aggregate_case!(
    semantic_fallback_bounds_aggregate_empty_directory_work,
    "semantic_search"
);

macro_rules! clamp_case {
    ($name:ident, $tool:literal) => {
        #[test]
        fn $name() {
            let limit = OutputLimit {
                max_bytes: OutputLimit::MIN_CONFIGURED_BYTES,
            };
            let (result, _) = dispatch($tool, arguments($tool, true), wide($tool), None, limit);
            assert!(result.is_success(), "{}", result.content);
            assert!(result.memory.was_truncated());
            assert!(result.content.len() <= limit.max_bytes);
            assert_notice(&result, "per-directory");
        }
    };
}
clamp_case!(semantic_acquisition_coverage_precedes_clamped_hits, "semantic_search");

macro_rules! refused_root_case {
    ($name:ident, $tool:literal) => {
        #[test]
        fn $name() {
            let files = repository(MemoryFileSystem::new().with_file("/w/hidden.txt", "alpha hidden"));
            assert!(block_on(files.metadata(Path::new("/w"))).unwrap().is_dir);
            let (result, seen) = dispatch(
                $tool,
                arguments($tool, false),
                files,
                Some("/w"),
                OutputLimit::DEFAULT,
            );
            assert_eq!(seen.refused, 1);
            assert_eq!(result.status, ToolStatus::Error, "{}", result.content);
            assert!(result.content.contains("AccessDenied"), "{}", result.content);
            assert!(!result.content.contains("no matches"));
            assert!(!result.content.contains("no results"));
        }
    };
}
refused_root_case!(
    semantic_root_read_refusal_is_not_complete_empty_discovery,
    "semantic_search"
);

macro_rules! partial_case {
    ($name:ident, $tool:literal) => {
        #[test]
        fn $name() {
            let files = repository(
                MemoryFileSystem::new()
                    .with_file("/w/visible.txt", "alpha visible")
                    .with_file("/w/locked/secret.txt", "alpha HIDDEN_SECRET"),
            );
            let (result, seen) = dispatch(
                $tool,
                arguments($tool, true),
                files,
                Some("/w/locked"),
                OutputLimit::DEFAULT,
            );
            assert_eq!(seen.refused, 1);
            assert_notice(&result, "could not be read");
            assert!(result.content.contains("visible.txt"), "{}", result.content);
            assert!(!result.content.contains("HIDDEN_SECRET"));
            assert!(!result.content.contains("secret.txt"));
        }
    };
}
partial_case!(
    semantic_keeps_hits_with_unreadable_directory_coverage,
    "semantic_search"
);

#[test]
fn complete_semantic_fallback_preserves_its_plain_ignore_policy() {
    let files = repository(
        MemoryFileSystem::new()
            .with_file("/w/.gitignore", "*.tmp\n")
            .with_file("/w/drop.tmp", "alpha evidence"),
    );
    let (result, _) = dispatch(
        "semantic_search",
        arguments("semantic_search", true),
        files,
        None,
        OutputLimit::DEFAULT,
    );
    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.contains("drop.tmp"));
    assert!(!result.content.contains("incomplete"));
}

macro_rules! cancellation_case {
    ($name:ident, $tool:literal, $status:expr, $diagnosis:literal) => {
        #[test]
        fn $name() {
            let files = repository(MemoryFileSystem::new().with_file("/w/sub/hit.txt", "alpha evidence"));
            let (result, seen) = dispatch_observed(
                $tool,
                arguments($tool, true),
                files,
                None,
                OutputLimit::DEFAULT,
                true,
            );
            assert_eq!(result.status, $status, "{}", result.content);
            assert!(result.content.contains($diagnosis), "{}", result.content);
            assert_eq!(seen.acquisitions.len(), 1);
            assert!(!result.content.contains("hit.txt"));
        }
    };
}
cancellation_case!(
    semantic_cooperates_with_context_cancellation_after_acquisition,
    "semantic_search",
    ToolStatus::Error,
    "Cancelled"
);

fn long_root_repository() -> (String, MemoryFileSystem) {
    let root_len = (trogonai_harness_workspace::MAX_PATH_BYTES - 32).min(980);
    let root = format!(
        "/w/{}{}x",
        "segment/".repeat((root_len - 4) / 8),
        "x".repeat((root_len - 4) % 8)
    );
    assert_eq!(root.len(), root_len);
    assert!(root.len() + "/.git/index".len() < trogonai_harness_workspace::MAX_PATH_BYTES);
    let overlong = format!("{}x", "d/".repeat(1024));
    assert_eq!(overlong.len(), 2049);
    let files = repository_at(MemoryFileSystem::new(), &root)
        .with_bytes(format!("{root}/.git/index"), index(&[&overlong]))
        .with_file(format!("{root}/visible.txt"), "alpha evidence");
    (root, files)
}

#[test]
fn semantic_long_root_resource_failure_control_keeps_plain_discovery_healthy() {
    let (root, files) = long_root_repository();
    let limit = OutputLimit {
        max_bytes: OutputLimit::MIN_CONFIGURED_BYTES,
    };
    let (result, _) = dispatch(
        "semantic_search",
        json!({"query":"alpha", "path":root}),
        files,
        None,
        limit,
    );
    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.starts_with("[search] 1 results for: alpha\n"));
    assert!(!result.content.contains("incomplete"));
    assert!(result.memory.was_truncated());
    assert!(result.content.len() <= limit.max_bytes);
}
