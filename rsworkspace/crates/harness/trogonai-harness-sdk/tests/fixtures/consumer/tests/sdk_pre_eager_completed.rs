//! Completed SDK reopen must reject hidden physical pending work before repair.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::task::noop_waker_ref;
use trogonai::provider::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai::{Error, ModelId, SessionId, SessionReopenError, System};
use trogonai_harness_host::private_state::{LeafName, PrivateStore};
use trogonai_harness_host::{CancelToken, Tracer};
use trogonai_harness_host_native::{BlockingTimer, SystemClock, SystemEntropy};
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::child_store::{
    ManagedChildKind, ManagedName, Mode as ChildMode, SessionChildCapability,
};
use trogonai_harness_session::conversation_event::{
    ConversationEvent, append_history_turn_conversation_events, decode_conversation_envelope,
};
use trogonai_harness_session::conversation_replay::load_conversation_archive_from_text;
use trogonai_harness_session::conversation_writer::ConversationWriter;
use trogonai_harness_session::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::{EVENTS_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::native_embed::NativeEmbedSessionStore;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::{
    ArtifactHandle, AssistantHistoryTurn, ContentHash, ContextHistoryCut, HistoryTurn,
    PersistedToolResult, PersistedToolStatus, ToolCall, ToolCallId, ToolName, UnixMillis, UserTurn,
};
use trogonai_native::LocalHost;

const BODY_BYTES: usize = 8192;
static NEXT: AtomicUsize = AtomicUsize::new(0);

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
            "existing10second public operation bound"
        );
        std::thread::sleep(Duration::from_millis(5));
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
fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences::new(ModelId::new("gpt-4").unwrap())
}
#[derive(Debug)]
struct Settings;
#[async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}
fn read_turn(id: &str, byte: char) -> HistoryTurn {
    let call = ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"fixture.txt"}"#.to_owned(),
    );
    let result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        byte.to_string().repeat(BODY_BYTES),
    );
    let mut turn = AssistantHistoryTurn::new(
        UserTurn::new("Retain this native fixture read"),
        "Read complete.",
    );
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    HistoryTurn::from(turn)
}
fn encoded(state: &DurableSessionState) -> Vec<u8> {
    let mut bytes = String::new();
    encode_state(&mut bytes, state).unwrap();
    bytes.into_bytes()
}

struct Fixture {
    root: PathBuf,
    native: NativeEmbedSessionStore,
    id: SessionId,
    admitted: DurableSessionState,
    admitted_revision: ContentHash,
}
impl Fixture {
    fn workspace(&self) -> PathBuf {
        self.root.join("workspace")
    }
    fn state_root(&self) -> PathBuf {
        self.root.join("state")
    }

    fn new(settled: bool) -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "trogonai-sdk-pre-eager-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        private_directory(&root);
        private_directory(&root.join("workspace"));
        private_directory(&root.join("state"));
        std::fs::write(root.join("workspace/fixture.txt"), "native fixture source").unwrap();
        let workspace = WorkspaceRoot::new(root.join("workspace").to_str().unwrap()).unwrap();
        let directory =
            trogonai_harness_host_native::private_state::open_private_dir(&root.join("state"))
                .unwrap();
        let store = SessionStore::new(
            SessionsRoot::over(
                PrivateStore::new(directory),
                root.join("state"),
                OpenMode::Writable,
            ),
            workspace.clone(),
            Arc::new(Settings),
        );
        let native = NativeEmbedSessionStore::new(
            store,
            Arc::new(SystemClock::new()),
            Arc::new(BlockingTimer),
            CancelToken::new(),
            Arc::new(Tracer::disabled()),
        );
        let entropy = SystemEntropy::open().unwrap();
        let mut host = native.host();
        host.entropy = &entropy;
        let id = SessionId::new("sdk-hidden-pending").unwrap();
        let mut base = DurableSessionState::new(
            id.clone(),
            workspace,
            UnixMillis::from_system_time(host.clock.now()).unwrap(),
            preferences(),
        );
        let mut writer = bounded(native.session_store().root().start_conversation_session(
            base.clone(),
            &Options::default(),
            &host,
        ))
        .unwrap();
        let capability = bounded(SessionChildCapability::init(
            writer.store().handle().clone(),
            "/session",
            ChildMode::Writable,
        ))
        .unwrap();
        writer.install_child_capability(capability);
        let mut completed = vec![read_turn("read-first", 'x'), read_turn("read-second", 'y')];
        for turn in &mut completed {
            bounded(writer.prepare_history_turn_for_commit(turn)).unwrap();
        }
        let mut pending = read_turn("pending-read", 'z');
        bounded(writer.prepare_history_turn_for_commit(&mut pending)).unwrap();
        base.history = DurableHistory::new(completed);
        bounded(writer.commit_durable_state_replacement(base.clone(), base.updated_at.as_millis()))
            .unwrap();
        drop(writer);
        let summary = trogonai_harness_session::compaction::build_compacted_summary_turn(
            None,
            base.history.turns(),
        );
        assert_eq!(summary.removed_turn_count, 2);
        assert_eq!(summary.compaction_count, 1);
        assert!(!summary.legacy.root_user_messages_complete);
        assert!(!summary.legacy.permission_feedback_complete);
        let mut completed_value = base.clone();
        completed_value
            .history
            .push(HistoryTurn::CompactedSummary(summary.clone()));
        assert!(completed_value.history.start_context_at(2));
        let owner = bounded(native.session_store().root().open_writable_session_dir(
            &id,
            Options::default().session_lock_deadline,
            &host,
        ))
        .unwrap();
        let file = bounded(
            owner
                .store()
                .handle()
                .open_existing_child_file(&LeafName::new(EVENTS_FILE).unwrap()),
        )
        .unwrap()
        .unwrap();
        let mut archive = bounded(ConversationWriter::open(file)).unwrap();
        let mut frames = Vec::new();
        append_history_turn_conversation_events(&mut frames, &pending).unwrap();
        let terminal = frames.pop().unwrap();
        assert!(matches!(terminal, ConversationEvent::TurnCompleted(_)));
        for event in frames {
            bounded(archive.append(base.updated_at.as_millis(), event)).unwrap();
        }
        assert!(archive.turn_open());
        bounded(archive.append_context_compaction(
            base.updated_at.as_millis(),
            summary,
            None,
            Some(ContextHistoryCut {
                turns: 2,
                ..Default::default()
            }),
        ))
        .unwrap();
        assert!(archive.turn_open());
        if settled {
            bounded(archive.append(base.updated_at.as_millis(), terminal)).unwrap();
        }
        assert_eq!(archive.turn_open(), !settled);
        drop(archive);
        drop(owner);
        let metadata: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("state").join(id.as_str()).join("session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(metadata["schema_version"], 7);
        assert!(metadata.get("read_projection").is_none());
        let physical =
            std::fs::read(root.join("state").join(id.as_str()).join(EVENTS_FILE)).unwrap();
        assert!(physical.len() < MAX_SESSION_BYTES);
        let mut pending_results = 0;
        for line in std::str::from_utf8(&physical)
            .unwrap()
            .split_inclusive('\n')
        {
            assert!(!line.contains("read_projection"));
            let frame = decode_conversation_envelope(line).unwrap();
            if let ConversationEvent::ToolResult(result) = frame.event {
                assert_eq!(usize::try_from(result.stored_bytes).unwrap(), BODY_BYTES);
                if result.call_id == "pending-read" {
                    pending_results += 1;
                }
            }
        }
        assert_eq!(pending_results, 1);
        let loaded = bounded(native.load_encoded(&id)).unwrap().unwrap();
        assert!(loaded.value.len() < MAX_SESSION_BYTES);
        assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
        let admitted = decode_state(
            std::str::from_utf8(&loaded.value).unwrap(),
            DecodeLimits {
                max_history_turns: MAX_SESSION_BYTES,
                max_value_bytes: MAX_SESSION_BYTES,
            },
        )
        .unwrap();
        assert_eq!(admitted.id, id);
        assert_eq!(admitted.workspace_root, base.workspace_root);
        assert_eq!(admitted.preferences, preferences());
        assert!(admitted.recovery_checkpoint.is_none());
        assert_eq!(admitted.history.context_start(), 2);
        if settled {
            assert_eq!(admitted.history.turns().len(), 4);
            assert!(
                admitted
                    .history
                    .turns()
                    .starts_with(completed_value.history.turns())
            );
        } else {
            assert_eq!(admitted, completed_value);
            assert_eq!(loaded.value, encoded(&completed_value));
        }
        let mut prospective = admitted.clone();
        let mut turns = load_conversation_archive_from_text(
            std::str::from_utf8(&physical).unwrap(),
            u64::try_from(physical.len()).unwrap(),
            true,
        )
        .unwrap();
        assert_eq!(turns.len(), 4);
        assert!(matches!(turns[2], HistoryTurn::CompactedSummary(_)));
        let directory = bounded(native.session_store().open_session_dir(&id)).unwrap();
        let mut capability = bounded(SessionChildCapability::init(
            directory,
            "/session",
            ChildMode::ReadOnly,
        ))
        .unwrap();
        let mut bodies = 0usize;
        for turn in &mut turns {
            if let Some(execution) = turn.execution_mut() {
                for result in execution
                    .tool_steps
                    .iter_mut()
                    .flat_map(|step| &mut step.tool_results)
                {
                    assert_eq!(result.memory.stored_output_bytes(), BODY_BYTES);
                    let handle = result.memory.output().handle().unwrap();
                    let file = bounded(capability.open_file_read_only(
                        ManagedChildKind::ToolResults,
                        &ManagedName::new(handle).unwrap(),
                    ))
                    .unwrap();
                    let body = bounded(file.read_to_end(BODY_BYTES)).unwrap();
                    assert_eq!(body.len(), BODY_BYTES);
                    assert!(
                        ArtifactHandle::new(handle, ".txt")
                            .unwrap()
                            .matches_digest(&ContentHash::of(&body))
                    );
                    bodies = bodies.checked_add(body.len()).unwrap();
                    result.output = String::from_utf8(body).unwrap();
                }
            }
        }
        assert_eq!(bodies, 3 * BODY_BYTES);
        assert!(bodies < MAX_SESSION_BYTES);
        prospective.history = DurableHistory::restored(turns, 2).unwrap();
        assert!(encoded(&prospective).len() < MAX_SESSION_BYTES);
        drop(capability);
        Self {
            root,
            native,
            id,
            admitted,
            admitted_revision: loaded.revision,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("retained pre-eager SDK fixture: {}", self.root.display());
        } else {
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Node {
    directory: bool,
    bytes: Vec<u8>,
    readonly: bool,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u32, u32, u32, u64, u64, u64, i64, i64, i64, i64),
}
fn witness(root: &Path) -> BTreeMap<PathBuf, Node> {
    fn walk(root: &Path, path: &Path, total: &mut usize, out: &mut BTreeMap<PathBuf, Node>) {
        let stat = std::fs::symlink_metadata(path).unwrap();
        assert!(!stat.file_type().is_symlink() && (stat.is_dir() || stat.is_file()));
        let bytes = if stat.is_file() {
            assert!(stat.len() <= 16 * 1024 * 1024);
            *total = total
                .checked_add(usize::try_from(stat.len()).unwrap())
                .unwrap();
            assert!(*total <= 32 * 1024 * 1024);
            std::fs::read(path).unwrap()
        } else {
            Vec::new()
        };
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (
                stat.mode(),
                stat.uid(),
                stat.gid(),
                stat.dev(),
                stat.ino(),
                stat.nlink(),
                stat.mtime(),
                stat.mtime_nsec(),
                stat.ctime(),
                stat.ctime_nsec(),
            )
        };
        out.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            Node {
                directory: stat.is_dir(),
                bytes,
                readonly: stat.permissions().readonly(),
                modified: stat.modified().unwrap(),
                #[cfg(unix)]
                identity,
            },
        );
        if stat.is_dir() {
            for child in std::fs::read_dir(path).unwrap() {
                walk(root, &child.unwrap().path(), total, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut 0, &mut out);
    out
}
fn assert_unchanged(fixture: &Fixture, before: BTreeMap<PathBuf, Node>) {
    let after = witness(&fixture.state_root());
    let events = PathBuf::from(fixture.id.as_str()).join(EVENTS_FILE);
    assert!(
        after[&events].bytes == before[&events].bytes,
        "SDK_PRE_EAGER_EXPECTED_UNCHANGED_EVENT_BYTES"
    );
    #[cfg(unix)]
    let after = {
        let mut normalized = after;
        let old = before.get(Path::new(fixture.id.as_str())).unwrap();
        let current = normalized.get_mut(Path::new(fixture.id.as_str())).unwrap();
        assert!(old.directory && current.directory);
        assert_eq!(old.identity.0 & 0o7777, 0o700);
        assert_eq!(current.identity.0 & 0o7777, 0o700);
        // Writable admission reapplies 0700 before checking the session lock.
        current.identity.8 = old.identity.8;
        current.identity.9 = old.identity.9;
        normalized
    };
    assert_eq!(after, before);
}

#[derive(Default)]
struct Provider {
    streams: AtomicUsize,
    models: AtomicUsize,
}
#[async_trait]
impl StreamProvider for Provider {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.streams.fetch_add(1, Ordering::SeqCst);
        Err(ProviderError::BadRequest(
            "reopen must not dispatch a provider".to_owned(),
        ))
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.models.fetch_add(1, Ordering::SeqCst);
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}
fn system(fixture: &Fixture, provider: Arc<Provider>) -> System {
    System::builder()
        .host(
            LocalHost::durable_read_only(fixture.workspace(), fixture.state_root())
                .unwrap()
                .profile()
                .unwrap(),
        )
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider)
        .build()
        .unwrap()
}

#[test]
fn sdk_completed_reopen_refuses_hidden_under_budget_pending_work_without_normalizing_it() {
    let fixture = Fixture::new(false);
    assert_eq!(fixture.admitted.history.turns().len(), 3);
    let before = witness(&fixture.state_root());
    let workspace_before = witness(&fixture.workspace());
    let provider = Arc::new(Provider::default());
    let system = system(&fixture, provider.clone());
    println!("SDK_PRE_EAGER_HIDDEN_PENDING_BELOW_BUDGET_AND_COMPLETED_VALUE_VERIFIED");
    let result = bounded(system.reopen(&fixture.id));
    println!(
        "SDK_PRE_EAGER_CALLBACK_COUNTS streams={} models={}",
        provider.streams.load(Ordering::SeqCst),
        provider.models.load(Ordering::SeqCst)
    );
    assert_unchanged(&fixture, before);
    assert_eq!(witness(&fixture.workspace()), workspace_before);
    assert!(matches!(
        result,
        Err(Error::Reopen(SessionReopenError::InvalidState))
    ));
    assert_eq!(provider.streams.load(Ordering::SeqCst), 0);
    assert_eq!(provider.models.load(Ordering::SeqCst), 0);
}

#[test]
fn sdk_completed_reopen_accepts_the_paired_settled_compacted_native_archive() {
    let fixture = Fixture::new(true);
    assert_eq!(fixture.admitted.history.turns().len(), 4);
    let before = witness(&fixture.state_root());
    let workspace_before = witness(&fixture.workspace());
    let provider = Arc::new(Provider::default());
    let system = system(&fixture, provider.clone());
    println!("SDK_PRE_EAGER_PAIRED_SETTLED_BELOW_BUDGET_AND_CONTEXT_VERIFIED");
    let session = bounded(system.reopen(&fixture.id))
        .expect("paired supported completed archive must reopen");
    assert_eq!(session.id(), &fixture.id);
    drop(session);
    assert_unchanged(&fixture, before);
    assert_eq!(witness(&fixture.workspace()), workspace_before);
    assert_eq!(provider.streams.load(Ordering::SeqCst), 0);
    assert_eq!(provider.models.load(Ordering::SeqCst), 0);
    let loaded = bounded(fixture.native.load_encoded(&fixture.id))
        .unwrap()
        .unwrap();
    assert_eq!(loaded.revision, fixture.admitted_revision);
    let actual = decode_state(
        std::str::from_utf8(&loaded.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(actual, fixture.admitted);
}
