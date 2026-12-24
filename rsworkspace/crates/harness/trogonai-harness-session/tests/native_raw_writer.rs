//! A raw writer retains native exclusion from exact admission until final drop.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::task::{Context, Waker};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::counting::CountingPrivateDir;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{LeafName, Mode, PrivateDirHandle, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy};
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::conversation_event::{ConversationEvent, decode_conversation_envelope};
use trogonai_harness_session::conversation_storage::import_legacy_snapshot_state;
use trogonai_harness_session::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log::WritableSessionDir;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::log_markers::SESSION_LOCK_FILE;
use trogonai_harness_session::log_markers::{AUTHORITY_INTENT_FILE, EVENTS_FILE, MANIFEST_FILE};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::migration::load_schema_v3_read_only;
use trogonai_harness_session::native_embed::{NativeEmbedSessionStore, NativeEmbedSessionStoreError, NativeRawWriter};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store_types::{MAX_SESSION_BYTES, ResumeOptions};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::{
    ArtifactHandle, AssistantHistoryTurn, ContentHash, HistoryTurn, ModelId, PersistedToolResult, PersistedToolStatus,
    Profile, SessionId, ToolCallId, ToolName, UnixMillis, UserTurn,
};

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap())
}

struct Counter(AtomicU8);

impl Entropy for Counter {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

struct Harness {
    home: Arc<MemoryPrivateDir>,
    sessions: Arc<MemoryPrivateDir>,
    store: SessionStore,
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Counter,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    async fn new() -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let sessions = home
            .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
        let root = SessionsRoot::from_home(home.as_ref(), "/home/fixture", OpenMode::Writable)
            .await
            .unwrap();
        let store = SessionStore::new(root, WorkspaceRoot::new("/workspace").unwrap(), Arc::new(Settings));
        let fixed = FixedClock::new();
        Self {
            home,
            sessions,
            store,
            clock: Arc::new(fixed.clone()),
            timer: FixedTimer::on(fixed),
            entropy: Counter(AtomicU8::new(1)),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    async fn raw(&self) -> (NativeEmbedSessionStore, Arc<AtomicUsize>) {
        self.raw_in("/workspace").await
    }

    async fn raw_in(&self, workspace: &str) -> (NativeEmbedSessionStore, Arc<AtomicUsize>) {
        let counted = CountingPrivateDir::wrap(self.home.clone());
        let root = SessionsRoot::from_home(counted.as_ref(), "/home/fixture", OpenMode::Writable)
            .await
            .unwrap();
        let store = SessionStore::new(root, WorkspaceRoot::new(workspace).unwrap(), Arc::new(Settings));
        let opens = Arc::new(AtomicUsize::new(0));
        let seen = opens.clone();
        counted.on_open(move |path| {
            if path.as_str().contains("/tool-results/") {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        });
        (
            NativeEmbedSessionStore::new(
                store,
                self.clock.clone(),
                Arc::new(self.timer.clone()),
                CancelToken::new(),
                Arc::new(Tracer::disabled()),
            ),
            opens,
        )
    }

    fn directory(&self, id: &SessionId) -> Arc<MemoryPrivateDir> {
        self.sessions.dir(id.as_str()).unwrap()
    }

    async fn seed_legacy(&self, target_encoded: Option<usize>, lengths: [usize; 2]) -> (DurableSessionState, Vec<u8>) {
        let initial = state();
        let mut writer = self
            .store
            .root()
            .start_conversation_session(initial.clone(), &Options::default(), &self.host())
            .await
            .unwrap();
        let capability = SessionChildCapability::init(writer.store().handle().clone(), "/session", ChildMode::Writable)
            .await
            .unwrap();
        writer.install_child_capability(capability);
        let mut lengths = lengths;
        let mut prepared = None;
        for _ in 0..4 {
            assert!(
                lengths
                    .iter()
                    .all(|length| *length > 4096 && *length < MAX_SESSION_BYTES)
            );
            let mut next = state_with_lengths(lengths);
            for turn in next.history.turns_mut() {
                writer.prepare_history_turn_for_commit(turn).await.unwrap();
            }
            let bytes = encoded(&next);
            if let Some(target) = target_encoded
                && bytes.len() != target
            {
                lengths[1] = if bytes.len() < target {
                    lengths[1].checked_add(target - bytes.len()).unwrap()
                } else {
                    lengths[1].checked_sub(bytes.len() - target).unwrap()
                };
                continue;
            }
            prepared = Some(next);
            break;
        }
        let next = prepared.expect("fixture must establish its exact encoded-size premise");
        writer
            .commit_durable_state_replacement(next.clone(), next.updated_at.as_millis())
            .await
            .unwrap();
        drop(writer);

        let metadata = self.directory(&next.id).read("session.json").unwrap();
        let metadata: serde_json::Value = serde_json::from_slice(&metadata).unwrap();
        assert_eq!(metadata["schema_version"], 7);
        let archive = self.directory(&next.id).read("events.jsonl").unwrap();
        assert!(archive.len() < MAX_SESSION_BYTES);
        let mut stored = Vec::new();
        for line in std::str::from_utf8(&archive).unwrap().split_inclusive('\n') {
            let envelope = decode_conversation_envelope(line).unwrap();
            assert_ne!(envelope.schema_version, 5);
            if let ConversationEvent::ToolResult(result) = envelope.event {
                stored.push(result);
            }
        }
        assert_eq!(stored.len(), 2);
        let directory = self.store.open_session_dir(&next.id).await.unwrap();
        let mut capability = SessionChildCapability::init(directory, "/session", ChildMode::ReadOnly)
            .await
            .unwrap();
        for (index, descriptor) in stored.iter().enumerate() {
            let expected = &next.history.turns()[index].execution().unwrap().tool_steps[0].tool_results[0];
            let artifact = ArtifactHandle::new(descriptor.artifact_ref.clone(), ".txt").unwrap();
            assert!(artifact.matches_digest(&ContentHash::of(expected.output.as_bytes())));
            assert_eq!(usize::try_from(descriptor.stored_bytes).unwrap(), expected.output.len());
            let file = capability
                .open_file_read_only(
                    ManagedChildKind::ToolResults,
                    &ManagedName::new(descriptor.artifact_ref.clone()).unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                file.read_to_end(expected.output.len()).await.unwrap(),
                expected.output.as_bytes()
            );
        }

        let expected = encoded(&next);
        let decoded = decode_state(std::str::from_utf8(&expected).unwrap(), DecodeLimits::default()).unwrap();
        assert_eq!(decoded.history, next.history);
        if let Some(target) = target_encoded {
            assert_eq!(expected.len(), target);
        }
        (next, expected)
    }
}

fn state() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("raw-budget-fixture").unwrap(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(10),
        preferences(),
    )
}

fn read_turn(id: &str, byte: char, length: usize) -> HistoryTurn {
    let call = ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("read_file").unwrap(),
        serde_json::json!({"path":"example.rs"}).to_string(),
    );
    let result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        byte.to_string().repeat(length),
    );
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("Read example.rs"), "Read complete.");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    HistoryTurn::from(turn)
}

fn state_with_lengths(lengths: [usize; 2]) -> DurableSessionState {
    let mut next = state();
    next.updated_at = UnixMillis::new(30);
    next.history = DurableHistory::new(vec![
        read_turn("read-first", 'x', lengths[0]),
        read_turn("read-second", 'y', lengths[1]),
    ]);
    next
}

fn encoded(state: &DurableSessionState) -> Vec<u8> {
    let mut value = String::new();
    encode_state(&mut value, state).unwrap();
    value.into_bytes()
}

fn snapshot(directory: &MemoryPrivateDir) -> BTreeMap<String, Vec<u8>> {
    fn visit(directory: &MemoryPrivateDir, prefix: &str, files: &mut BTreeMap<String, Vec<u8>>) {
        for name in directory.names() {
            let path = format!("{prefix}{name}");
            if let Some(child) = directory.dir(&name) {
                files.insert(format!("{path}/"), Vec::new());
                visit(child.as_ref(), &format!("{path}/"), files);
            } else {
                files.insert(path, directory.read(&name).unwrap());
            }
        }
    }
    let mut files = BTreeMap::new();
    visit(directory, "", &mut files);
    files
}

struct NoRepair;

#[async_trait::async_trait(?Send)]
impl trogonai_harness_session::resume::LegacyImageRepair for NoRepair {
    async fn capture(
        &self,
        _: &std::path::Path,
        _: &trogonai_harness_types::chat::ImageAttachment,
    ) -> Result<trogonai_harness_types::chat::ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        Err(trogonai_harness_images::SnapshotUnavailableError)
    }
    async fn discard(&self, _: &str) {}
}

fn harness_wait(harness: &Harness) -> trogonai_harness_session::latest_publish::HeldCommitWait {
    trogonai_harness_session::latest_publish::HeldCommitWait {
        within: std::time::Duration::from_secs(2),
        clock: harness.clock.clone(),
        timer: Arc::new(harness.timer.clone()),
        cancel: harness.cancel.clone(),
    }
}

fn assert_refused(
    result: Result<NativeRawWriter, NativeEmbedSessionStoreError>,
    expected: NativeEmbedSessionStoreError,
) {
    match result {
        Err(actual) => assert_eq!(actual, expected),
        Ok(_) => panic!("retained raw admission accepted a refused fixture"),
    }
}

async fn assert_busy(harness: &Harness, id: &SessionId) {
    let result = harness
        .store
        .root()
        .open_writable_session_dir(id, Duration::ZERO, &harness.host())
        .await;
    assert!(matches!(
        result,
        Err(trogonai_harness_session::writable::SessionResumeError::Lock(
            trogonai_harness_session::log::SessionLockError::Busy
        ))
    ));
}

async fn assert_released(harness: &Harness, id: &SessionId) {
    let owner = harness
        .store
        .root()
        .open_writable_session_dir(id, Duration::ZERO, &harness.host())
        .await
        .expect("final raw owner drop must release native exclusion");
    let lease = owner.writer_lease().unwrap();
    assert_eq!(lease.with_writer(|| ()), Some(()));
    drop(owner);
    assert!(lease.with_writer(|| ()).is_none());
    let successor = harness
        .store
        .root()
        .open_writable_session_dir(id, Duration::ZERO, &harness.host())
        .await
        .unwrap();
    assert!(!lease.same_generation(&successor.writer_lease().unwrap()));
}

#[test]
fn raw_owner_load_commit_and_activity_keep_one_native_acquisition_until_drop() {
    block_on(async {
        let harness = Harness::new().await;
        let (raw, _) = harness.raw().await;
        let initial = state();
        let revision = raw.commit_encoded(&encoded(&initial), None).await.unwrap();
        let before = raw.load_encoded(&initial.id).await.unwrap().unwrap();
        assert_eq!(before.revision, revision);
        let mut writer = raw
            .open_raw_writer(&initial.id, &revision)
            .await
            .expect("RAW_WRITER_EXPECTED_EXISTING_CAPABILITY");
        assert_eq!(writer.load().await.unwrap(), before);
        writer.confirm_active().await.unwrap();
        assert_busy(&harness, &initial.id).await;
        let mut next = initial.clone();
        next.updated_at = UnixMillis::new(11);
        let published = writer.commit(&encoded(&next), &revision).await.unwrap();
        assert_ne!(published, revision);
        let loaded = writer.load().await.unwrap();
        assert_eq!(loaded.value, encoded(&next));
        assert_eq!(loaded.revision, published);
        writer.confirm_active().await.unwrap();
        assert_busy(&harness, &initial.id).await;
        drop(writer);
        assert_released(&harness, &initial.id).await;
        assert_eq!(raw.load_encoded(&initial.id).await.unwrap().unwrap(), loaded);
    });
}

#[test]
fn raw_create_transfers_one_owner_for_plain_and_projected_state_without_reopening() {
    block_on(async {
        for projected in [false, true] {
            let harness = Harness::new().await;
            let counted = CountingPrivateDir::wrap(harness.home.clone());
            assert!(counted.stat().await.unwrap().is_private_dir());
            let acquisitions = Arc::new(AtomicUsize::new(0));
            let seen = acquisitions.clone();
            counted.on_open(move |path| {
                if path.as_str().ends_with("/session.lock") {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
            });
            let root = SessionsRoot::from_home(counted.as_ref(), "/home/fixture", OpenMode::Writable)
                .await
                .unwrap();
            let raw = NativeEmbedSessionStore::new(
                SessionStore::new(root, WorkspaceRoot::new("/workspace").unwrap(), Arc::new(Settings)),
                harness.clock.clone(),
                Arc::new(harness.timer.clone()),
                harness.cancel.clone(),
                harness.tracer.clone(),
            );
            let mut initial = state();
            if projected {
                let mut turn = read_turn("denied-read", 'x', 0);
                let result = &mut turn.execution_mut().unwrap().tool_steps[0].tool_results[0];
                result.status = PersistedToolStatus::Denied;
                result.permission_feedback = vec!["Permission denied".to_owned()];
                initial.history = DurableHistory::new(vec![turn]);
                initial.updated_at = UnixMillis::new(30);
            }
            let mut writer = raw
                .create_raw_writer(&encoded(&initial))
                .await
                .expect("RAW_WRITER_EXPECTED_FRESH_CAPABILITY");
            assert_eq!(acquisitions.load(Ordering::SeqCst), 1);
            let first = writer.load().await.unwrap();
            assert_eq!(first.value, encoded(&initial));
            assert_eq!(first.revision, ContentHash::of(&first.value));
            writer.confirm_active().await.unwrap();
            assert_busy(&harness, &initial.id).await;
            let mut next = initial.clone();
            next.updated_at = UnixMillis::new(31);
            writer.commit(&encoded(&next), &first.revision).await.unwrap();
            assert_eq!(acquisitions.load(Ordering::SeqCst), 1);
            assert_busy(&harness, &initial.id).await;
            drop(writer);
            assert_released(&harness, &initial.id).await;
            let before = snapshot(harness.home.as_ref());
            assert_refused(
                raw.create_raw_writer(&encoded(&initial)).await,
                NativeEmbedSessionStoreError::RevisionConflict,
            );
            assert_eq!(snapshot(harness.home.as_ref()), before);
        }
    });
}

#[test]
fn raw_stale_revision_refuses_before_workspace_resume_can_publish() {
    block_on(async {
        let harness = Harness::new().await;
        let (raw, _) = harness.raw().await;
        let initial = state();
        let stale = raw.commit_encoded(&encoded(&initial), None).await.unwrap();
        let mut changed = initial.clone();
        changed.updated_at = UnixMillis::new(12);
        let current = raw.commit_encoded(&encoded(&changed), Some(&stale)).await.unwrap();
        assert_ne!(current, stale);
        let (relocated, _) = harness.raw_in("/relocated").await;
        let before = snapshot(harness.home.as_ref());
        assert_refused(
            relocated.open_raw_writer(&initial.id, &stale).await,
            NativeEmbedSessionStoreError::RevisionConflict,
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        let exact = raw.load_encoded(&initial.id).await.unwrap().unwrap();
        assert_eq!(exact.value, encoded(&changed));
        assert_eq!(exact.revision, current);
        let mut writer = relocated
            .open_raw_writer(&initial.id, &current)
            .await
            .expect("exact revision must admit the real workspace-rebind control");
        writer.confirm_active().await.unwrap();
        let relocated_state = decode_state(
            std::str::from_utf8(&writer.load().await.unwrap().value).unwrap(),
            DecodeLimits::default(),
        )
        .unwrap();
        assert_eq!(
            relocated_state.workspace_root,
            WorkspaceRoot::new("/relocated").unwrap()
        );
        assert_ne!(snapshot(harness.home.as_ref()), before);
        assert_busy(&harness, &initial.id).await;
    });
}

#[test]
fn raw_commit_conflict_poison_retains_exclusion_until_final_drop() {
    block_on(async {
        let harness = Harness::new().await;
        let (raw, _) = harness.raw().await;
        let initial = state();
        let revision = raw.commit_encoded(&encoded(&initial), None).await.unwrap();
        let mut writer = raw.open_raw_writer(&initial.id, &revision).await.unwrap();
        let mut next = initial.clone();
        next.updated_at = UnixMillis::new(11);
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            writer
                .commit(&encoded(&next), &ContentHash::of(b"stale raw revision"))
                .await,
            Err(NativeEmbedSessionStoreError::RevisionConflict),
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        assert_eq!(
            writer.confirm_active().await,
            Err(NativeEmbedSessionStoreError::Unavailable)
        );
        assert_eq!(writer.load().await, Err(NativeEmbedSessionStoreError::Unavailable));
        assert_eq!(
            writer.commit(&encoded(&next), &revision).await,
            Err(NativeEmbedSessionStoreError::Unavailable)
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        assert_busy(&harness, &initial.id).await;
        drop(writer);
        assert_released(&harness, &initial.id).await;
        assert_eq!(raw.load_encoded(&initial.id).await.unwrap().unwrap().revision, revision);
    });
}

#[test]
fn raw_uncertain_commit_stops_activity_while_the_native_lock_remains_held() {
    block_on(async {
        let harness = Harness::new().await;
        let (raw, _) = harness.raw().await;
        let initial = state();
        let revision = raw.commit_encoded(&encoded(&initial), None).await.unwrap();
        let mut writer = raw.open_raw_writer(&initial.id, &revision).await.unwrap();
        let mut next = initial.clone();
        next.updated_at = UnixMillis::new(11);
        harness.home.faults().fail_file_sync();
        assert_eq!(
            writer.commit(&encoded(&next), &revision).await,
            Err(NativeEmbedSessionStoreError::Unavailable)
        );
        harness.home.faults().heal();
        assert_eq!(
            writer.confirm_active().await,
            Err(NativeEmbedSessionStoreError::Unavailable)
        );
        assert_eq!(writer.load().await, Err(NativeEmbedSessionStoreError::Unavailable));
        assert_busy(&harness, &initial.id).await;
        drop(writer);
        assert_released(&harness, &initial.id).await;
    });
}

#[test]
fn raw_owner_admits_exact_whole_state_boundaries_and_refuses_the_next_byte() {
    block_on(async {
        assert_eq!(MAX_SESSION_BYTES, 512 * 1024);
        for target in [MAX_SESSION_BYTES - 1, MAX_SESSION_BYTES, MAX_SESSION_BYTES + 1] {
            let harness = Harness::new().await;
            let initial = target / 2 - 16 * 1024;
            let (native, expected) = harness.seed_legacy(Some(target), [initial, initial]).await;
            let revision = ContentHash::of(&expected);
            let (raw, opens) = harness.raw().await;
            let before = snapshot(harness.home.as_ref());
            let result = raw.open_raw_writer(&native.id, &revision).await;
            if target > MAX_SESSION_BYTES {
                assert_refused(result, NativeEmbedSessionStoreError::TooLarge);
            } else {
                let mut writer = result.expect("RAW_WRITER_EXPECTED_WITHIN_BOUND_CAPABILITY");
                let loaded = writer.load().await.unwrap();
                assert_eq!(loaded.value, expected);
                assert_eq!(loaded.revision, revision);
                writer.confirm_active().await.unwrap();
                assert!(opens.load(Ordering::SeqCst) >= 2);
                assert_busy(&harness, &native.id).await;
            }
            assert_eq!(snapshot(harness.home.as_ref()), before);
        }
    });
}

#[test]
fn raw_owner_refuses_aggregate_bodies_before_opening_them() {
    block_on(async {
        let harness = Harness::new().await;
        let each = MAX_SESSION_BYTES / 2 + 1;
        let (native, expected) = harness.seed_legacy(None, [each, each]).await;
        assert!(expected.len() > MAX_SESSION_BYTES);
        let (raw, opens) = harness.raw().await;
        let before = snapshot(harness.home.as_ref());
        assert_refused(
            raw.open_raw_writer(&native.id, &ContentHash::of(&expected)).await,
            NativeEmbedSessionStoreError::TooLarge,
        );
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn raw_owner_bounds_pending_legacy_turn_before_resume_appends_interrupted() {
    block_on(async {
        let harness = Harness::new().await;
        let (initial, initial_bytes) = harness.seed_legacy(None, [8192, 8192]).await;
        assert!(initial_bytes.len() < MAX_SESSION_BYTES);
        let summary = trogonai_harness_session::compaction::build_compacted_summary_turn(None, initial.history.turns());
        assert_eq!(summary.removed_turn_count, 2);
        assert_eq!(summary.compaction_count, 1);
        assert!(!summary.legacy.root_user_messages_complete);
        assert!(!summary.legacy.permission_feedback_complete);
        let mut expected_state = initial.clone();
        let mut expected_turns = initial.history.turns().to_vec();
        expected_turns.push(HistoryTurn::CompactedSummary(summary.clone()));
        expected_state.history = DurableHistory::new(expected_turns);
        assert!(expected_state.history.start_context_at(2));
        let expected = encoded(&expected_state);
        assert!(expected.len() < MAX_SESSION_BYTES);
        let decoded = decode_state(std::str::from_utf8(&expected).unwrap(), DecodeLimits::default()).unwrap();
        assert_eq!(decoded, expected_state);
        let revision = ContentHash::of(&expected);
        let mut pending = read_turn("pending-read", 'z', MAX_SESSION_BYTES + 1);
        let mut prepared = harness
            .store
            .resume_for_write(
                &initial.id,
                &ResumeOptions::default(),
                &NoRepair,
                &harness_wait(&harness),
                &harness.host(),
            )
            .await
            .unwrap();
        prepared.prepare_history_turn_for_commit(&mut pending).await.unwrap();
        drop(prepared);
        let owner = harness
            .store
            .root()
            .open_writable_session_dir(&initial.id, std::time::Duration::from_secs(2), &harness.host())
            .await
            .unwrap();
        let result = &pending.execution().unwrap().tool_steps[0].tool_results[0];
        assert_eq!(result.memory.stored_output_bytes(), MAX_SESSION_BYTES + 1);
        assert!(!result.memory.was_truncated());
        let handle = result.memory.output().handle().unwrap();
        let artifact = ArtifactHandle::new(handle, ".txt").unwrap();
        assert!(artifact.matches_digest(&ContentHash::of(result.output.as_bytes())));
        let mut capability =
            SessionChildCapability::init(owner.store().handle().clone(), "/session", ChildMode::ReadOnly)
                .await
                .unwrap();
        let body = capability
            .open_file_read_only(ManagedChildKind::ToolResults, &ManagedName::new(handle).unwrap())
            .await
            .unwrap();
        assert_eq!(
            body.read_to_end(MAX_SESSION_BYTES + 1).await.unwrap(),
            result.output.as_bytes()
        );
        drop(body);
        drop(capability);
        let events =
            trogonai_harness_host::private_state::LeafName::new(trogonai_harness_session::log_markers::EVENTS_FILE)
                .unwrap();
        let file = owner
            .store()
            .handle()
            .open_existing_child_file(&events)
            .await
            .unwrap()
            .unwrap();
        let mut journal = trogonai_harness_session::conversation_writer::ConversationWriter::open(file)
            .await
            .unwrap();
        let mut frames = Vec::new();
        trogonai_harness_session::conversation_event::append_history_turn_conversation_events(&mut frames, &pending)
            .unwrap();
        assert!(matches!(frames.pop(), Some(ConversationEvent::TurnCompleted(_))));
        for event in frames {
            journal.append(initial.updated_at.as_millis(), event).await.unwrap();
        }
        assert!(journal.turn_open());
        journal
            .append_context_compaction(
                initial.updated_at.as_millis(),
                summary,
                None,
                Some(trogonai_harness_types::ContextHistoryCut {
                    turns: 2,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        assert!(journal.turn_open());
        let checkpoint_seq = journal.last_seq();
        drop(journal);
        drop(owner);
        let archive = harness.directory(&initial.id).read("events.jsonl").unwrap();
        let mut last = None;
        let mut pending_descriptors = 0;
        for line in std::str::from_utf8(&archive).unwrap().split_inclusive('\n') {
            assert!(!line.contains("read_projection"));
            let envelope = decode_conversation_envelope(line).unwrap();
            assert_ne!(envelope.schema_version, 5);
            if let ConversationEvent::ToolResult(descriptor) = &envelope.event
                && descriptor.call_id == "pending-read"
            {
                pending_descriptors += 1;
                assert_eq!(descriptor.artifact_ref.as_str(), handle);
                assert_eq!(usize::try_from(descriptor.stored_bytes).unwrap(), MAX_SESSION_BYTES + 1);
            }
            last = Some(envelope);
        }
        assert_eq!(pending_descriptors, 1);
        let last = last.unwrap();
        assert_eq!(last.seq, checkpoint_seq);
        let ConversationEvent::ContextCheckpoint(checkpoint) = last.event else {
            panic!("pending legacy fixture must retain a real context checkpoint");
        };
        assert!(checkpoint.covers_through_seq < checkpoint_seq);
        let metadata = harness.directory(&initial.id).read("session.json").unwrap();
        let metadata: serde_json::Value = serde_json::from_slice(&metadata).unwrap();
        assert_eq!(metadata["schema_version"], 7);
        let (raw_control, _) = harness.raw().await;
        let current = raw_control.load_encoded(&initial.id).await.unwrap().unwrap();
        assert_eq!(current.value, expected);
        assert_eq!(current.revision, revision);
        let (raw, opens) = harness.raw().await;
        let before = snapshot(harness.home.as_ref());
        assert_refused(
            raw.open_raw_writer(&initial.id, &revision).await,
            NativeEmbedSessionStoreError::TooLarge,
        );
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn raw_owner_bounds_compaction_prepared_growth_before_resume_publishes_history() {
    block_on(async {
        let harness = Harness::new().await;
        let pending = read_turn("compaction-read", 'z', 4096);
        let checkpoint = trogonai_harness_session::durable_state::RecoveryCheckpoint {
            disposition: trogonai_harness_session::durable_state::RecoveryCheckpointDisposition::Continuable,
            turn_id: std::num::NonZeroU64::new(3).unwrap(),
            user: UserTurn::new("Preserve the prepared source"),
            assistant_source: trogonai_harness_session::durable::DurableBytes::new("prepared"),
            execution: pending.execution().unwrap().clone(),
            cause: trogonai_harness_types::ModelRecoveryCause::CompactionPrepared,
            action: trogonai_harness_types::ModelRecoveryAction::RetryingRequest,
            tool_state: trogonai_harness_session::durable_state::RecoveryToolState::Confirmed,
            authority: trogonai_harness_session::turn_authority::TurnAuthority::new(
                trogonai_harness_types::ProviderId::Gateway,
                ModelId::new("rust/fixture1").unwrap(),
            ),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: trogonai_harness_session::durable_state::ProviderAttempts::new(
                std::num::NonZeroUsize::new(3).unwrap(),
            ),
        };
        let template = state();
        let mut with_checkpoint = template.clone();
        with_checkpoint.recovery_checkpoint = Some(checkpoint.clone());
        let checkpoint_bytes = encoded(&with_checkpoint)
            .len()
            .checked_sub(encoded(&template).len())
            .unwrap();
        let target = MAX_SESSION_BYTES.checked_sub(checkpoint_bytes + 1).unwrap();
        let (native, base_bytes) = harness.seed_legacy(Some(target), [MAX_SESSION_BYTES / 3; 2]).await;
        assert_eq!(base_bytes.len(), target);
        let mut writer = harness
            .store
            .resume_for_write(
                &native.id,
                &ResumeOptions::default(),
                &NoRepair,
                &harness_wait(&harness),
                &harness.host(),
            )
            .await
            .unwrap();
        writer
            .append_event(
                trogonai_harness_session::loaded_writable::SessionUpdate::RecoveryCheckpointSet(
                    trogonai_harness_session::event_log::RecoveryCheckpointSet { checkpoint },
                ),
                native.updated_at.as_millis(),
                harness.tracer.as_ref(),
            )
            .await
            .unwrap();
        drop(writer);
        let wide = harness
            .store
            .load_read_only(&native.id, &ResumeOptions::default(), &harness.host())
            .await
            .unwrap();
        assert_eq!(wide.history, native.history);
        let checkpoint = wide.recovery_checkpoint.as_ref().unwrap();
        assert_eq!(
            checkpoint.cause,
            trogonai_harness_types::ModelRecoveryCause::CompactionPrepared
        );
        let result = &checkpoint.execution.tool_steps[0].tool_results[0];
        assert_eq!(result.output, "z".repeat(4096));
        assert_eq!(result.memory.stored_output_bytes(), 4096);
        assert!(
            result.memory.output().handle().is_none(),
            "the real sidecar keeps the threshold-sized result inline"
        );
        let (raw, _) = harness.raw().await;
        let before_state = raw.load_encoded(&native.id).await.unwrap().unwrap();
        assert_eq!(before_state.value, encoded(&wide));
        assert_eq!(before_state.value.len(), MAX_SESSION_BYTES - 1);
        let before = snapshot(harness.home.as_ref());
        let actual = raw.open_raw_writer(&native.id, &before_state.revision).await;
        assert_refused(actual, NativeEmbedSessionStoreError::TooLarge);
        assert_eq!(
            snapshot(harness.home.as_ref()),
            before,
            "a resume projection that exceeds the raw byte boundary must be refused before publishing Interrupted or clearing recovery"
        );
    });
}

#[test]
fn raw_owner_refuses_a_real_dropped_import_before_recovering_its_resources() {
    block_on(async {
        let harness = Harness::new().await;
        let id = SessionId::new("01ARZ3NDEKTSV4RRFFQ69G5FAV").unwrap();
        let directory = harness.sessions.put_dir(id.as_str(), Mode::PRIVATE_DIR);
        for (name, bytes) in [
            (EVENTS_FILE, include_str!("fixtures/event_log_v3/events.jsonl")),
            (MANIFEST_FILE, include_str!("fixtures/event_log_v3/session.json")),
            ("authority.json", include_str!("fixtures/event_log_v3/authority.json")),
            ("checkpoint.json", include_str!("fixtures/event_log_v3/checkpoint.json")),
            (
                "commit.00000000000000000000000000000000.json",
                include_str!("fixtures/event_log_v3/commit.00000000000000000000000000000000.json"),
            ),
        ] {
            directory.put_file(name, bytes.as_bytes().to_vec(), Mode::PRIVATE_FILE);
        }
        let input = load_schema_v3_read_only(directory.as_ref(), &id).await.unwrap();
        assert_eq!(input.state.history.turns().len(), 2);
        let expected = ContentHash::of(&encoded(&input.state));
        let counted = CountingPrivateDir::wrap(directory.clone());
        let suspended = Arc::new(Mutex::new(None));
        let paused = suspended.clone();
        let failing = directory.clone();
        counted.on_open(move |path| {
            if path.as_str() == "conversation-import.v7.json" {
                let mut gate = paused.lock().unwrap();
                if gate.is_none() {
                    *gate = Some(failing.faults().hold_file_sync());
                }
            }
        });
        let private = PrivateStore::new(counted);
        let lock = private
            .lock(
                &LeafName::new(SESSION_LOCK_FILE).unwrap(),
                Duration::ZERO,
                harness.clock.as_ref(),
                &harness.timer,
                &harness.cancel,
            )
            .await
            .unwrap();
        let writable = WritableSessionDir::new(private, id.clone(), Some(lock));
        let mut importing = Box::pin(import_legacy_snapshot_state(
            writable,
            input.state,
            3,
            input.source_bytes,
            Some(input.generation),
            std::path::Path::new("/sessions"),
            &harness.entropy,
            harness.tracer.as_ref(),
        ));
        let mut context = Context::from_waker(Waker::noop());
        assert!(importing.as_mut().poll(&mut context).is_pending());
        let gate = suspended
            .lock()
            .unwrap()
            .clone()
            .expect("real import must reach intent sync");
        assert!(gate.entered());
        let fence: serde_json::Value = serde_json::from_slice(
            &directory
                .read(AUTHORITY_INTENT_FILE)
                .expect("real importer must publish its initial fence"),
        )
        .unwrap();
        assert_eq!(fence["session_id"], id.as_str());
        assert_eq!(fence["phase"], "initializing");
        drop(importing);
        gate.release();
        directory.faults().heal();
        assert_released(&harness, &id).await;
        let before = snapshot(harness.home.as_ref());
        let (raw, opens) = harness.raw().await;
        assert_refused(
            raw.open_raw_writer(&id, &expected).await,
            NativeEmbedSessionStoreError::Malformed,
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert!(directory.read(AUTHORITY_INTENT_FILE).is_some());
    });
}

#[test]
fn raw_owner_accepts_the_same_genuine_import_after_public_completion() {
    block_on(async {
        let harness = Harness::new().await;
        let id = SessionId::new("01ARZ3NDEKTSV4RRFFQ69G5FAV").unwrap();
        let directory = harness.sessions.put_dir(id.as_str(), Mode::PRIVATE_DIR);
        for (name, bytes) in [
            (EVENTS_FILE, include_str!("fixtures/event_log_v3/events.jsonl")),
            (MANIFEST_FILE, include_str!("fixtures/event_log_v3/session.json")),
            ("authority.json", include_str!("fixtures/event_log_v3/authority.json")),
            ("checkpoint.json", include_str!("fixtures/event_log_v3/checkpoint.json")),
            (
                "commit.00000000000000000000000000000000.json",
                include_str!("fixtures/event_log_v3/commit.00000000000000000000000000000000.json"),
            ),
        ] {
            directory.put_file(name, bytes.as_bytes().to_vec(), Mode::PRIVATE_FILE);
        }
        let input = load_schema_v3_read_only(directory.as_ref(), &id).await.unwrap();
        assert_eq!(input.state.history.turns().len(), 2);
        let original_history = input.state.history.clone();
        let original_workspace = input.state.workspace_root.clone();
        let writable = harness
            .store
            .root()
            .open_writable_session_dir(&id, Duration::ZERO, &harness.host())
            .await
            .unwrap();
        let imported = import_legacy_snapshot_state(
            writable,
            input.state,
            3,
            input.source_bytes,
            Some(input.generation),
            std::path::Path::new("/sessions"),
            &harness.entropy,
            harness.tracer.as_ref(),
        )
        .await
        .expect("the paired genuine schema3 import must complete publicly");
        let settled = imported.state().clone();
        assert_eq!(settled.id, id);
        assert_eq!(settled.history, original_history);
        assert_eq!(settled.workspace_root, original_workspace);
        assert_eq!(settled.total_input_tokens, 120);
        assert_eq!(settled.total_output_tokens, 45);
        drop(imported);
        assert!(directory.read(AUTHORITY_INTENT_FILE).is_none());
        assert!(directory.read("conversation-import.v7.json").is_none());
        let metadata: serde_json::Value = serde_json::from_slice(&directory.read(MANIFEST_FILE).unwrap()).unwrap();
        assert_eq!(metadata["schema_version"], 7);
        assert_eq!(MAX_SESSION_BYTES, 512 * 1024);
        let (raw, _) = harness.raw_in(original_workspace.as_path().to_str().unwrap()).await;
        let record = raw.load_encoded(&id).await.unwrap().unwrap();
        assert_eq!(record.value, encoded(&settled));
        assert_eq!(record.revision, ContentHash::of(&record.value));
        assert!(record.value.len() < MAX_SESSION_BYTES);
        let mut writer = raw
            .open_raw_writer(&id, &record.revision)
            .await
            .expect("RAW_WRITER_EXPECTED_SETTLED_GENUINE_IMPORT_CAPABILITY");
        assert_eq!(writer.load().await.unwrap(), record);
        writer.confirm_active().await.unwrap();
        assert_busy(&harness, &id).await;
        drop(writer);
        assert_released(&harness, &id).await;
        assert_eq!(raw.load_encoded(&id).await.unwrap().unwrap(), record);
    });
}

#[test]
fn dropping_a_pending_raw_commit_keeps_activity_stopped_and_the_owner_retained() {
    block_on(async {
        let harness = Harness::new().await;
        let (raw, _) = harness.raw().await;
        let initial = state();
        let revision = raw.commit_encoded(&encoded(&initial), None).await.unwrap();
        let mut writer = raw
            .open_raw_writer(&initial.id, &revision)
            .await
            .expect("RAW_WRITER_EXPECTED_CAPABILITY_BEFORE_COMMIT_DROP");
        assert_eq!(writer.load().await.unwrap().value, encoded(&initial));
        writer.confirm_active().await.unwrap();
        assert_busy(&harness, &initial.id).await;
        let mut next = initial.clone();
        next.updated_at = UnixMillis::new(11);
        let replacement = encoded(&next);
        let gate = harness.home.faults().hold_file_sync();
        let mut committing = Box::pin(writer.commit(&replacement, &revision));
        let mut context = Context::from_waker(Waker::noop());
        assert!(committing.as_mut().poll(&mut context).is_pending());
        assert!(gate.entered(), "actual raw publication must reach the sync gate");
        drop(committing);
        gate.release();
        harness.home.faults().heal();
        assert_eq!(
            writer.confirm_active().await,
            Err(NativeEmbedSessionStoreError::Unavailable)
        );
        assert_eq!(writer.load().await, Err(NativeEmbedSessionStoreError::Unavailable));
        assert_eq!(
            writer.commit(&replacement, &revision).await,
            Err(NativeEmbedSessionStoreError::Unavailable)
        );
        assert_busy(&harness, &initial.id).await;
        drop(writer);
        assert_released(&harness, &initial.id).await;
    });
}
