//! Canonical native writer exclusion before provider or tool work.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::task::noop_waker_ref;
use futures_util::{Stream, StreamExt};
use trogonai::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest,
    StreamEvent, StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai::{
    Error, ModelId, Prompt, RequestId, Session, SessionEvent, SessionId, SessionReopenError,
    StopReason, System, TurnPresentationOutcome,
};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Tracer};
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_sdk_external_consumer_acceptance::typed_prompt;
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
use trogonai_native::LocalHost;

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
            "trogonai-sdk-writer-exclusion-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        private_directory(&root);
        private_directory(&root.join("workspace"));
        private_directory(&root.join("state"));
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
            eprintln!("retained writer-exclusion fixture: {}", self.0.display());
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

fn system(fixture: &Fixture, provider: Arc<Provider>) -> System {
    System::builder()
        .host(
            LocalHost::durable_read_only(fixture.workspace(), fixture.state())
                .unwrap()
                .profile()
                .unwrap(),
        )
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

fn refused_before_effects(system: &System, id: &SessionId) -> Vec<trogonai::EventEnvelope> {
    let session = match bounded(system.reopen(id)) {
        Ok(session) => session,
        Err(Error::Reopen(SessionReopenError::Unavailable)) => return Vec::new(),
        Err(error) => panic!("unexpected canonical refusal category: {error}"),
    };
    let mut run = match bounded(session.start(Prompt::identified(
        RequestId::new("blocked-canonical-writer").unwrap(),
        SECOND,
    ))) {
        Ok(run) => run,
        Err(Error::Busy | Error::Runtime(_)) => return Vec::new(),
        Err(error) => panic!("unexpected start refusal category: {error}"),
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut events = Vec::new();
    while let Some(event) = bounded(run.next()) {
        assert!(events.len() < 512 && Instant::now() < deadline);
        events.push(event.unwrap());
    }
    match bounded(run.finish()) {
        Ok(outcome) => assert_eq!(outcome.outcome, TurnPresentationOutcome::Failed),
        Err(Error::Runtime(_)) => {}
        Err(error) => panic!("unexpected terminal refusal category: {error}"),
    }
    events
}

#[test]
fn held_native_canonical_owner_excludes_sdk_effects_and_release_allows_real_continuation() {
    let fixture = Fixture::new();
    let original = Arc::new(Mutex::new(None));
    let first = Provider::new(Mode::Create, original.clone());
    let initial_system = system(&fixture, first.clone());
    let session = bounded(initial_system.open()).unwrap();
    let id = session.id().clone();
    let events = complete(&session, "canonical-owner-create", FIRST, FIRST_FINAL);
    assert_eq!(first.calls.load(Ordering::SeqCst), 2);
    assert_eq!(events.iter().filter(|event| matches!(&event.event, SessionEvent::ToolFinished { call_id, result: Some(result), .. }
        if call_id.as_str() == "canonical-read" && result.contains(SENTINEL))).count(), 1);
    drop((session, initial_system));
    let native = native(&fixture);
    let loaded = bounded(native.load_encoded(&id)).unwrap().unwrap();
    assert!(loaded.value.len() <= MAX_SESSION_BYTES);
    let original_revision = loaded.revision;
    let canonical = decode_state(
        std::str::from_utf8(&loaded.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(canonical.id, id);
    assert_eq!(canonical.history.turns().len(), 1);
    assert!(canonical.recovery_checkpoint.is_none());
    assert_eq!(
        canonical.workspace_root.as_path(),
        fixture.workspace().as_path()
    );
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    let options = Options::default();
    let host = native.host();
    let owner = bounded(native.session_store().root().open_writable_session_dir(
        &id,
        options.session_lock_deadline,
        &host,
    ))
    .unwrap();
    assert_eq!(owner.session_id(), &id);
    assert!(!owner.is_parked());
    let denied = bounded(native.session_store().root().open_writable_session_dir(
        &id,
        options.session_lock_deadline,
        &host,
    ));
    assert!(matches!(
        denied,
        Err(SessionResumeError::Lock(SessionLockError::Busy))
    ));
    let canonical_before = witness(&fixture.state());
    let workspace_before = witness(&fixture.workspace());
    let blocked = Provider::new(Mode::Blocked, original.clone());
    let blocked_system = system(&fixture, blocked.clone());
    println!("SDK_WRITER_EXCLUSION_REAL_NATIVE_OWNER_AND_COMPLETED_BASE_VERIFIED");
    let events = refused_before_effects(&blocked_system, &id);
    assert_eq!(
        blocked.calls.load(Ordering::SeqCst),
        0,
        "native owner must exclude provider dispatch before effects"
    );
    assert_eq!(
        blocked.models.load(Ordering::SeqCst),
        0,
        "native owner must exclude provider catalog effects"
    );
    assert!(!events.iter().any(|event| matches!(
        event.event,
        SessionEvent::ToolStarted { .. } | SessionEvent::ToolFinished { .. }
    )));
    let canonical_after = witness(&fixture.state());
    #[cfg(unix)]
    let canonical_after = {
        let mut normalized = canonical_after;
        let before = canonical_before.get(Path::new(id.as_str())).unwrap();
        let after = normalized.get_mut(Path::new(id.as_str())).unwrap();
        assert!(before.directory && after.directory);
        assert_eq!(before.identity.0 & 0o7777, 0o700);
        assert_eq!(after.identity.0 & 0o7777, 0o700);
        // Writable admission reapplies 0700 before checking the lock.
        after.identity.8 = before.identity.8;
        after.identity.9 = before.identity.9;
        normalized
    };
    assert_eq!(canonical_after, canonical_before);
    assert_eq!(witness(&fixture.workspace()), workspace_before);
    assert!(!owner.is_parked());
    drop((blocked_system, owner));
    let released = bounded(native.session_store().root().open_writable_session_dir(
        &id,
        options.session_lock_deadline,
        &host,
    ))
    .unwrap();
    assert!(!released.is_parked());
    drop(released);
    let continuing = Provider::new(Mode::Continue, original);
    let continuing_system = system(&fixture, continuing.clone());
    let resumed = bounded(continuing_system.reopen(&id)).unwrap();
    assert_eq!(resumed.id(), &id);
    let events = complete(
        &resumed,
        "canonical-owner-after-release",
        SECOND,
        SECOND_FINAL,
    );
    assert_eq!(continuing.calls.load(Ordering::SeqCst), 1);
    assert!(!events.iter().any(|event| matches!(
        event.event,
        SessionEvent::ToolStarted { .. } | SessionEvent::ToolFinished { .. }
    )));
    assert!(!fixture.workspace().join("proof.txt").exists());
    let loaded = bounded(native.load_encoded(&id)).unwrap().unwrap();
    assert!(loaded.value.len() <= MAX_SESSION_BYTES);
    let after = decode_state(
        std::str::from_utf8(&loaded.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(after.id, id);
    assert_eq!(after.history.turns().len(), 2);
    assert!(after.history.turns().starts_with(canonical.history.turns()));
    assert!(after.recovery_checkpoint.is_none());
    assert_ne!(loaded.revision, original_revision);
}

struct PendingCall<'a>(&'a AtomicUsize);
impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct PendingProvider {
    entered: AtomicUsize,
    active: AtomicUsize,
    original: Arc<Mutex<Option<Vec<Message>>>>,
}

#[async_trait]
impl StreamProvider for PendingProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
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
        assert_eq!(messages.len(), 6);
        {
            let original = self.original.lock().unwrap();
            assert_eq!(
                messages[..3],
                original.as_ref().unwrap().iter().collect::<Vec<_>>()
            );
        }
        assert_eq!(messages[4], &Message::User {
            content: "Session file evidence from previous tool execution. Re-read stale paths before relying on exact contents:\n- action=read status=success path=proof.txt model_view=full tool=read_file".to_owned(), images: Vec::new(),
        });
        assert!(
            matches!(messages[3], Message::Assistant { content: Some(content), tool_calls, .. } if content == FIRST_FINAL && tool_calls.is_empty())
        );
        assert!(
            matches!(messages[5], Message::User { content, images } if typed_prompt(content) == SECOND && images.is_empty())
        );
        assert_eq!(self.active.fetch_add(1, Ordering::SeqCst), 0);
        let _call = PendingCall(&self.active);
        assert_eq!(self.entered.fetch_add(1, Ordering::SeqCst), 0);
        std::future::pending::<Result<EventStream, ProviderError>>().await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

#[test]
fn an_actual_pending_sdk_provider_retains_native_writer_until_cancelled_runtime_is_dropped() {
    let fixture = Fixture::new();
    let original = Arc::new(Mutex::new(None));
    let first = Provider::new(Mode::Create, original.clone());
    let initial_system = system(&fixture, first.clone());
    let initial = bounded(initial_system.open()).unwrap();
    let id = initial.id().clone();
    let events = complete(&initial, "writer-lifetime-create", FIRST, FIRST_FINAL);
    assert_eq!(first.calls.load(Ordering::SeqCst), 2);
    assert_eq!(events.iter().filter(|event| matches!(&event.event, SessionEvent::ToolFinished { call_id, result: Some(result), .. }
        if call_id.as_str() == "canonical-read" && result.contains(SENTINEL))).count(), 1);
    drop((initial, initial_system));
    let native = native(&fixture);
    let completed = bounded(native.load_encoded(&id)).unwrap().unwrap();
    assert!(completed.value.len() <= MAX_SESSION_BYTES);
    let canonical = decode_state(
        std::str::from_utf8(&completed.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(canonical.id, id);
    assert_eq!(canonical.history.turns().len(), 1);
    assert!(canonical.recovery_checkpoint.is_none());
    assert_eq!(
        canonical.workspace_root.as_path(),
        fixture.workspace().as_path()
    );
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    let workspace_before = witness(&fixture.workspace());
    let provider = Arc::new(PendingProvider {
        entered: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        original,
    });
    let pending_system = System::builder()
        .host(
            LocalHost::durable_read_only(fixture.workspace(), fixture.state())
                .unwrap()
                .profile()
                .unwrap(),
        )
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();
    let session = bounded(pending_system.reopen(&id)).unwrap();
    assert_eq!(session.id(), &id);
    assert_eq!(provider.entered.load(Ordering::SeqCst), 0);
    let cancel = session.cancellation_handle().unwrap();
    let mut run = bounded(session.start(Prompt::identified(
        RequestId::new("writer-lifetime-pending").unwrap(),
        SECOND,
    )))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut events = Vec::new();
    while provider.entered.load(Ordering::SeqCst) == 0 {
        assert!(events.len() < 512 && Instant::now() < deadline);
        match Pin::new(&mut run).poll_next(&mut Context::from_waker(noop_waker_ref())) {
            Poll::Ready(Some(event)) => events.push(event.unwrap()),
            Poll::Ready(None) => panic!("actual provider was never entered"),
            Poll::Pending => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    assert_eq!(provider.entered.load(Ordering::SeqCst), 1);
    assert_eq!(provider.active.load(Ordering::SeqCst), 1);
    assert!(!events.iter().any(|event| matches!(
        event.event,
        SessionEvent::ToolStarted { .. } | SessionEvent::ToolFinished { .. }
    )));
    let checkpointed = bounded(native.load_encoded(&id)).unwrap().unwrap();
    assert!(checkpointed.value.len() <= MAX_SESSION_BYTES);
    let pending_state = decode_state(
        std::str::from_utf8(&checkpointed.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(pending_state.id, id);
    assert_eq!(pending_state.history, canonical.history);
    let checkpoint = pending_state
        .recovery_checkpoint
        .as_ref()
        .expect("actual pre-provider checkpoint was durably committed");
    assert_eq!(checkpoint.user.text, SECOND);
    assert!(checkpoint.execution.tool_steps.is_empty());
    println!("SDK_WRITER_LIFETIME_ACTUAL_PROVIDER_AND_DURABLE_CHECKPOINT_VERIFIED");
    let options = Options::default();
    let host = native.host();
    let excluded = match bounded(native.session_store().root().open_writable_session_dir(
        &id,
        options.session_lock_deadline,
        &host,
    )) {
        Err(SessionResumeError::Lock(SessionLockError::Busy)) => true,
        Ok(contender) => {
            assert_eq!(contender.session_id(), &id);
            assert!(!contender.is_parked());
            drop(contender);
            false
        }
        Err(error) => panic!("unexpected native lifetime contention category: {error}"),
    };
    assert_eq!(provider.entered.load(Ordering::SeqCst), 1);
    assert_eq!(provider.active.load(Ordering::SeqCst), 1);
    assert_eq!(witness(&fixture.workspace()), workspace_before);
    cancel.cancel();
    while let Some(event) = bounded(run.next()) {
        assert!(events.len() < 512 && Instant::now() < deadline);
        events.push(event.unwrap());
    }
    let outcome = bounded(run.finish()).unwrap();
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Interrupted);
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(provider.entered.load(Ordering::SeqCst), 1);
    assert_eq!(provider.active.load(Ordering::SeqCst), 0);
    assert!(!events.iter().any(|event| matches!(
        event.event,
        SessionEvent::ToolStarted { .. } | SessionEvent::ToolFinished { .. }
    )));
    assert_eq!(witness(&fixture.workspace()), workspace_before);
    drop((session, pending_system, cancel));
    let released = bounded(native.session_store().root().open_writable_session_dir(
        &id,
        options.session_lock_deadline,
        &host,
    ))
    .unwrap();
    assert_eq!(released.session_id(), &id);
    assert!(!released.is_parked());
    drop(released);
    assert!(!fixture.workspace().join("proof.txt").exists());
    println!("SDK_WRITER_LIFETIME_CANCELLED_RUNTIME_RELEASED_REAL_NATIVE_OWNER");
    assert!(
        excluded,
        "SDK_WRITER_LIFETIME_EXPECTED_NATIVE_BUSY_DURING_PROVIDER"
    );
}
