#![allow(clippy::panic, clippy::unwrap_used)]
//! Registered keyword search bounds acquisition and observes cancellation.

use std::future::{Future, pending};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{PermissionAction, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::{
    CancelToken, Capabilities, DirectoryBatch, DirectoryEntryLimit, FileReadLimit, FileSystem, FsError, Host, Metadata,
    NoSecretStore, NoUrlOpener,
};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet, RuleGate};
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher};
use trogonai_harness_tools::builtin_registry;
use trogonai_harness_types::{FileIdentity, SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};
use trogonai_harness_workspace::PathResolver;

const TARGET: &str = "/w/note.txt";
const FILE_CAP: usize = 100 * 1024;

#[derive(Clone, Copy, Default)]
enum ReadBehavior {
    #[default]
    Normal,
    CancelAfterRead,
    Pending,
    Unsupported,
}

#[derive(Clone, Debug, Default)]
struct Evidence {
    eager_bytes: usize,
    bounded_reads: Vec<(usize, usize)>,
    started_reads: usize,
}

struct ObservedFiles {
    files: MemoryFileSystem,
    evidence: Arc<Mutex<Evidence>>,
    cancel: CancelToken,
    behavior: ReadBehavior,
}

impl ObservedFiles {
    async fn before_read(&self) {
        self.evidence.lock().unwrap().started_reads += 1;
        if matches!(self.behavior, ReadBehavior::Pending) {
            pending::<()>().await;
        }
    }

    fn after_read(&self) {
        if matches!(self.behavior, ReadBehavior::CancelAfterRead) {
            self.cancel.cancel();
        }
    }
}

#[async_trait]
impl FileSystem for ObservedFiles {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.before_read().await;
        let bytes = self.files.read(path).await?;
        self.evidence.lock().unwrap().eager_bytes += bytes.len();
        self.after_read();
        Ok(bytes)
    }

    async fn read_prefix_bounded(&self, path: &Path, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.before_read().await;
        if matches!(self.behavior, ReadBehavior::Unsupported) {
            return Err(FsError::Unsupported);
        }
        let bytes = self.files.read_prefix_bounded(path, limit).await?;
        self.evidence
            .lock()
            .unwrap()
            .bounded_reads
            .push((limit.get(), bytes.len()));
        self.after_read();
        Ok(bytes)
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        self.files.write(path, bytes).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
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

struct Rig {
    dispatcher: Dispatcher,
    context: ToolContext,
    evidence: Arc<Mutex<Evidence>>,
}

impl Rig {
    fn new(bytes: Vec<u8>, behavior: ReadBehavior, denied: bool) -> Self {
        let evidence = Arc::new(Mutex::new(Evidence::default()));
        let cancel = CancelToken::new();
        let files: Arc<dyn FileSystem> = Arc::new(ObservedFiles {
            files: MemoryFileSystem::new().with_bytes(TARGET, bytes),
            evidence: Arc::clone(&evidence),
            cancel: cancel.clone(),
            behavior,
        });
        let host = Host::builder(
            Capabilities::SANDBOXED,
            Arc::new(FixedClock::new()),
            Arc::clone(&files),
            Arc::new(OfflineTransport),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .build();
        let mut rules = vec![
            PermissionRule::new("semantic_search", "*", PermissionAction::Deny),
            PermissionRule::new("semantic_search", "/w", PermissionAction::Allow),
            PermissionRule::new("semantic_search", "/w/**", PermissionAction::Allow),
        ];
        if denied {
            rules.push(PermissionRule::new("semantic_search", TARGET, PermissionAction::Deny));
        }
        let rules = PermissionRuleSet::new(rules);
        let gate = RuleGate::new(rules).with_resolver(Arc::new(WorkspaceTargets::new(PathResolver::new(files))));
        let dispatcher = Dispatcher::new(builtin_registry("/managed/skills"), Arc::new(gate));
        let context = ToolContext {
            host,
            cancel,
            trace_parent: None,
            session_id: SessionId::new("semantic-content-session").unwrap(),
            call_id: ToolCallId::new("semantic-content-call").unwrap(),
            mode: PermissionMode::Ask,
            workspace_roots: vec![PathBuf::from("/w")],
            home: None,
            tool_result_store: None,
        };
        Self {
            dispatcher,
            context,
            evidence,
        }
    }

    fn call(&self, path: &str) -> ToolCall {
        let name = ToolName::new("semantic_search").unwrap();
        ToolCall::local(
            self.context.call_id.clone(),
            name,
            serde_json::json!({"query":"alpha", "path":path}).to_string(),
        )
    }

    fn search(&self, path: &str) -> DispatchOutcome {
        let call = self.call(path);
        assert!(
            self.dispatcher
                .advertised(&self.context.host, self.context.mode)
                .iter()
                .any(|spec| spec.name == call.name)
        );
        block_on(self.dispatcher.dispatch(&call, &self.context))
    }

    fn bounded(&self, returned: usize) {
        let evidence = self.evidence.lock().unwrap();
        assert_eq!(
            evidence.eager_bytes, 0,
            "legacy prefix acquired the full file: {evidence:?}"
        );
        assert_eq!(evidence.bounded_reads, [(FILE_CAP + 1, returned)]);
    }
}

#[test]
fn explicit_oversized_file_never_acquires_its_unscored_tail() {
    let rig = Rig::new(vec![b'a'; FILE_CAP * 32], ReadBehavior::Normal, false);
    let result = rig.search("note.txt");
    assert!(result.is_success(), "{}", result.content);
    assert!(
        result
            .content
            .contains("1 file(s) exceeded the 102400-byte search limit")
    );
    rig.bounded(FILE_CAP + 1);
}

#[test]
fn directory_candidate_never_acquires_its_unscored_tail() {
    let rig = Rig::new(vec![b'a'; FILE_CAP * 32], ReadBehavior::Normal, false);
    let result = rig.search(".");
    assert!(result.is_success(), "{}", result.content);
    assert!(
        result
            .content
            .contains("1 file(s) exceeded the 102400-byte search limit")
    );
    rig.bounded(FILE_CAP + 1);
}

#[test]
fn healthy_boundary_file_keeps_its_score() {
    let mut bytes = b"alpha visible\n".to_vec();
    bytes.resize(FILE_CAP, b'x');
    let rig = Rig::new(bytes, ReadBehavior::Normal, false);
    let result = rig.search("note.txt");
    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.contains("note.txt:1: alpha visible"));
    assert!(!result.content.contains("incomplete"));
}

#[test]
fn binary_and_negative_controls_keep_their_existing_policy() {
    for bytes in [b"alpha\0hidden".to_vec(), b"nothing matches".to_vec()] {
        let rig = Rig::new(bytes, ReadBehavior::Normal, false);
        let result = rig.search(".");
        assert!(result.is_success(), "{}", result.content);
        assert_eq!(result.content, "[search] no results for: alpha\n");
    }
}

#[test]
fn cancellation_after_explicit_read_cannot_publish_a_score() {
    let rig = Rig::new(b"alpha hidden".to_vec(), ReadBehavior::CancelAfterRead, false);
    let result = rig.search("note.txt");
    assert_eq!(result.status, ToolStatus::Cancelled, "{}", result.content);
    assert!(!result.content.contains("alpha hidden"));
}

#[test]
fn cancellation_after_directory_read_is_not_an_unreadable_file_notice() {
    let rig = Rig::new(b"alpha hidden".to_vec(), ReadBehavior::CancelAfterRead, false);
    let result = rig.search(".");
    assert_eq!(result.status, ToolStatus::Cancelled, "{}", result.content);
    assert!(!result.content.contains("could not be read"));
}

#[test]
fn pending_content_read_is_released_by_the_call_token() {
    let rig = Rig::new(b"alpha hidden".to_vec(), ReadBehavior::Pending, false);
    let call = rig.call("note.txt");
    let mut running = pin!(rig.dispatcher.dispatch(&call, &rig.context));
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    assert!(running.as_mut().poll(&mut context).is_pending());
    assert_eq!(rig.evidence.lock().unwrap().started_reads, 1);
    rig.context.cancel.cancel();
    match running.as_mut().poll(&mut context) {
        Poll::Ready(result) => assert_eq!(result.status, ToolStatus::Cancelled),
        Poll::Pending => panic!("the pending content acquisition ignored cancellation"),
    }
}

#[test]
fn unsupported_bounded_host_cannot_fall_back_to_eager_read() {
    let rig = Rig::new(b"alpha hidden".to_vec(), ReadBehavior::Unsupported, false);
    let result = rig.search("note.txt");
    assert_eq!(result.status, ToolStatus::Error, "{}", result.content);
    assert_eq!(rig.evidence.lock().unwrap().eager_bytes, 0);
}

#[test]
fn denied_rule_prevents_content_acquisition() {
    let rig = Rig::new(b"alpha private".to_vec(), ReadBehavior::Normal, true);
    let result = block_on(rig.dispatcher.dispatch(&rig.call("note.txt"), &rig.context));
    assert_eq!(result.status, ToolStatus::Denied, "{}", result.content);
    assert_eq!(rig.evidence.lock().unwrap().started_reads, 0);
}
