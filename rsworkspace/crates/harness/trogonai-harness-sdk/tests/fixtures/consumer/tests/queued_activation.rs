//! Native SDK queued activation through the existing bounded session host.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::task::noop_waker_ref;
use trogonai::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest,
    StreamEvent, StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai::{
    ClaimRequest, Clock, HandoffError, HostCapabilities, HostProfile, LocalHostFactory,
    QueuedClaimSource, QueuedSessionHost, SchedulerBounds, WorkerBinding,
};
use trogonai::{
    Error, ModelId, Prompt, RequestId, Session, SessionEvent, SessionId, StopReason, System,
    TurnPresentationOutcome,
};
use trogonai_harness_agent::portable_journal::InputDisposition;
use trogonai_harness_host::handoff::{RecoveryLimit, Settlement, WorkerId};
use trogonai_harness_host::journal::{JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::{
    DirectoryBatch, DirectoryEntryLimit, FileReadLimit, FileSystem, FsError, Metadata,
};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_sdk_external_consumer_acceptance::typed_prompt;
use trogonai_harness_types::{FileIdentity, UnixMillis};

#[path = "support/queued_activation_directories.rs"]
mod native_directories;
#[path = "support/queued_canonical_files.rs"]
mod native_files;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Tracer};
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::durable_state::{DecodeLimits, DurableSessionPreferences};
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{Options, SessionLockError};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::native_embed::NativeEmbedSessionStore;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
use trogonai_harness_session::writable::SessionResumeError;

const FIRST: &str = "Read proof.txt once and retain the completed conversation.";
const SECOND: &str = "Use the retained conversation without reading the workspace again.";
const SENTINEL: &str = "canonical-native-writer-exclusion-proof";
const FIRST_FINAL: &str = "first-canonical-answer";
const SECOND_FINAL: &str = "continued-after-native-owner-release";
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "trogonai-sdk-queued-activation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        private_directory(&root);
        private_directory(&root.join("workspace"));
        private_directory(&root.join("state"));
        private_directory(&root.join("journal"));
        std::fs::write(
            root.join("workspace/uncertain.txt"),
            "actual uncertain read boundary",
        )
        .unwrap();
        std::fs::write(root.join("workspace/proof.txt"), SENTINEL).unwrap();
        Self(root)
    }
    fn workspace(&self) -> PathBuf {
        self.0.join("workspace")
    }
    fn state(&self) -> PathBuf {
        self.0.join("state")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("retained queued-activation fixture: {}", self.0.display());
        } else {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn private_directory(path: &Path) {
    std::fs::create_dir(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn bounded<F: Future>(future: F) -> F::Output {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut future = Box::pin(future);
    loop {
        if let Poll::Ready(value) = future
            .as_mut()
            .poll(&mut Context::from_waker(noop_waker_ref()))
        {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "existing10second operation bound"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Debug, PartialEq, Eq)]
struct NodeWitness {
    directory: bool,
    bytes: Vec<u8>,
    readonly: bool,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u32, u32, u32, u64, u64, u64, i64, i64, i64, i64),
}

fn witness(root: &Path) -> BTreeMap<PathBuf, NodeWitness> {
    fn walk(root: &Path, path: &Path, total: &mut usize, out: &mut BTreeMap<PathBuf, NodeWitness>) {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        assert!(!metadata.file_type().is_symlink());
        assert!(metadata.is_dir() || metadata.is_file());
        let bytes = if metadata.is_file() {
            assert!(metadata.len() <= 16 * 1024 * 1024);
            *total = total
                .checked_add(usize::try_from(metadata.len()).unwrap())
                .unwrap();
            assert!(*total <= 32 * 1024 * 1024, "existing total capture bound");
            std::fs::read(path).unwrap()
        } else {
            Vec::new()
        };
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (
                metadata.mode(),
                metadata.uid(),
                metadata.gid(),
                metadata.dev(),
                metadata.ino(),
                metadata.nlink(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        out.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            NodeWitness {
                directory: metadata.is_dir(),
                bytes,
                readonly: metadata.permissions().readonly(),
                modified: metadata.modified().unwrap(),
                #[cfg(unix)]
                identity,
            },
        );
        if metadata.is_dir() {
            for child in std::fs::read_dir(path).unwrap() {
                walk(root, &child.unwrap().path(), total, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut 0, &mut out);
    out
}

#[derive(Clone, Copy)]
enum Mode {
    Create,
    Blocked,
    Continue,
}

struct Provider {
    mode: Mode,
    calls: AtomicUsize,
    models: AtomicUsize,
    original: Arc<Mutex<Option<Vec<Message>>>>,
}
impl Provider {
    fn new(mode: Mode, original: Arc<Mutex<Option<Vec<Message>>>>) -> Arc<Self> {
        Arc::new(Self {
            mode,
            calls: AtomicUsize::new(0),
            models: AtomicUsize::new(0),
            original,
        })
    }
}

fn text(value: &str) -> EventStream {
    Box::pin(futures_util::stream::iter([
        Ok(StreamEvent::Content(value.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(value.to_owned()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]))
}

#[async_trait]
impl StreamProvider for Provider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        if matches!(self.mode, Mode::Blocked) {
            return Err(ProviderError::BadRequest(
                "provider invoked while native writer held".to_owned(),
            ));
        }
        assert_eq!(request.model.as_str(), "gpt-4");
        assert!(
            request
                .tools
                .iter()
                .any(|tool| tool.name.as_str() == "read_file")
        );
        assert!(
            !request
                .tools
                .iter()
                .any(|tool| matches!(tool.name.as_str(), "write_file" | "edit_file" | "shell"))
        );
        let messages: Vec<_> = request
            .messages
            .iter()
            .filter(|message| {
                matches!(
                    message,
                    Message::User { .. } | Message::Assistant { .. } | Message::ToolResult { .. }
                )
            })
            .collect();
        match (self.mode, index) {
            (Mode::Create, 0) => {
                assert_eq!(messages.len(), 1);
                assert!(
                    matches!(messages[0], Message::User { content, images } if typed_prompt(content) == FIRST && images.is_empty())
                );
                let call = ToolCall::local(
                    ToolCallId::new("canonical-read").unwrap(),
                    ToolName::new("read_file").unwrap(),
                    r#"{"path":"proof.txt"}"#.to_owned(),
                );
                Ok(Box::pin(futures_util::stream::iter([
                    Ok(StreamEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }),
                    Ok(StreamEvent::ToolArguments {
                        id: call.id.clone(),
                        chunk: call.arguments_json.clone(),
                    }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ])))
            }
            (Mode::Create, 1) => {
                assert_eq!(messages.len(), 3);
                assert!(
                    matches!(messages[2], Message::ToolResult { tool_call_id, tool_name, content, status: ToolStatus::Success, .. }
                    if tool_call_id.as_str() == "canonical-read" && tool_name.as_str() == "read_file" && content.contains(SENTINEL))
                );
                *self.original.lock().unwrap() =
                    Some(messages.iter().map(|message| (**message).clone()).collect());
                Ok(text(FIRST_FINAL))
            }
            (Mode::Continue, 0) => {
                assert_eq!(messages.len(), 6);
                let original = self.original.lock().unwrap();
                let expected = original.as_ref().unwrap();
                assert_eq!(messages[..3], expected.iter().collect::<Vec<_>>());
                assert_eq!(messages[4], &Message::User {
                    content: "Session file evidence from previous tool execution. Re-read stale paths before relying on exact contents:\n- action=read status=success path=proof.txt model_view=full tool=read_file".to_owned(), images: Vec::new(),
                });
                assert!(
                    matches!(messages[3], Message::Assistant { content: Some(content), tool_calls, .. } if content == FIRST_FINAL && tool_calls.is_empty())
                );
                assert!(
                    matches!(messages[5], Message::User { content, images } if typed_prompt(content) == SECOND && images.is_empty())
                );
                Ok(text(SECOND_FINAL))
            }
            _ => panic!("unexpected duplicate provider work"),
        }
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.models.fetch_add(1, Ordering::SeqCst);
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

fn system(
    fixture: &Fixture,
    provider: Arc<dyn StreamProvider>,
    clock: Arc<dyn Clock>,
    files: Arc<CaptureFiles>,
) -> System {
    let factory = Rc::new(NativeFactory {
        workspace: fixture.workspace(),
        state: fixture.state(),
        clock,
        files,
    });
    System::builder()
        .host(HostProfile::canonical_read_only(fixture.workspace(), factory).unwrap())
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider)
        .build()
        .unwrap()
}

fn complete(
    session: &Session,
    id: &str,
    prompt: &str,
    expected: &str,
) -> Vec<trogonai::EventEnvelope> {
    let mut run =
        bounded(session.start(Prompt::identified(RequestId::new(id).unwrap(), prompt))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut events = Vec::new();
    while let Some(event) = bounded(run.next()) {
        assert!(events.len() < 512 && Instant::now() < deadline);
        events.push(event.unwrap());
    }
    let outcome = bounded(run.finish()).unwrap();
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, expected);
    events
}

#[derive(Debug)]
struct Settings;
#[async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("gpt-4").unwrap())
    }
}

fn native(fixture: &Fixture) -> NativeEmbedSessionStore {
    let root = SessionsRoot::over(
        PrivateStore::new(
            trogonai_harness_host_native::private_state::open_private_dir(&fixture.state())
                .unwrap(),
        ),
        fixture.state(),
        OpenMode::Writable,
    );
    NativeEmbedSessionStore::new(
        SessionStore::new(
            root,
            WorkspaceRoot::new(fixture.workspace().to_str().unwrap()).unwrap(),
            Arc::new(Settings),
        ),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
        Arc::new(Tracer::disabled()),
    )
}

struct CaptureRead<'a>(&'a AtomicUsize);
impl Drop for CaptureRead<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct CaptureFiles {
    inner: native_files::ReadOnlyFiles,
    target: PathBuf,
    enabled: AtomicBool,
    entered: AtomicUsize,
    active: AtomicUsize,
}
impl CaptureFiles {
    fn new(workspace: PathBuf) -> Self {
        Self {
            inner: native_files::ReadOnlyFiles::new(workspace.clone()),
            target: workspace.join("uncertain.txt"),
            enabled: AtomicBool::new(false),
            entered: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
        }
    }
    async fn after_read(&self, path: &Path, bytes: Vec<u8>) -> Vec<u8> {
        if self.enabled.load(Ordering::SeqCst) && path == self.target {
            assert_eq!(self.entered.fetch_add(1, Ordering::SeqCst), 0);
            assert_eq!(self.active.fetch_add(1, Ordering::SeqCst), 0);
            let _read = CaptureRead(&self.active);
            std::future::pending::<()>().await;
        }
        bytes
    }
}
#[async_trait]
impl FileSystem for CaptureFiles {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        Ok(self.after_read(path, self.inner.read(path).await?).await)
    }
    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        Ok(self
            .after_read(path, self.inner.read_prefix(path, limit).await?)
            .await)
    }
    async fn read_prefix_bounded(
        &self,
        path: &Path,
        limit: FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        Ok(self
            .after_read(path, self.inner.read_prefix_bounded(path, limit).await?)
            .await)
    }
    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        Ok(self
            .after_read(path, self.inner.read_range(path, offset, len).await?)
            .await)
    }
    async fn read_range_bounded(
        &self,
        path: &Path,
        offset: u64,
        limit: FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        Ok(self
            .after_read(
                path,
                self.inner.read_range_bounded(path, offset, limit).await?,
            )
            .await)
    }
    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(path).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(path).await
    }
    async fn read_dir_bounded(
        &self,
        path: &Path,
        limit: DirectoryEntryLimit,
    ) -> Result<DirectoryBatch, FsError> {
        self.inner.read_dir_bounded(path, limit).await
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
    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        self.inner.write(path, bytes).await
    }
    async fn append(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        self.inner.append(path, bytes).await
    }
    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove(path).await
    }
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove_dir(path).await
    }
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.inner.create_dir_all(path).await
    }
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.inner.rename(from, to).await
    }
    async fn copy_permissions(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.inner.copy_permissions(from, to).await
    }
}

struct NativeFactory {
    workspace: PathBuf,
    state: PathBuf,
    clock: Arc<dyn Clock>,
    files: Arc<CaptureFiles>,
}
impl LocalHostFactory for NativeFactory {
    fn register_file_tools(
        &self,
        tools: &mut trogonai_harness_tooling::Registry,
        workspace: &Path,
        directories: Option<Arc<dyn trogonai_harness_host::DirectoryTree>>,
        files: Arc<dyn trogonai_harness_host::FileSystem>,
        clock: Arc<dyn Clock>,
        tracer: Arc<trogonai_harness_host::Tracer>,
    ) -> Result<(), Error> {
        // The native host's components, reading through this host's own
        // directory tree, so a held read is held where the test looks.
        trogonai_native::register_file_tools(tools, workspace, directories, files, clock, tracer)
    }
    fn canonical_sessions(&self) -> Result<Option<trogonai::CanonicalSessions>, Error> {
        let directory = trogonai_harness_host_native::private_state::open_private_dir(&self.state)
            .map_err(|_| Error::Queue(trogonai::QueueError::Unavailable))?;
        trogonai::CanonicalSessions::admitted(directory, self.state.clone()).map(Some)
    }
    fn open(&self) -> Result<HostCapabilities, Error> {
        let platform = trogonai::Host::builder(
            trogonai_harness_host::Capabilities::SANDBOXED,
            self.clock.clone(),
            self.files.clone(),
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
            Arc::new(trogonai_harness_host::NoSecretStore),
            Arc::new(trogonai_harness_host::NoUrlOpener),
        )
        .with_working_directory(self.workspace.clone())
        .with_directories(Arc::new(native_directories::ReadOnlyDirectories::new(
            self.workspace.clone(),
            self.files.clone(),
        )))
        .build();
        Ok(HostCapabilities {
            platform,
            timer: Arc::new(BlockingTimer),
            entropy: Arc::new(
                trogonai_harness_host_native::SystemEntropy::open()
                    .map_err(|_| Error::Queue(trogonai::QueueError::Unavailable))?,
            ),
            environment: Arc::new(trogonai_harness_host::NoEnvironment),
        })
    }
}

fn journal(fixture: &Fixture, clock: Arc<dyn Clock>) -> Arc<DurableJournalStore> {
    Arc::new(
        DurableJournalStore::new(
            PrivateStore::new(
                trogonai_harness_host_native::private_state::open_private_dir(
                    &fixture.0.join("journal"),
                )
                .unwrap(),
            ),
            clock,
            Arc::new(BlockingTimer),
            CancelToken::new(),
            DurableJournalLimits::new(1024 * 1024, Duration::from_secs(2)).unwrap(),
        )
        .unwrap(),
    )
}
fn capability(id: &SessionId, store: Arc<DurableJournalStore>) -> trogonai::JournalCapability {
    trogonai::JournalCapability::admitted(id.clone(), JournalId::new(id.as_str()).unwrap(), store)
}
fn bounds() -> SchedulerBounds {
    SchedulerBounds {
        registered_scopes: NonZeroUsize::new(1).unwrap(),
        ready_scopes: NonZeroUsize::new(1).unwrap(),
        hint_bytes: NonZeroUsize::new(4096).unwrap(),
        active_workers: NonZeroUsize::new(1).unwrap(),
    }
}
struct Claims {
    binding: WorkerBinding,
    clock: Arc<dyn Clock>,
    requests: RefCell<Vec<ClaimRequest>>,
}
impl Claims {
    fn new(id: &SessionId, clock: Arc<dyn Clock>) -> Rc<Self> {
        Rc::new(Self {
            binding: WorkerBinding {
                session: id.clone(),
                journal: JournalId::new(id.as_str()).unwrap(),
            },
            clock,
            requests: RefCell::new(Vec::new()),
        })
    }
}
#[async_trait(?Send)]
impl QueuedClaimSource for Claims {
    async fn next_request(
        &self,
        binding: &WorkerBinding,
        clock: &dyn Clock,
    ) -> Result<ClaimRequest, HandoffError> {
        assert_eq!(binding, &self.binding);
        assert!(
            std::ptr::eq(clock, self.clock.as_ref()),
            "activation and native journal share the actual clock capability"
        );
        assert!(
            self.requests.borrow().is_empty(),
            "one host activation, not an opportunistic successor"
        );
        let request = ClaimRequest {
            journal_id: binding.journal.clone(),
            worker: WorkerId::new("sdk-production-queued-worker").unwrap(),
            predecessor: None,
            deadline: UnixMillis::from_system_time(clock.now() + Duration::from_secs(60)).unwrap(),
            recovery_limit: RecoveryLimit::new(4).unwrap(),
        };
        self.requests.borrow_mut().push(request.clone());
        Ok(request)
    }
}

struct OwnedProvider {
    inner: Arc<dyn StreamProvider>,
    native: NativeEmbedSessionStore,
    id: SessionId,
    probes: AtomicUsize,
}
#[async_trait]
impl StreamProvider for OwnedProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(self.probes.fetch_add(1, Ordering::SeqCst), 0);
        let options = Options::default();
        let host = self.native.host();
        let contender = self
            .native
            .session_store()
            .root()
            .open_writable_session_dir(&self.id, options.session_lock_deadline, &host)
            .await;
        assert!(
            matches!(
                contender,
                Err(SessionResumeError::Lock(SessionLockError::Busy))
            ),
            "queued provider requires actual retained canonical exclusion"
        );
        self.inner.stream(request).await
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.inner.models().await
    }
}

fn canonical_state(
    fixture: &Fixture,
    id: &SessionId,
) -> trogonai_harness_session::durable_state::DurableSessionState {
    let loaded = bounded(native(fixture).load_encoded(id)).unwrap().unwrap();
    assert!(loaded.value.len() <= MAX_SESSION_BYTES);
    let state = decode_state(
        std::str::from_utf8(&loaded.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(&state.id, id);
    state
}
fn completed_base(
    fixture: &Fixture,
    clock: Arc<dyn Clock>,
    files: Arc<CaptureFiles>,
    original: Arc<Mutex<Option<Vec<Message>>>>,
) -> SessionId {
    let provider = Provider::new(Mode::Create, original);
    let initial_system = system(fixture, provider.clone(), clock, files);
    let session = bounded(initial_system.open()).unwrap();
    let id = session.id().clone();
    let events = complete(&session, "queued-native-base", FIRST, FIRST_FINAL);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(events.iter().filter(|event| matches!(&event.event, SessionEvent::ToolFinished { call_id, result: Some(result), .. }
        if call_id.as_str() == "canonical-read" && result.contains(SENTINEL))).count(), 1);
    drop((session, initial_system));
    let actual = canonical_state(fixture, &id);
    assert_eq!(actual.history.turns().len(), 1);
    assert!(actual.recovery_checkpoint.is_none());
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    id
}

#[test]
fn actual_sdk_input_only_intake_activates_once_through_the_sdk_host_facade() {
    let fixture = Fixture::new();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let files = Arc::new(CaptureFiles::new(fixture.workspace()));
    let original = Arc::new(Mutex::new(None));
    let id = completed_base(&fixture, clock.clone(), files.clone(), original.clone());
    let canonical = canonical_state(&fixture, &id);
    let store = journal(&fixture, clock.clone());
    let provider = Provider::new(Mode::Continue, original);
    let owned = Arc::new(OwnedProvider {
        inner: provider.clone(),
        native: native(&fixture),
        id: id.clone(),
        probes: AtomicUsize::new(0),
    });
    let actual_system = system(&fixture, owned.clone(), clock.clone(), files.clone());
    let intake = bounded(actual_system.intake(&id, capability(&id, store.clone()))).unwrap();
    let input = trogonai::QueuedInputId::new("production-queued-input").unwrap();
    let acknowledgement = bounded(intake.enqueue(input.clone(), SECOND)).unwrap();
    assert_eq!(acknowledgement.session, id);
    assert_eq!(acknowledgement.input, input);
    let accepted = bounded(intake.reconnect()).unwrap();
    assert!(accepted.history().is_empty() && accepted.open_turn().is_none());
    assert_eq!(accepted.pending_inputs().count(), 1);
    assert_eq!(accepted.pending_inputs().next().unwrap().input.id, input);
    drop(intake);
    let canonical_before = witness(&fixture.state());
    let journal_before = witness(&fixture.0.join("journal"));
    let mut host = QueuedSessionHost::new(bounds());
    let claims = Claims::new(&id, clock);
    println!("SDK_QUEUED_FACADE_GENUINE_COMPLETED_BASE_AND_INPUT_ONLY_ACK_VERIFIED");
    let registration = bounded(actual_system.register_queued(
        &host,
        capability(&id, store.clone()),
        claims.clone(),
    ));
    assert_eq!(claims.requests.borrow().len(), 0);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.models.load(Ordering::SeqCst), 0);
    assert_eq!(witness(&fixture.state()), canonical_before);
    assert_eq!(witness(&fixture.0.join("journal")), journal_before);
    println!("SDK_QUEUED_FACADE_REGISTRATION_NO_EFFECT_WITNESSES_VERIFIED");
    let client = match registration {
        Ok(client) => client,
        Err(Error::NotImplemented("native queued session activation")) => {
            panic!("SDK_QUEUED_FACADE_EXPECTED_PRODUCTION_REGISTRATION")
        }
        Err(error) => panic!("not the selected missing-facade capability RED: {error}"),
    };
    assert_eq!(client.session_id(), &id);
    let retained = bounded(client.reconnect()).unwrap();
    assert_eq!(retained, accepted);
    drop(client);
    assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 1);
    let completed = bounded(host.drive_next()).unwrap().unwrap();
    assert_eq!(completed.binding, claims.binding);
    assert_eq!(completed.settlement, Settlement::Completed);
    assert_eq!(claims.requests.borrow().len(), 1);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(owned.probes.load(Ordering::SeqCst), 1);
    let client = host.attach(&id).unwrap();
    let after = bounded(client.reconnect()).unwrap();
    assert!(after.open_turn().is_none());
    assert_eq!(after.pending_inputs().count(), 0);
    assert_eq!(after.inputs().len(), 1);
    assert_eq!(after.inputs()[0].input.id, input);
    assert_eq!(after.inputs()[0].disposition, InputDisposition::Placed);
    assert!(after.history().starts_with(canonical.history.turns()));
    assert_eq!(after.history().len(), canonical.history.turns().len() + 1);
    assert_eq!(after.history().last().unwrap().user().unwrap().text, SECOND);
    assert_eq!(
        after.history().last().unwrap().assistant_text(),
        Some(SECOND_FINAL)
    );
    let actual = canonical_state(&fixture, &id);
    assert_eq!(actual.history.turns(), after.history());
    assert!(actual.recovery_checkpoint.is_none());
    let retry = bounded(actual_system.intake(&id, capability(&id, store.clone()))).unwrap();
    let stable = bounded(store.load(
        &JournalId::new(id.as_str()).unwrap(),
        LoadBounds::new(1024 * 1024, 512).unwrap(),
    ))
    .unwrap();
    let canonical_before = witness(&fixture.state());
    let journal_before = witness(&fixture.0.join("journal"));
    let models_before = provider.models.load(Ordering::SeqCst);
    assert_eq!(
        bounded(retry.enqueue(input.clone(), SECOND)).unwrap().input,
        input
    );
    assert!(matches!(
        bounded(retry.enqueue(input, "different identified input")),
        Err(Error::Queue(trogonai::QueueError::InvalidInput))
    ));
    assert_eq!(
        bounded(store.load(
            &JournalId::new(id.as_str()).unwrap(),
            LoadBounds::new(1024 * 1024, 512).unwrap()
        ))
        .unwrap(),
        stable
    );
    assert_eq!(witness(&fixture.state()), canonical_before);
    assert_eq!(witness(&fixture.0.join("journal")), journal_before);
    assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 0);
    assert!(bounded(host.drive_next()).unwrap().is_none());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.models.load(Ordering::SeqCst), models_before);
    assert_eq!(claims.requests.borrow().len(), 1);
    assert_eq!(files.entered.load(Ordering::SeqCst), 0);
    bounded(host.shutdown()).unwrap();
}

const UNCERTAIN: &str = "Read the second fixture once.";
struct UncertainProvider {
    original: Arc<Mutex<Option<Vec<Message>>>>,
    calls: AtomicUsize,
    models: AtomicUsize,
}
#[async_trait]
impl StreamProvider for UncertainProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
        assert_eq!(request.model.as_str(), "gpt-4");
        assert!(
            request
                .tools
                .iter()
                .any(|tool| tool.name.as_str() == "read_file")
        );
        let messages: Vec<_> = request
            .messages
            .iter()
            .filter(|message| {
                matches!(
                    message,
                    Message::User { .. } | Message::Assistant { .. } | Message::ToolResult { .. }
                )
            })
            .collect();
        assert_eq!(messages.len(), 6);
        {
            let original = self.original.lock().unwrap();
            assert_eq!(
                messages[..3],
                original.as_ref().unwrap().iter().collect::<Vec<_>>()
            );
        }
        assert_eq!(messages[4], &Message::User { content: "Session file evidence from previous tool execution. Re-read stale paths before relying on exact contents:\n- action=read status=success path=proof.txt model_view=full tool=read_file".to_owned(), images: Vec::new() });
        assert!(
            matches!(messages[3], Message::Assistant { content: Some(content), tool_calls, .. } if content == FIRST_FINAL && tool_calls.is_empty())
        );
        assert!(
            matches!(messages[5], Message::User { content, images } if typed_prompt(content) == UNCERTAIN && images.is_empty())
        );
        let call = ToolCall::local(
            ToolCallId::new("uncertain-read").unwrap(),
            ToolName::new("read_file").unwrap(),
            r#"{"path":"uncertain.txt"}"#.to_owned(),
        );
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::ToolCallStarted {
                id: call.id.clone(),
                name: call.name.clone(),
            }),
            Ok(StreamEvent::ToolArguments {
                id: call.id.clone(),
                chunk: call.arguments_json.clone(),
            }),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                tool_calls: vec![call],
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }))),
        ])))
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.models.fetch_add(1, Ordering::SeqCst);
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

#[test]
fn completed_only_sdk_registration_refuses_actual_unresolved_intent_without_repair() {
    let fixture = Fixture::new();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let files = Arc::new(CaptureFiles::new(fixture.workspace()));
    let original = Arc::new(Mutex::new(None));
    let id = completed_base(&fixture, clock.clone(), files.clone(), original.clone());
    let store = journal(&fixture, clock.clone());
    let capture = Arc::new(UncertainProvider {
        original: original.clone(),
        calls: AtomicUsize::new(0),
        models: AtomicUsize::new(0),
    });
    let owned = Arc::new(OwnedProvider {
        inner: capture.clone(),
        native: native(&fixture),
        id: id.clone(),
        probes: AtomicUsize::new(0),
    });
    let capture_system = system(&fixture, owned.clone(), clock.clone(), files.clone());
    let intake = bounded(capture_system.intake(&id, capability(&id, store.clone()))).unwrap();
    let active_input = trogonai::QueuedInputId::new("uncertain-actual-turn").unwrap();
    bounded(intake.enqueue(active_input.clone(), UNCERTAIN)).unwrap();
    assert!(bounded(intake.reconnect()).unwrap().history().is_empty());
    let claims = Claims::new(&id, clock.clone());
    let mut host = QueuedSessionHost::new(bounds());
    let client = bounded(capture_system.register_queued(
        &host,
        capability(&id, store.clone()),
        claims.clone(),
    ))
    .expect("uncertainty capture requires the separately working production facade");
    assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 1);
    files.enabled.store(true, Ordering::SeqCst);
    let mut running = Box::pin(host.drive_next());
    let deadline = Instant::now() + Duration::from_secs(15);
    while files.entered.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "actual tool-dispatch capture remains bounded"
        );
        match running
            .as_mut()
            .poll(&mut Context::from_waker(noop_waker_ref()))
        {
            Poll::Pending => std::thread::sleep(Duration::from_millis(5)),
            Poll::Ready(_) => {
                panic!("actual dispatched read did not remain pending before its result")
            }
        }
    }
    drop(running);
    assert_eq!(capture.calls.load(Ordering::SeqCst), 1);
    assert_eq!(claims.requests.borrow().len(), 1);
    assert_eq!(owned.probes.load(Ordering::SeqCst), 1);
    assert_eq!(files.entered.load(Ordering::SeqCst), 1);
    assert_eq!(files.active.load(Ordering::SeqCst), 1);
    let pending = trogonai::QueuedInputId::new("pending-behind-uncertain-intent").unwrap();
    bounded(intake.enqueue(
        pending.clone(),
        "Keep this input pending until uncertainty is resolved.",
    ))
    .unwrap();
    let retained = bounded(client.reconnect()).unwrap();
    let ambiguous: Vec<_> = retained.open_turn().unwrap().ambiguous_calls().collect();
    assert_eq!(ambiguous.len(), 1);
    assert_eq!(ambiguous[0].id.as_str(), "uncertain-read");
    assert_eq!(ambiguous[0].name.as_str(), "read_file");
    assert_eq!(ambiguous[0].arguments_json, r#"{"path":"uncertain.txt"}"#);
    assert_eq!(
        retained
            .inputs()
            .iter()
            .find(|input| input.input.id == active_input)
            .unwrap()
            .disposition,
        InputDisposition::Placed
    );
    assert_eq!(retained.pending_inputs().count(), 1);
    assert_eq!(retained.pending_inputs().next().unwrap().input.id, pending);
    drop(client);
    drop(host);
    assert_eq!(files.active.load(Ordering::SeqCst), 0);
    drop(capture_system);
    let abandoned = bounded(intake.reconnect()).unwrap();
    assert!(
        abandoned
            .open_turn()
            .unwrap()
            .ambiguous_calls()
            .any(|call| call.id.as_str() == "uncertain-read")
    );
    assert_eq!(abandoned.pending_inputs().next().unwrap().input.id, pending);
    let canonical_before = witness(&fixture.state());
    let journal_before = witness(&fixture.0.join("journal"));
    let workspace_before = witness(&fixture.workspace());
    let blocked = Provider::new(Mode::Blocked, original);
    let refusing_system = system(&fixture, blocked.clone(), clock.clone(), files.clone());
    let fresh_claims = Claims::new(&id, clock);
    let mut fresh_host = QueuedSessionHost::new(bounds());
    println!("SDK_QUEUED_FACADE_ACTUAL_UNRESOLVED_INTENT_AND_PENDING_INPUT_VERIFIED");
    let result = bounded(refusing_system.register_queued(
        &fresh_host,
        capability(&id, store.clone()),
        fresh_claims.clone(),
    ));
    assert_eq!(fresh_claims.requests.borrow().len(), 0);
    assert_eq!(blocked.calls.load(Ordering::SeqCst), 0);
    assert_eq!(blocked.models.load(Ordering::SeqCst), 0);
    assert_eq!(files.entered.load(Ordering::SeqCst), 1);
    assert_eq!(files.active.load(Ordering::SeqCst), 0);
    assert_eq!(bounded(intake.reconnect()).unwrap(), abandoned);
    assert_eq!(witness(&fixture.state()), canonical_before);
    assert_eq!(witness(&fixture.0.join("journal")), journal_before);
    assert_eq!(witness(&fixture.workspace()), workspace_before);
    assert!(
        matches!(
            result,
            Err(Error::Queue(trogonai::QueueError::InvalidState))
        ),
        "completed-only registration must refuse authentic open work before claim, effects or repair"
    );
    assert_eq!(bounded(fresh_host.rescan()).unwrap().queued_scopes, 0);
    assert!(bounded(fresh_host.drive_next()).unwrap().is_none());
    bounded(fresh_host.shutdown()).unwrap();
}

mod source_claim_lifecycle {
    use super::*;
    use trogonai_harness_acp::session_host::SessionHostError;
    use trogonai_harness_acp::worker_handoff::WorkerError;
    use trogonai_harness_acp::worker_scheduler::SchedulerError;
    use trogonai_harness_host::handoff::{
        ClaimAccess, HandoffStore, RecoveryTarget, WorkerAdmissionId, WorkerAdmissionReceipt,
        WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
    };
    use trogonai_harness_host::journal::{
        JournalCursor, JournalEpoch, JournalLoad, JournalStoreError,
    };
    use trogonai_harness_types::ContentHash;

    #[derive(Clone, Copy)]
    enum ReplyFault {
        Hold,
        Lose,
    }

    struct ClaimGate {
        native: Arc<DurableJournalStore>,
        mode: ReplyFault,
        first_reply: AtomicBool,
        live_reply: AtomicUsize,
        starts: AtomicUsize,
        committed: Mutex<Option<WorkerClaim>>,
        attempts: Mutex<Vec<(ClaimRequest, WorkerClaim)>>,
    }
    impl ClaimGate {
        fn new(native: Arc<DurableJournalStore>, mode: ReplyFault) -> Arc<Self> {
            Arc::new(Self {
                native,
                mode,
                first_reply: AtomicBool::new(true),
                live_reply: AtomicUsize::new(0),
                starts: AtomicUsize::new(0),
                committed: Mutex::new(None),
                attempts: Mutex::new(Vec::new()),
            })
        }
        fn original_claim(&self) -> WorkerClaim {
            self.committed
                .lock()
                .unwrap()
                .clone()
                .expect("actual native claim acknowledged before fault")
        }
    }
    struct HeldReply<'a>(&'a AtomicUsize);
    impl Drop for HeldReply<'_> {
        fn drop(&mut self) {
            assert_eq!(self.0.fetch_sub(1, Ordering::SeqCst), 1);
        }
    }

    #[async_trait]
    impl JournalStore for ClaimGate {
        async fn load(
            &self,
            id: &JournalId,
            bounds: LoadBounds,
        ) -> Result<JournalLoad, JournalStoreError> {
            self.native.load(id, bounds).await
        }
        async fn append(
            &self,
            id: &JournalId,
            expected: JournalCursor,
            event: &[u8],
        ) -> Result<JournalCursor, JournalStoreError> {
            self.native.append(id, expected, event).await
        }
        async fn checkpoint(
            &self,
            id: &JournalId,
            expected: JournalCursor,
            snapshot: &[u8],
        ) -> Result<(), JournalStoreError> {
            self.native.checkpoint(id, expected, snapshot).await
        }
        async fn put_blob(
            &self,
            id: &JournalId,
            digest: &ContentHash,
            bytes: &[u8],
        ) -> Result<(), JournalStoreError> {
            self.native.put_blob(id, digest, bytes).await
        }
        async fn get_blob(
            &self,
            id: &JournalId,
            digest: &ContentHash,
        ) -> Result<Option<Vec<u8>>, JournalStoreError> {
            self.native.get_blob(id, digest).await
        }
        async fn put_blob_at_epoch(
            &self,
            id: &JournalId,
            epoch: JournalEpoch,
            digest: &ContentHash,
            bytes: &[u8],
        ) -> Result<(), JournalStoreError> {
            self.native
                .put_blob_at_epoch(id, epoch, digest, bytes)
                .await
        }
        async fn get_blob_at_epoch(
            &self,
            id: &JournalId,
            epoch: JournalEpoch,
            digest: &ContentHash,
        ) -> Result<Option<Vec<u8>>, JournalStoreError> {
            self.native.get_blob_at_epoch(id, epoch, digest).await
        }
    }

    #[async_trait]
    impl HandoffStore for ClaimGate {
        async fn scope_status(
            &self,
            journal: &JournalId,
        ) -> Result<trogonai_harness_host::scope_lifecycle::ScopeStatus, HandoffError> {
            self.native.scope_status(journal).await
        }
        async fn prepare_worker_admission(
            &self,
            request: WorkerAdmissionRequest,
        ) -> Result<WorkerAdmissionReceipt, HandoffError> {
            self.native.prepare_worker_admission(request).await
        }
        async fn admit_worker_admission(
            &self,
            admission: &WorkerAdmissionReceipt,
        ) -> Result<WorkerClaim, HandoffError> {
            self.native.admit_worker_admission(admission).await
        }
        async fn worker_admission(
            &self,
            journal: &JournalId,
            id: &WorkerAdmissionId,
        ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
            self.native.worker_admission(journal, id).await
        }
        async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
            let claim = self.native.claim(request.clone()).await?;
            self.attempts.lock().unwrap().push((request, claim.clone()));
            if self.first_reply.swap(false, Ordering::SeqCst) {
                *self.committed.lock().unwrap() = Some(claim.clone());
                match self.mode {
                    ReplyFault::Hold => {
                        self.live_reply.fetch_add(1, Ordering::SeqCst);
                        let _held = HeldReply(&self.live_reply);
                        std::future::pending::<()>().await;
                    }
                    ReplyFault::Lose => {
                        return Err(HandoffError::Storage(JournalStoreError::Unavailable));
                    }
                }
            }
            Ok(claim)
        }
        async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
            self.native.claim_terminal(request).await
        }
        async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
            self.native.start(claim).await?;
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
            self.native.check(claim)
        }
        fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
            self.native.check_journal(claim)
        }
        async fn confirm_claim(
            &self,
            claim: &WorkerClaim,
            access: ClaimAccess,
        ) -> Result<(), HandoffError> {
            self.native.confirm_claim(claim, access).await
        }
        async fn load_claimed(
            &self,
            claim: &WorkerClaim,
            access: ClaimAccess,
            bounds: LoadBounds,
        ) -> Result<JournalLoad, HandoffError> {
            self.native.load_claimed(claim, access, bounds).await
        }
        async fn revoked(&self, claim: &WorkerClaim) {
            self.native.revoked(claim).await
        }
        async fn recovery_target(
            &self,
            claim: &WorkerClaim,
            proposed: RecoveryTarget,
        ) -> Result<RecoveryTarget, HandoffError> {
            self.native.recovery_target(claim, proposed).await
        }
        async fn bound_recovery_target(
            &self,
            claim: &WorkerClaim,
        ) -> Result<Option<RecoveryTarget>, HandoffError> {
            self.native.bound_recovery_target(claim).await
        }
        async fn settle(
            &self,
            claim: &WorkerClaim,
            outcome: Settlement,
        ) -> Result<(), HandoffError> {
            self.native.settle(claim, outcome).await
        }
        async fn settlement(
            &self,
            claim: &WorkerClaim,
        ) -> Result<Option<Settlement>, HandoffError> {
            self.native.settlement(claim).await
        }
        async fn append_claimed(
            &self,
            claim: &WorkerClaim,
            expected: JournalCursor,
            event: &[u8],
        ) -> Result<JournalCursor, JournalStoreError> {
            self.native.append_claimed(claim, expected, event).await
        }
        async fn checkpoint_claimed(
            &self,
            claim: &WorkerClaim,
            expected: JournalCursor,
            snapshot: &[u8],
        ) -> Result<(), JournalStoreError> {
            self.native
                .checkpoint_claimed(claim, expected, snapshot)
                .await
        }
    }

    struct Case {
        fixture: Fixture,
        id: SessionId,
        clock: Arc<dyn Clock>,
        files: Arc<CaptureFiles>,
        store: Arc<ClaimGate>,
        system: System,
        provider: Arc<Provider>,
        owned: Arc<OwnedProvider>,
        intake: trogonai::DurableIntake,
        input: trogonai::QueuedInputId,
        accepted: trogonai::QueueSnapshot,
        canonical: trogonai_harness_session::durable_state::DurableSessionState,
        canonical_files: BTreeMap<PathBuf, NodeWitness>,
        workspace_files: BTreeMap<PathBuf, NodeWitness>,
    }
    impl Case {
        fn new(mode: ReplyFault) -> Self {
            let fixture = Fixture::new();
            let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
            let files = Arc::new(CaptureFiles::new(fixture.workspace()));
            let original = Arc::new(Mutex::new(None));
            let id = completed_base(&fixture, clock.clone(), files.clone(), original.clone());
            let canonical = canonical_state(&fixture, &id);
            let store = ClaimGate::new(journal(&fixture, clock.clone()), mode);
            let provider = Provider::new(Mode::Continue, original);
            let owned = Arc::new(OwnedProvider {
                inner: provider.clone(),
                native: native(&fixture),
                id: id.clone(),
                probes: AtomicUsize::new(0),
            });
            let system = system(&fixture, owned.clone(), clock.clone(), files.clone());
            let cap = trogonai::JournalCapability::admitted(
                id.clone(),
                JournalId::new(id.as_str()).unwrap(),
                store.clone(),
            );
            let intake = bounded(system.intake(&id, cap)).unwrap();
            let input = trogonai::QueuedInputId::new("input-behind-source-owned-claim").unwrap();
            assert_eq!(
                bounded(intake.enqueue(input.clone(), SECOND))
                    .unwrap()
                    .input,
                input
            );
            let accepted = bounded(intake.reconnect()).unwrap();
            assert!(accepted.history().is_empty() && accepted.open_turn().is_none());
            assert_eq!(accepted.pending_inputs().count(), 1);
            assert_eq!(accepted.pending_inputs().next().unwrap().input.id, input);
            let canonical_files = witness(&fixture.state());
            let workspace_files = witness(&fixture.workspace());
            Self {
                fixture,
                id,
                clock,
                files,
                store,
                system,
                provider,
                owned,
                intake,
                input,
                accepted,
                canonical,
                canonical_files,
                workspace_files,
            }
        }
        fn capability(&self) -> trogonai::JournalCapability {
            trogonai::JournalCapability::admitted(
                self.id.clone(),
                JournalId::new(self.id.as_str()).unwrap(),
                self.store.clone(),
            )
        }
        fn registered(
            &self,
        ) -> (
            QueuedSessionHost,
            trogonai::QueuedSessionClient,
            std::rc::Weak<Claims>,
        ) {
            let host = QueuedSessionHost::new(bounds());
            let claims = Claims::new(&self.id, self.clock.clone());
            let weak = Rc::downgrade(&claims);
            let client = bounded(self.system.register_queued(
                &host,
                self.capability(),
                claims.clone(),
            ))
            .unwrap();
            drop(claims);
            assert_eq!(self.provider.calls.load(Ordering::SeqCst), 0);
            assert_eq!(self.provider.models.load(Ordering::SeqCst), 0);
            assert_eq!(bounded(client.reconnect()).unwrap(), self.accepted);
            assert!(self.store.committed.lock().unwrap().is_none());
            assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 1);
            (host, client, weak)
        }
        fn unstarted_pending(&self) {
            assert_eq!(self.store.starts.load(Ordering::SeqCst), 0);
            assert_eq!(self.provider.calls.load(Ordering::SeqCst), 0);
            assert_eq!(self.provider.models.load(Ordering::SeqCst), 0);
            assert_eq!(self.owned.probes.load(Ordering::SeqCst), 0);
            assert_eq!(self.files.entered.load(Ordering::SeqCst), 0);
            assert_eq!(bounded(self.intake.reconnect()).unwrap(), self.accepted);
            assert_eq!(canonical_state(&self.fixture, &self.id), self.canonical);
            let after = witness(&self.fixture.state());
            #[cfg(unix)]
            let after = {
                let mut after = after;
                let old = self
                    .canonical_files
                    .get(Path::new(self.id.as_str()))
                    .unwrap();
                let current = after.get_mut(Path::new(self.id.as_str())).unwrap();
                assert!(old.directory && current.directory);
                assert_eq!(old.identity.0 & 0o7777, 0o700);
                assert_eq!(current.identity.0 & 0o7777, 0o700);
                // Native ownership reapplies private mode before locking.
                current.identity.8 = old.identity.8;
                current.identity.9 = old.identity.9;
                after
            };
            assert_eq!(after, self.canonical_files);
            assert_eq!(witness(&self.fixture.workspace()), self.workspace_files);
        }
        fn completed_once(&self) {
            assert_eq!(self.provider.calls.load(Ordering::SeqCst), 1);
            assert_eq!(self.owned.probes.load(Ordering::SeqCst), 1);
            assert_eq!(self.store.starts.load(Ordering::SeqCst), 1);
            let after = bounded(self.intake.reconnect()).unwrap();
            assert!(after.open_turn().is_none());
            assert_eq!(after.pending_inputs().count(), 0);
            assert_eq!(after.inputs().len(), 1);
            assert_eq!(after.inputs()[0].input.id, self.input);
            assert_eq!(after.inputs()[0].disposition, InputDisposition::Placed);
            assert!(after.history().starts_with(self.canonical.history.turns()));
            assert_eq!(
                after.history().len(),
                self.canonical.history.turns().len() + 1
            );
            assert_eq!(
                after.history().last().unwrap().assistant_text(),
                Some(SECOND_FINAL)
            );
            assert_eq!(
                canonical_state(&self.fixture, &self.id).history.turns(),
                after.history()
            );
        }
        fn settlement(&self) -> Option<Settlement> {
            bounded(self.store.native.settlement(&self.store.original_claim())).unwrap()
        }
    }

    fn retryable(error: &SessionHostError) -> bool {
        matches!(
            error,
            SessionHostError::Unavailable
                | SessionHostError::Scheduler(SchedulerError::Busy | SchedulerError::Unavailable)
        )
    }

    fn shutdown_acknowledged_only_after_settlement(
        case: &Case,
        host: &mut QueuedSessionHost,
        source: &std::rc::Weak<Claims>,
    ) {
        for _ in 0..4 {
            match bounded(host.shutdown()) {
                Ok(()) => {
                    assert_eq!(
                        case.settlement(),
                        Some(Settlement::EngineStopped),
                        "SDK_QUEUED_SOURCE_SHUTDOWN_MUST_NOT_ACK_AN_UNSETTLED_CLAIM"
                    );
                    return;
                }
                Err(error) => {
                    assert!(
                        retryable(&error),
                        "source cleanup must report a retryable refusal: {error}"
                    );
                    assert!(
                        source.upgrade().is_some(),
                        "retryable shutdown must retain its source ticket"
                    );
                    assert_eq!(host.stats().registered_scopes, 1);
                }
            }
        }
        panic!(
            "one uncertain claim acknowledgement must recover within the existing four-attempt bound"
        );
    }

    struct SuccessorClaims {
        binding: WorkerBinding,
        clock: Arc<dyn Clock>,
        predecessor: JournalEpoch,
        calls: AtomicUsize,
    }
    #[async_trait(?Send)]
    impl QueuedClaimSource for SuccessorClaims {
        async fn next_request(
            &self,
            binding: &WorkerBinding,
            clock: &dyn Clock,
        ) -> Result<ClaimRequest, HandoffError> {
            assert_eq!(binding, &self.binding);
            assert!(std::ptr::eq(clock, self.clock.as_ref()));
            assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
            Ok(ClaimRequest {
                journal_id: binding.journal.clone(),
                worker: WorkerId::new("sdk-source-cleanup-successor").unwrap(),
                predecessor: Some(self.predecessor),
                deadline: UnixMillis::from_system_time(clock.now() + Duration::from_secs(60))
                    .unwrap(),
                recovery_limit: RecoveryLimit::new(4).unwrap(),
            })
        }
    }
    fn recover_pending_once(case: &Case) {
        assert_eq!(case.settlement(), Some(Settlement::EngineStopped));
        case.unstarted_pending();
        let claim = case.store.original_claim();
        assert!(case.store.native.check(&claim).is_err());
        let claims = Rc::new(SuccessorClaims {
            binding: WorkerBinding {
                session: case.id.clone(),
                journal: JournalId::new(case.id.as_str()).unwrap(),
            },
            clock: case.clock.clone(),
            predecessor: claim.epoch(),
            calls: AtomicUsize::new(0),
        });
        let mut fresh = QueuedSessionHost::new(bounds());
        let client = bounded(case.system.register_queued(
            &fresh,
            case.capability(),
            claims.clone(),
        ))
        .unwrap();
        assert_eq!(bounded(client.reconnect()).unwrap(), case.accepted);
        drop(client);
        assert_eq!(bounded(fresh.rescan()).unwrap().queued_scopes, 1);
        let completed = bounded(fresh.drive_next()).unwrap().unwrap();
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(claims.calls.load(Ordering::SeqCst), 1);
        case.completed_once();
        bounded(fresh.shutdown()).unwrap();
    }

    #[test]
    fn cancelling_a_claim_ack_observer_then_shutdown_retains_recovery_until_durable_settlement() {
        let case = Case::new(ReplyFault::Hold);
        let (mut host, client, source) = case.registered();
        let mut driving = Box::pin(host.drive_next());
        let deadline = Instant::now() + Duration::from_secs(15);
        while case.store.live_reply.load(Ordering::SeqCst) != 1 {
            assert!(
                driving
                    .as_mut()
                    .poll(&mut Context::from_waker(noop_waker_ref()))
                    .is_pending()
            );
            assert!(
                Instant::now() < deadline,
                "actual durable claim must reach its held acknowledgement"
            );
        }
        let claim = case.store.original_claim();
        assert_eq!(case.store.native.check(&claim), Ok(()));
        assert_eq!(case.settlement(), None);
        assert_eq!(case.store.attempts.lock().unwrap().len(), 1);
        drop(driving);
        assert_eq!(
            case.store.live_reply.load(Ordering::SeqCst),
            1,
            "cancelling drive observation must leave admission host-owned"
        );
        assert!(matches!(
            host.unregister(&case.id),
            Err(SessionHostError::Scheduler(SchedulerError::Busy))
        ));
        assert!(source.upgrade().is_some());
        assert_eq!(source.upgrade().unwrap().requests.borrow().len(), 1);
        case.unstarted_pending();
        println!("SDK_QUEUED_SOURCE_REAL_CLAIM_HELD_ACK_AND_OBSERVER_DROP_VERIFIED");
        shutdown_acknowledged_only_after_settlement(&case, &mut host, &source);
        assert_eq!(case.store.live_reply.load(Ordering::SeqCst), 0);
        case.unstarted_pending();
        let original_request = case.store.attempts.lock().unwrap()[0].0.clone();
        assert!(
            case.store
                .attempts
                .lock()
                .unwrap()
                .iter()
                .all(|(request, receipt)| request == &original_request && receipt == &claim),
            "cleanup must retry the same request, not invent another invocation"
        );
        drop(client);
        drop(host);
        assert!(source.upgrade().is_none());
        recover_pending_once(&case);
    }

    #[test]
    fn quiescent_unregistration_cannot_destroy_an_uncertain_claim_ticket_before_settlement() {
        let case = Case::new(ReplyFault::Lose);
        let (mut host, client, source) = case.registered();
        let driven = bounded(host.drive_next());
        let claim = case.store.original_claim();
        assert_eq!(case.store.live_reply.load(Ordering::SeqCst), 0);
        assert_eq!(host.stats().active_workers, 0);
        assert_eq!(source.upgrade().unwrap().requests.borrow().len(), 1);
        match driven {
            Ok(Some(completed)) if completed.settlement == Settlement::Completed => {
                assert_eq!(case.settlement(), Some(Settlement::Completed));
                case.completed_once();
                host.unregister(&case.id).unwrap();
                assert!(source.upgrade().is_none());
                drop(client);
                bounded(host.shutdown()).unwrap();
                return;
            }
            Ok(_) => assert_eq!(case.settlement(), Some(Settlement::EngineStopped)),
            Err(error) => assert!(
                retryable(&error)
                    || matches!(
                        error,
                        SessionHostError::Scheduler(SchedulerError::Worker(WorkerError::Handoff(
                            HandoffError::Storage(JournalStoreError::Unavailable)
                        )))
                    ),
                "unexpected capture or admission failure"
            ),
        }
        if case.settlement().is_none() {
            case.unstarted_pending();
            assert_eq!(case.store.native.check(&claim), Ok(()));
            assert_eq!(case.store.attempts.lock().unwrap().len(), 1);
            println!("SDK_QUEUED_SOURCE_QUIESCENT_REAL_UNCERTAIN_CLAIM_VERIFIED");
            let removal = host.unregister(&case.id);
            assert!(
                removal.is_err(),
                "SDK_QUEUED_SOURCE_UNREGISTER_MUST_RETAIN_UNSETTLED_CLAIM"
            );
            assert!(retryable(removal.as_ref().unwrap_err()));
            assert!(source.upgrade().is_some());
            assert_eq!(host.stats().registered_scopes, 1);
            assert_eq!(bounded(client.reconnect()).unwrap(), case.accepted);
            shutdown_acknowledged_only_after_settlement(&case, &mut host, &source);
        } else {
            assert_eq!(case.settlement(), Some(Settlement::EngineStopped));
            host.unregister(&case.id).unwrap();
            bounded(host.shutdown()).unwrap();
        }
        drop(client);
        drop(host);
        assert!(source.upgrade().is_none());
        recover_pending_once(&case);
    }
    mod cleanup_ack_cancellation {
        use super::*;

        struct SettleReplyGate {
            inner: Arc<ClaimGate>,
            first_reply: AtomicBool,
            live_reply: AtomicUsize,
            receipt_reads: AtomicUsize,
            acknowledged: Mutex<Vec<(WorkerClaim, Settlement)>>,
        }
        #[async_trait]
        impl JournalStore for SettleReplyGate {
            async fn load(
                &self,
                id: &JournalId,
                bounds: LoadBounds,
            ) -> Result<JournalLoad, JournalStoreError> {
                self.inner.load(id, bounds).await
            }
            async fn append(
                &self,
                id: &JournalId,
                expected: JournalCursor,
                event: &[u8],
            ) -> Result<JournalCursor, JournalStoreError> {
                self.inner.append(id, expected, event).await
            }
            async fn checkpoint(
                &self,
                id: &JournalId,
                expected: JournalCursor,
                snapshot: &[u8],
            ) -> Result<(), JournalStoreError> {
                self.inner.checkpoint(id, expected, snapshot).await
            }
            async fn put_blob(
                &self,
                id: &JournalId,
                digest: &ContentHash,
                bytes: &[u8],
            ) -> Result<(), JournalStoreError> {
                self.inner.put_blob(id, digest, bytes).await
            }
            async fn get_blob(
                &self,
                id: &JournalId,
                digest: &ContentHash,
            ) -> Result<Option<Vec<u8>>, JournalStoreError> {
                self.inner.get_blob(id, digest).await
            }
            async fn put_blob_at_epoch(
                &self,
                id: &JournalId,
                epoch: JournalEpoch,
                digest: &ContentHash,
                bytes: &[u8],
            ) -> Result<(), JournalStoreError> {
                self.inner.put_blob_at_epoch(id, epoch, digest, bytes).await
            }
            async fn get_blob_at_epoch(
                &self,
                id: &JournalId,
                epoch: JournalEpoch,
                digest: &ContentHash,
            ) -> Result<Option<Vec<u8>>, JournalStoreError> {
                self.inner.get_blob_at_epoch(id, epoch, digest).await
            }
        }

        #[async_trait]
        impl HandoffStore for SettleReplyGate {
            async fn scope_status(
                &self,
                journal: &JournalId,
            ) -> Result<trogonai_harness_host::scope_lifecycle::ScopeStatus, HandoffError>
            {
                self.inner.scope_status(journal).await
            }
            async fn prepare_worker_admission(
                &self,
                request: WorkerAdmissionRequest,
            ) -> Result<WorkerAdmissionReceipt, HandoffError> {
                self.inner.prepare_worker_admission(request).await
            }
            async fn admit_worker_admission(
                &self,
                admission: &WorkerAdmissionReceipt,
            ) -> Result<WorkerClaim, HandoffError> {
                self.inner.admit_worker_admission(admission).await
            }
            async fn worker_admission(
                &self,
                journal: &JournalId,
                id: &WorkerAdmissionId,
            ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
                self.inner.worker_admission(journal, id).await
            }
            async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
                self.inner.claim(request).await
            }
            async fn claim_terminal(
                &self,
                request: ClaimRequest,
            ) -> Result<WorkerClaim, HandoffError> {
                self.inner.claim_terminal(request).await
            }
            async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
                self.inner.start(claim).await
            }
            fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
                self.inner.check(claim)
            }
            fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
                self.inner.check_journal(claim)
            }
            async fn confirm_claim(
                &self,
                claim: &WorkerClaim,
                access: ClaimAccess,
            ) -> Result<(), HandoffError> {
                self.inner.confirm_claim(claim, access).await
            }
            async fn load_claimed(
                &self,
                claim: &WorkerClaim,
                access: ClaimAccess,
                bounds: LoadBounds,
            ) -> Result<JournalLoad, HandoffError> {
                self.inner.load_claimed(claim, access, bounds).await
            }
            async fn revoked(&self, claim: &WorkerClaim) {
                self.inner.revoked(claim).await
            }
            async fn recovery_target(
                &self,
                claim: &WorkerClaim,
                proposed: RecoveryTarget,
            ) -> Result<RecoveryTarget, HandoffError> {
                self.inner.recovery_target(claim, proposed).await
            }
            async fn bound_recovery_target(
                &self,
                claim: &WorkerClaim,
            ) -> Result<Option<RecoveryTarget>, HandoffError> {
                self.inner.bound_recovery_target(claim).await
            }
            async fn settle(
                &self,
                claim: &WorkerClaim,
                outcome: Settlement,
            ) -> Result<(), HandoffError> {
                self.inner.settle(claim, outcome).await?;
                self.acknowledged
                    .lock()
                    .unwrap()
                    .push((claim.clone(), outcome));
                if self.first_reply.swap(false, Ordering::SeqCst) {
                    self.live_reply.fetch_add(1, Ordering::SeqCst);
                    let _held = HeldReply(&self.live_reply);
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
            async fn settlement(
                &self,
                claim: &WorkerClaim,
            ) -> Result<Option<Settlement>, HandoffError> {
                let receipt = self.inner.settlement(claim).await?;
                self.receipt_reads.fetch_add(1, Ordering::SeqCst);
                Ok(receipt)
            }
            async fn append_claimed(
                &self,
                claim: &WorkerClaim,
                expected: JournalCursor,
                event: &[u8],
            ) -> Result<JournalCursor, JournalStoreError> {
                self.inner.append_claimed(claim, expected, event).await
            }
            async fn checkpoint_claimed(
                &self,
                claim: &WorkerClaim,
                expected: JournalCursor,
                snapshot: &[u8],
            ) -> Result<(), JournalStoreError> {
                self.inner
                    .checkpoint_claimed(claim, expected, snapshot)
                    .await
            }
        }

        #[test]
        fn cancelling_shutdown_after_native_settlement_retries_the_same_source_until_receipt() {
            let case = Case::new(ReplyFault::Hold);
            let gate = Arc::new(SettleReplyGate {
                inner: case.store.clone(),
                first_reply: AtomicBool::new(true),
                live_reply: AtomicUsize::new(0),
                receipt_reads: AtomicUsize::new(0),
                acknowledged: Mutex::new(Vec::new()),
            });
            let mut host = QueuedSessionHost::new(bounds());
            let claims = Claims::new(&case.id, case.clock.clone());
            let source = Rc::downgrade(&claims);
            let client = bounded(case.system.register_queued(
                &host,
                trogonai::JournalCapability::admitted(
                    case.id.clone(),
                    JournalId::new(case.id.as_str()).unwrap(),
                    gate.clone(),
                ),
                claims.clone(),
            ))
            .unwrap();
            drop(claims);
            assert_eq!(bounded(client.reconnect()).unwrap(), case.accepted);
            assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 1);
            let mut drive = Box::pin(host.drive_next());
            let deadline = Instant::now() + Duration::from_secs(15);
            while case.store.live_reply.load(Ordering::SeqCst) != 1 {
                assert!(
                    drive
                        .as_mut()
                        .poll(&mut Context::from_waker(noop_waker_ref()))
                        .is_pending()
                );
                assert!(
                    Instant::now() < deadline,
                    "actual claim acknowledgement capture remains bounded"
                );
            }
            drop(drive);
            assert_eq!(case.store.live_reply.load(Ordering::SeqCst), 1);
            assert_eq!(case.settlement(), None);
            let original = case.store.original_claim();
            assert_eq!(case.store.native.check(&original), Ok(()));

            let mut shutdown = Box::pin(host.shutdown());
            let deadline = Instant::now() + Duration::from_secs(15);
            while gate.live_reply.load(Ordering::SeqCst) != 1 {
                assert!(
                    shutdown
                        .as_mut()
                        .poll(&mut Context::from_waker(noop_waker_ref()))
                        .is_pending()
                );
                assert!(
                    Instant::now() < deadline,
                    "actual settlement acknowledgement capture remains bounded"
                );
            }
            assert_eq!(case.store.live_reply.load(Ordering::SeqCst), 0);
            assert_eq!(case.settlement(), Some(Settlement::EngineStopped));
            assert!(source.upgrade().is_some());
            assert_eq!(source.upgrade().unwrap().requests.borrow().len(), 1);
            case.unstarted_pending();
            println!("SDK_SOURCE_REAL_ENGINE_STOPPED_ACK_HELD_BEFORE_SHUTDOWN_CANCELLATION");
            drop(shutdown);
            assert_eq!(gate.live_reply.load(Ordering::SeqCst), 0);
            assert!(
                source.upgrade().is_some(),
                "cancelled cleanup must retain source ownership"
            );
            assert_eq!(host.stats().registered_scopes, 1);
            assert_eq!(host.stats().active_workers, 0);
            assert!(
                matches!(
                    host.unregister(&case.id),
                    Err(SessionHostError::Unavailable)
                ),
                "stopped host must not detach a source with unacknowledged cleanup"
            );
            let reads_before_retry = gate.receipt_reads.load(Ordering::SeqCst);
            bounded(host.shutdown()).unwrap();
            assert!(
                gate.receipt_reads.load(Ordering::SeqCst) > reads_before_retry,
                "SDK_SOURCE_CANCELLED_CLEANUP_MUST_RECONFIRM_ITS_DURABLE_RECEIPT"
            );
            assert_eq!(case.settlement(), Some(Settlement::EngineStopped));
            assert_eq!(source.upgrade().unwrap().requests.borrow().len(), 1);
            case.unstarted_pending();
            let request = case.store.attempts.lock().unwrap()[0].0.clone();
            assert!(
                case.store
                    .attempts
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(stored, receipt)| stored == &request && receipt == &original)
            );
            assert!(
                gate.acknowledged
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(receipt, outcome)| receipt == &original
                        && *outcome == Settlement::EngineStopped)
            );
            drop(client);
            drop(host);
            assert!(source.upgrade().is_none());
            recover_pending_once(&case);
        }
    }
    mod live_exact_recovery {
        use super::*;
        use futures_util::task::AtomicWaker;

        struct ReplayRequest {
            binding: WorkerBinding,
            clock: Arc<dyn Clock>,
            request: ClaimRequest,
            calls: AtomicUsize,
        }
        #[async_trait(?Send)]
        impl QueuedClaimSource for ReplayRequest {
            async fn next_request(
                &self,
                binding: &WorkerBinding,
                clock: &dyn Clock,
            ) -> Result<ClaimRequest, HandoffError> {
                assert_eq!(binding, &self.binding);
                assert!(std::ptr::eq(clock, self.clock.as_ref()));
                assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
                Ok(self.request.clone())
            }
        }

        struct HeldProvider {
            inner: Arc<OwnedProvider>,
            live: AtomicUsize,
            release: AtomicBool,
            ready: AtomicWaker,
        }
        #[async_trait]
        impl StreamProvider for HeldProvider {
            async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
                let stream = self.inner.stream(request).await?;
                assert_eq!(self.live.fetch_add(1, Ordering::SeqCst), 0);
                let _held = HeldReply(&self.live);
                futures_util::future::poll_fn(|cx| {
                    self.ready.register(cx.waker());
                    if self.release.load(Ordering::SeqCst) {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
                Ok(stream)
            }
            async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
                self.inner.models().await
            }
        }

        #[test]
        fn stale_source_shutdown_does_not_stop_a_live_worker_recovered_from_its_exact_request() {
            let case = Case::new(ReplyFault::Lose);
            let (mut stale_host, stale_client, stale_source) = case.registered();
            assert!(
                bounded(stale_host.drive_next()).is_err(),
                "first durable claim reply is genuinely unavailable"
            );
            let claim = case.store.original_claim();
            assert_eq!(case.settlement(), None);
            assert_eq!(case.store.native.check(&claim), Ok(()));
            assert_eq!(stale_host.stats().active_workers, 0);
            case.unstarted_pending();
            let original_request = stale_source.upgrade().unwrap().requests.borrow()[0].clone();
            assert_eq!(case.store.attempts.lock().unwrap()[0].0, original_request);
            assert!(matches!(
                stale_host.unregister(&case.id),
                Err(SessionHostError::Scheduler(SchedulerError::Busy))
            ));

            let held = Arc::new(HeldProvider {
                inner: case.owned.clone(),
                live: AtomicUsize::new(0),
                release: AtomicBool::new(false),
                ready: AtomicWaker::new(),
            });
            let recovering_system = system(
                &case.fixture,
                held.clone(),
                case.clock.clone(),
                case.files.clone(),
            );
            let recovery = Rc::new(ReplayRequest {
                binding: WorkerBinding {
                    session: case.id.clone(),
                    journal: JournalId::new(case.id.as_str()).unwrap(),
                },
                clock: case.clock.clone(),
                request: original_request.clone(),
                calls: AtomicUsize::new(0),
            });
            let mut live_host = QueuedSessionHost::new(bounds());
            let live_client = bounded(recovering_system.register_queued(
                &live_host,
                case.capability(),
                recovery.clone(),
            ))
            .unwrap();
            assert_eq!(bounded(live_client.reconnect()).unwrap(), case.accepted);
            assert_eq!(bounded(live_host.rescan()).unwrap().queued_scopes, 1);
            let mut driving = Box::pin(live_host.drive_next());
            let deadline = Instant::now() + Duration::from_secs(15);
            while held.live.load(Ordering::SeqCst) != 1 {
                assert!(
                    driving
                        .as_mut()
                        .poll(&mut Context::from_waker(noop_waker_ref()))
                        .is_pending()
                );
                assert!(
                    Instant::now() < deadline,
                    "exact-request recovery must reach its actual held provider"
                );
            }
            drop(driving);
            assert_eq!(held.live.load(Ordering::SeqCst), 1);
            assert_eq!(
                case.store.starts.load(Ordering::SeqCst),
                1,
                "the recovered existing worker really started once"
            );
            assert_eq!(case.provider.calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                case.owned.probes.load(Ordering::SeqCst),
                1,
                "actual provider proved retained native writer Busy"
            );
            assert_eq!(recovery.calls.load(Ordering::SeqCst), 1);
            assert_eq!(case.store.native.check(&claim), Ok(()));
            assert_eq!(case.settlement(), None);
            assert!(
                case.store
                    .attempts
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(request, receipt)| request == &original_request && receipt == &claim),
                "both real hosts recovered the same native invocation, not a forged or successor claim"
            );
            let active = bounded(case.intake.reconnect()).unwrap();
            assert!(active.open_turn().is_some());
            assert_eq!(active.inputs().len(), 1);
            assert_eq!(active.inputs()[0].input.id, case.input);
            assert_eq!(active.inputs()[0].disposition, InputDisposition::Placed);
            let canonical_before = canonical_state(&case.fixture, &case.id);
            let workspace_before = witness(&case.fixture.workspace());
            let models_before = case.provider.models.load(Ordering::SeqCst);
            println!("SDK_LIVE_EXACT_RECOVERY_REAL_START_PROVIDER_AND_NATIVE_BUSY_VERIFIED");
            let stale_shutdown = bounded(stale_host.shutdown());
            assert_eq!(
                case.settlement(),
                None,
                "SDK_STALE_SOURCE_CLEANUP_MUST_NOT_STOP_A_LIVE_RECOVERED_INVOCATION"
            );
            assert!(
                stale_shutdown.is_err(),
                "a stale source must retain unresolved recovery while the real owner runs"
            );
            assert_eq!(case.store.native.check(&claim), Ok(()));
            assert_eq!(held.live.load(Ordering::SeqCst), 1);
            assert!(stale_source.upgrade().is_some());
            assert_eq!(stale_host.stats().registered_scopes, 1);
            assert_eq!(stale_source.upgrade().unwrap().requests.borrow().len(), 1);
            assert_eq!(case.provider.models.load(Ordering::SeqCst), models_before);
            assert_eq!(bounded(case.intake.reconnect()).unwrap(), active);
            assert_eq!(canonical_state(&case.fixture, &case.id), canonical_before);
            assert_eq!(witness(&case.fixture.workspace()), workspace_before);

            held.release.store(true, Ordering::SeqCst);
            held.ready.wake();
            let completed = bounded(live_host.drive_next()).unwrap().unwrap();
            assert_eq!(completed.settlement, Settlement::Completed);
            assert_eq!(case.settlement(), Some(Settlement::Completed));
            assert_eq!(held.live.load(Ordering::SeqCst), 0);
            case.completed_once();
            bounded(stale_host.shutdown()).unwrap();
            assert_eq!(
                case.settlement(),
                Some(Settlement::Completed),
                "late cleanup may acknowledge the real outcome, never overwrite it"
            );
            assert_eq!(stale_source.upgrade().unwrap().requests.borrow().len(), 1);
            assert_eq!(recovery.calls.load(Ordering::SeqCst), 1);
            case.completed_once();
            bounded(live_host.shutdown()).unwrap();
            drop(stale_client);
            drop(stale_host);
            assert!(stale_source.upgrade().is_none());
            drop(live_client);
        }
    }
}

mod recorded_read_fresh_process {
    use super::*;
    use std::io::Write;
    use std::process::{Child, Command, Stdio};
    use trogonai_harness_acp::worker_handoff::WorkerInbox;
    use trogonai_harness_agent::portable_journal::Journal;
    use trogonai_harness_host::handoff::HandoffStore;
    use trogonai_harness_host::journal::JournalEpoch;
    use trogonai_harness_types::PersistedToolStatus;

    const ROLE: &str = "TROGONAI_SDK_RECORDED_READ_ROLE";
    const ROOT: &str = "TROGONAI_SDK_RECORDED_READ_ROOT";
    const INPUT: &str = "recorded-read-input";
    const PROMPT: &str = "Read uncertain.txt once and continue the retained conversation.";
    const CALL: &str = "recorded-safe-read";
    const CONTENT: &str = "actual uncertain read boundary";
    const FINAL: &str = "continued-with-the-recorded-read";
    const MARKER: &str = "SDK_RECORDED_READ_CHILD_VERIFIED";

    struct Reader {
        resume: bool,
        calls: AtomicUsize,
        reached: AtomicBool,
    }
    #[async_trait]
    impl StreamProvider for Reader {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            let index = self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(request.model.as_str(), "gpt-4");
            assert!(
                !request
                    .tools
                    .iter()
                    .any(|tool| matches!(tool.name.as_str(), "write_file" | "edit_file" | "shell"))
            );
            if !self.resume && index == 0 {
                let call = ToolCall::local(
                    ToolCallId::new(CALL).unwrap(),
                    ToolName::new("read_file").unwrap(),
                    r#"{"path":"uncertain.txt"}"#.to_owned(),
                );
                return Ok(Box::pin(futures_util::stream::iter([
                    Ok(StreamEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }),
                    Ok(StreamEvent::ToolArguments {
                        id: call.id.clone(),
                        chunk: call.arguments_json.clone(),
                    }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ])));
            }
            assert_eq!(
                index,
                usize::from(!self.resume),
                "no duplicate provider continuation"
            );
            let calls = request
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::Assistant { tool_calls, .. } => Some(
                        tool_calls
                            .iter()
                            .filter(|call| call.id.as_str() == CALL)
                            .count(),
                    ),
                    _ => None,
                })
                .sum::<usize>();
            assert_eq!(calls, 1);
            let answers = request.messages.iter().filter(|message| matches!(message,
                Message::ToolResult { tool_call_id, tool_name, content, status: ToolStatus::Success, .. }
                if tool_call_id.as_str() == CALL && tool_name.as_str() == "read_file" && content.contains(CONTENT)
            )).count();
            assert_eq!(
                answers, 1,
                "fresh provider receives the exact recorded successful read"
            );
            if self.resume {
                return Ok(text(FINAL));
            }
            self.reached.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
            unreachable!()
        }
        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    fn proof(fixture: &Fixture) -> PathBuf {
        fixture.0.join("recorded-read-proof.json")
    }
    fn load_proof(fixture: &Fixture) -> serde_json::Value {
        let path = proof(fixture);
        assert!(std::fs::metadata(&path).unwrap().len() <= 1024 * 1024);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }
    fn request(value: &serde_json::Value) -> ClaimRequest {
        ClaimRequest {
            journal_id: JournalId::new(value["journal"].as_str().unwrap()).unwrap(),
            worker: WorkerId::new(value["worker"].as_str().unwrap()).unwrap(),
            predecessor: value["predecessor"]
                .as_u64()
                .map(|epoch| JournalEpoch::new(std::num::NonZeroU64::new(epoch).unwrap())),
            deadline: UnixMillis::new(value["deadline"].as_i64().unwrap()),
            recovery_limit: RecoveryLimit::new(value["recovery_limit"].as_u64().unwrap() as usize)
                .unwrap(),
        }
    }
    fn record(fixture: &Fixture, ambiguous: bool) {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let files = Arc::new(CaptureFiles::new(fixture.workspace()));
        let original = Arc::new(Mutex::new(None));
        let id = completed_base(fixture, clock.clone(), files.clone(), original);
        let baseline = canonical_state(fixture, &id);
        let store = journal(fixture, clock.clone());
        let reader = Arc::new(Reader {
            resume: false,
            calls: AtomicUsize::new(0),
            reached: AtomicBool::new(false),
        });
        let configured = system(fixture, reader.clone(), clock.clone(), files.clone());
        let capability = || {
            trogonai::JournalCapability::admitted(
                id.clone(),
                JournalId::new(id.as_str()).unwrap(),
                store.clone(),
            )
        };
        let intake = bounded(configured.intake(&id, capability())).unwrap();
        let _ =
            bounded(intake.enqueue(trogonai::QueuedInputId::new(INPUT).unwrap(), PROMPT)).unwrap();
        let acknowledged = bounded(intake.reconnect()).unwrap();
        assert_eq!(acknowledged.pending_inputs().count(), 1);
        assert_eq!(
            acknowledged
                .pending_inputs()
                .next()
                .unwrap()
                .input
                .id
                .as_str(),
            INPUT
        );
        let claims = Claims::new(&id, clock);
        let mut host = QueuedSessionHost::new(bounds());
        let _client =
            bounded(configured.register_queued(&host, capability(), claims.clone())).unwrap();
        if ambiguous {
            files.enabled.store(true, Ordering::SeqCst);
        }
        assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 1);
        let mut driving = Box::pin(host.drive_next());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            assert!(
                driving
                    .as_mut()
                    .poll(&mut Context::from_waker(noop_waker_ref()))
                    .is_pending()
            );
            if if ambiguous {
                files.entered.load(Ordering::SeqCst) == 1
            } else {
                reader.reached.load(Ordering::SeqCst)
            } {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "actual read must reach the selected durable boundary"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let native_request = claims.requests.borrow()[0].clone();
        let actual_claim = bounded(store.claim(native_request.clone())).unwrap();
        assert_eq!(store.check(&actual_claim), Ok(()));
        assert_eq!(bounded(store.settlement(&actual_claim)).unwrap(), None);
        let journal = bounded(Journal::open(
            store.clone(),
            JournalId::new(id.as_str()).unwrap(),
        ))
        .unwrap();
        let open = journal.state().open_turn().unwrap();
        assert_eq!(open.ambiguous_calls().count(), usize::from(ambiguous));
        if ambiguous {
            assert_eq!(open.ambiguous_calls().next().unwrap().id.as_str(), CALL);
        }
        let checkpoint = open.resume_checkpoint();
        let results = checkpoint
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .filter(|result| result.call.as_str() == CALL)
            .collect::<Vec<_>>();
        if !ambiguous {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].status, PersistedToolStatus::Success);
            assert!(results[0].output.contains(CONTENT));
        }
        assert_eq!(
            journal
                .state()
                .inputs()
                .iter()
                .filter(|accepted| accepted.input.id.as_str() == INPUT)
                .count(),
            1
        );
        assert_eq!(
            reader.calls.load(Ordering::SeqCst),
            if ambiguous { 1 } else { 2 }
        );
        let raw = bounded(store.load(&JournalId::new(id.as_str()).unwrap(), LoadBounds::default()))
            .unwrap();
        let saved = serde_json::json!({
            "id": id.as_str(), "ambiguous": ambiguous, "claim_epoch": actual_claim.epoch().get(),
            "journal_load": { "epoch": raw.cursor.epoch.get(), "sequence": raw.cursor.sequence.get(), "snapshot": raw.snapshot, "events": raw.events },
            "checkpoint": trogonai_harness_session::durable_state_codec::recovery_checkpoint_json(&checkpoint),
            "baseline_history": baseline.history.turns().iter().map(trogonai_harness_session::durable_turn::durable_turn_json).collect::<Vec<_>>(),
            "canonical_recovery_checkpoint": canonical_state(fixture, &id).recovery_checkpoint.is_some(),
            "request": { "journal": native_request.journal_id.as_str(), "worker": native_request.worker.as_str(), "predecessor": native_request.predecessor.map(|epoch| epoch.get()), "deadline": native_request.deadline.as_millis(), "recovery_limit": native_request.recovery_limit.get() },
        });
        let bytes = serde_json::to_vec(&saved).unwrap();
        assert!(bytes.len() <= 1024 * 1024);
        std::fs::write(proof(fixture), bytes).unwrap();
        println!("{MARKER}");
        std::io::stdout().flush().unwrap();
        // Terminate at the confirmed boundary without normal shutdown or Drop.
        std::process::exit(0);
    }

    struct Successor {
        binding: WorkerBinding,
        clock: Arc<dyn Clock>,
        predecessor: JournalEpoch,
        calls: AtomicUsize,
    }
    #[async_trait(?Send)]
    impl QueuedClaimSource for Successor {
        async fn next_request(
            &self,
            binding: &WorkerBinding,
            clock: &dyn Clock,
        ) -> Result<ClaimRequest, HandoffError> {
            assert_eq!(binding, &self.binding);
            assert!(std::ptr::eq(clock, self.clock.as_ref()));
            assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
            Ok(ClaimRequest {
                journal_id: binding.journal.clone(),
                worker: WorkerId::new("fresh-process-recorded-read-owner").unwrap(),
                predecessor: Some(self.predecessor),
                deadline: UnixMillis::from_system_time(clock.now() + Duration::from_secs(60))
                    .unwrap(),
                recovery_limit: RecoveryLimit::new(4).unwrap(),
            })
        }
    }
    fn resume(fixture: &Fixture, ambiguous: bool) {
        let saved = load_proof(fixture);
        assert_eq!(saved["ambiguous"].as_bool(), Some(ambiguous));
        let id = SessionId::new(saved["id"].as_str().unwrap()).unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let store = journal(fixture, clock.clone());
        let journal_id = JournalId::new(id.as_str()).unwrap();
        let original = bounded(store.claim(request(&saved["request"]))).unwrap();
        assert_eq!(
            original.epoch().get(),
            saved["claim_epoch"].as_u64().unwrap()
        );
        let observed = bounded(Journal::open(store.clone(), journal_id.clone())).unwrap();
        let open = observed.state().open_turn().unwrap();
        assert_eq!(open.ambiguous_calls().count(), usize::from(ambiguous));
        if ambiguous {
            assert_eq!(open.ambiguous_calls().next().unwrap().id.as_str(), CALL);
        }
        assert_eq!(
            trogonai_harness_session::durable_state_codec::recovery_checkpoint_json(
                &open.resume_checkpoint()
            ),
            saved["checkpoint"]
        );
        let raw = bounded(store.load(&journal_id, LoadBounds::default())).unwrap();
        assert_eq!(
            serde_json::json!({ "epoch": raw.cursor.epoch.get(), "sequence": raw.cursor.sequence.get(), "snapshot": raw.snapshot, "events": raw.events }),
            saved["journal_load"]
        );
        let inbox = WorkerInbox::new(store.clone(), journal_id.clone());
        assert_eq!(
            bounded(inbox.enqueue(trogonai::QueuedInputId::new(INPUT).unwrap(), PROMPT, &[]))
                .unwrap()
                .as_str(),
            INPUT
        );
        assert_eq!(
            bounded(store.load(&journal_id, LoadBounds::default())).unwrap(),
            raw,
            "same acknowledged input retry appends nothing across processes"
        );
        assert!(matches!(
            bounded(inbox.enqueue(
                trogonai::QueuedInputId::new(INPUT).unwrap(),
                "different content",
                &[]
            )),
            Err(trogonai_harness_agent::portable_journal::JournalError::Invalid)
        ));
        assert_eq!(
            bounded(store.load(&journal_id, LoadBounds::default())).unwrap(),
            raw
        );
        let reader = Arc::new(Reader {
            resume: true,
            calls: AtomicUsize::new(0),
            reached: AtomicBool::new(false),
        });
        let files = Arc::new(CaptureFiles::new(fixture.workspace()));
        let configured = system(fixture, reader.clone(), clock.clone(), files.clone());
        let mut host = QueuedSessionHost::new(bounds());
        let claims = Rc::new(Successor {
            binding: WorkerBinding {
                session: id.clone(),
                journal: journal_id.clone(),
            },
            clock,
            predecessor: original.epoch(),
            calls: AtomicUsize::new(0),
        });
        let capability =
            trogonai::JournalCapability::admitted(id.clone(), journal_id.clone(), store.clone());
        let canonical_before = witness(&fixture.state());
        let workspace_before = witness(&fixture.workspace());
        println!("SDK_RECORDED_READ_NATIVE_FRESH_PROCESS_PREMISE_VERIFIED");
        let registration =
            bounded(configured.register_queued_read_resume(&host, capability, claims.clone()));
        if ambiguous {
            assert!(
                matches!(
                    registration,
                    Err(Error::Queue(trogonai::QueueError::InvalidState))
                ),
                "SDK_RECORDED_READ_AMBIGUOUS_INTENT_MUST_REFUSE_BEFORE_NEW_CLAIM"
            );
            assert_eq!(claims.calls.load(Ordering::SeqCst), 0);
            assert_eq!(witness(&fixture.state()), canonical_before);
            assert_eq!(witness(&fixture.workspace()), workspace_before);
            assert_eq!(reader.calls.load(Ordering::SeqCst), 0);
            assert_eq!(
                bounded(store.load(&journal_id, LoadBounds::default())).unwrap(),
                raw
            );
            println!("{MARKER}");
            return;
        }
        let _client = match registration {
            Ok(client) => client,
            Err(Error::NotImplemented("queued recorded-read resume")) => panic!(
                "SDK_RECORDED_READ_RESUME_CAPABILITY_MUST_EXIST_AFTER_REAL_NATIVE_CHECKPOINT"
            ),
            Err(error) => panic!("recorded-read resume setup/other refusal: {error}"),
        };
        assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 1);
        let completion = bounded(host.drive_next()).unwrap().unwrap();
        assert_eq!(completion.settlement, Settlement::Completed);
        assert_eq!(claims.calls.load(Ordering::SeqCst), 1);
        assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
        assert!(matches!(store.check(&original), Err(HandoffError::Fenced)));
        let restored = bounded(Journal::open(store.clone(), journal_id)).unwrap();
        assert!(restored.state().open_turn().is_none());
        assert_eq!(
            restored
                .state()
                .inputs()
                .iter()
                .filter(|accepted| accepted.input.id.as_str() == INPUT
                    && accepted.disposition == InputDisposition::Placed)
                .count(),
            1
        );
        let history = restored
            .state()
            .history()
            .iter()
            .map(trogonai_harness_session::durable_turn::durable_turn_json)
            .collect::<Vec<_>>();
        let baseline = saved["baseline_history"].as_array().unwrap();
        assert!(history.starts_with(baseline));
        assert_eq!(history.len(), baseline.len() + 1);
        assert_eq!(
            restored.state().history().last().unwrap().assistant_text(),
            Some(FINAL)
        );
        assert_eq!(
            canonical_state(fixture, &id).history.turns(),
            restored.state().history()
        );
        let mut host = host;
        bounded(host.shutdown()).unwrap();
        println!("{MARKER}");
    }

    #[test]
    #[ignore = "owned child selected by recorded-read persistence tests"]
    fn child() {
        let fixture = Fixture(PathBuf::from(std::env::var_os(ROOT).unwrap()));
        match std::env::var(ROLE).unwrap().as_str() {
            "record" => record(&fixture, false),
            "ambiguous" => record(&fixture, true),
            "resume" => resume(&fixture, false),
            "refuse" => resume(&fixture, true),
            _ => panic!("unknown owned child role"),
        }
        std::mem::forget(fixture);
    }
    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn run_child(fixture: &Fixture, role: &str) {
        let output = fixture.0.join(format!("recorded-read-{role}.log"));
        let file = std::fs::File::create(&output).unwrap();
        let mut child = OwnedChild(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "recorded_read_fresh_process::child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(ROOT, &fixture.0)
                .env(ROLE, role)
                .env_remove("TROGONAI_AGENT_HOME")
                .stdin(Stdio::null())
                .stdout(file.try_clone().unwrap())
                .stderr(file)
                .current_dir(&fixture.0)
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "existing60second owned child bound"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(std::fs::metadata(&output).unwrap().len() <= 1024 * 1024);
        let text = std::fs::read_to_string(output).unwrap();
        print!("{text}");
        assert!(status.success(), "owned recorded-read child failed: {text}");
        assert!(text.contains(MARKER));
    }
    #[test]
    fn fresh_process_resumes_only_the_original_fully_recorded_read() {
        let fixture = Fixture::new();
        run_child(&fixture, "record");
        std::fs::remove_file(fixture.workspace().join("uncertain.txt")).unwrap();
        run_child(&fixture, "resume");
    }
    #[test]
    fn fresh_process_refuses_an_authentic_read_intent_without_a_recorded_result() {
        let fixture = Fixture::new();
        run_child(&fixture, "ambiguous");
        run_child(&fixture, "refuse");
    }
}
