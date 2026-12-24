//! Checks the raw canonical materialization byte boundary before artifact reads and publication.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::counting::CountingPrivateDir;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy};
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::conversation_event::{ConversationEvent, decode_conversation_envelope};
use trogonai_harness_session::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::native_embed::{NativeEmbedSessionStore, NativeEmbedSessionStoreError};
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
        let counted = CountingPrivateDir::wrap(self.home.clone());
        let root = SessionsRoot::from_home(counted.as_ref(), "/home/fixture", OpenMode::Writable)
            .await
            .unwrap();
        let store = SessionStore::new(root, WorkspaceRoot::new("/workspace").unwrap(), Arc::new(Settings));
        let opens = Arc::new(AtomicUsize::new(0));
        let seen = opens.clone();
        counted.on_open(move |path| {
            if path.as_str().contains("/tool-results/") {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        });
        let fixed = FixedClock::new();
        (
            NativeEmbedSessionStore::new(
                store,
                Arc::new(fixed.clone()),
                Arc::new(FixedTimer::on(fixed)),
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

fn assert_too_large(
    result: Result<
        Option<trogonai_harness_session::native_embed::NativeEmbedStoredSession>,
        NativeEmbedSessionStoreError,
    >,
) {
    match result {
        Err(NativeEmbedSessionStoreError::TooLarge) => {}
        Err(error) => panic!("raw materialization must preserve typed TooLarge: {error:?}"),
        Ok(Some(stored)) => panic!("raw materialization accepted {} encoded bytes", stored.value.len()),
        Ok(None) => panic!("the authentic native fixture disappeared"),
    }
}

#[test]
fn raw_reopen_enforces_exact_encoded_whole_state_boundary() {
    block_on(async {
        assert_eq!(MAX_SESSION_BYTES, 512 * 1024);
        for target in [MAX_SESSION_BYTES - 1, MAX_SESSION_BYTES, MAX_SESSION_BYTES + 1] {
            let harness = Harness::new().await;
            let initial = target / 2 - 16 * 1024;
            let (native, expected) = harness.seed_legacy(Some(target), [initial, initial]).await;
            let (raw, opens) = harness.raw().await;
            let before = snapshot(harness.home.as_ref());
            let loaded = raw.load_encoded(&native.id).await;
            if target > MAX_SESSION_BYTES {
                assert_too_large(loaded);
            } else {
                let stored = loaded.unwrap().unwrap();
                assert_eq!(stored.value.len(), target);
                assert_eq!(stored.value, expected);
                assert_eq!(stored.revision, ContentHash::of(&stored.value));
                assert!(opens.load(Ordering::SeqCst) >= 2);
            }
            assert_eq!(snapshot(harness.home.as_ref()), before);
        }
    });
}

#[test]
fn raw_aggregate_body_refusal_precedes_any_artifact_open() {
    block_on(async {
        let harness = Harness::new().await;
        let each = MAX_SESSION_BYTES / 2 + 1;
        let (native, expected) = harness.seed_legacy(None, [each, each]).await;
        assert!(expected.len() > MAX_SESSION_BYTES);
        let aggregate: usize = native
            .history
            .turns()
            .iter()
            .flat_map(|turn| &turn.execution().unwrap().tool_steps)
            .flat_map(|step| &step.tool_results)
            .map(|result| result.memory.stored_output_bytes())
            .sum();
        assert_eq!(aggregate, MAX_SESSION_BYTES + 2);
        let (raw, opens) = harness.raw().await;
        let before = snapshot(harness.home.as_ref());
        assert_too_large(raw.load_encoded(&native.id).await);
        assert_eq!(
            opens.load(Ordering::SeqCst),
            0,
            "descriptor budget must refuse before opening artifact bodies"
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn raw_current_cas_refuses_oversized_native_materialization_without_writes() {
    block_on(async {
        let harness = Harness::new().await;
        let each = MAX_SESSION_BYTES / 2 + 1;
        let (native, expected) = harness.seed_legacy(None, [each, each]).await;
        let revision = ContentHash::of(&expected);
        let mut replacement = state();
        replacement.updated_at = UnixMillis::new(40);
        assert_eq!(replacement.id, native.id);
        let replacement = encoded(&replacement);
        assert!(replacement.len() < MAX_SESSION_BYTES);
        let (raw, opens) = harness.raw().await;
        let before = snapshot(harness.home.as_ref());
        match raw.commit_encoded(&replacement, Some(&revision)).await {
            Err(NativeEmbedSessionStoreError::TooLarge) => {}
            Err(error) => panic!("raw current-state admission must report TooLarge: {error:?}"),
            Ok(_) => panic!("raw CAS replaced an oversized native state"),
        }
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn public_session_store_keeps_its_wider_native_archive_contract() {
    block_on(async {
        let harness = Harness::new().await;
        let each = MAX_SESSION_BYTES / 2 + 1;
        let (native, expected) = harness.seed_legacy(None, [each, each]).await;
        assert!(expected.len() > MAX_SESSION_BYTES);
        let before = snapshot(harness.home.as_ref());
        let wider = harness
            .store
            .load_read_only(&native.id, &ResumeOptions::default(), &harness.host())
            .await
            .unwrap();
        assert_eq!(wider.history, native.history);
        assert_eq!(encoded(&wider), expected);
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn raw_create_refuses_canonical_output_expansion_before_publication() {
    block_on(async {
        let harness = Harness::new().await;
        let target = MAX_SESSION_BYTES + 1;
        let first = target / 2 - 4096;
        let mut lengths = [first, first];
        let mut ready = None;
        for _ in 0..4 {
            let candidate = state_with_lengths(lengths);
            let bytes = encoded(&candidate);
            if bytes.len() == target {
                ready = Some((candidate, bytes));
                break;
            }
            lengths[1] = if bytes.len() < target {
                lengths[1].checked_add(target - bytes.len()).unwrap()
            } else {
                lengths[1].checked_sub(bytes.len() - target).unwrap()
            };
        }
        let (candidate, canonical) = ready.expect("exact canonical output threshold fixture");
        let canonical = String::from_utf8(canonical).unwrap();
        let marker = ",\"permission_state\":";
        let start = canonical.find(marker).unwrap();
        let value_start = start + marker.len();
        let mut values = serde_json::Deserializer::from_str(&canonical[value_start..]).into_iter::<serde_json::Value>();
        assert!(values.next().unwrap().is_ok());
        let end = value_start + values.byte_offset();
        let mut compact = canonical.clone();
        compact.replace_range(start..end, "");
        assert!(compact.len() <= MAX_SESSION_BYTES);
        let decoded = decode_state(&compact, DecodeLimits::default()).unwrap();
        assert_eq!(decoded.history, candidate.history);
        assert_eq!(decoded.permission_state, candidate.permission_state);
        assert_eq!(encoded(&decoded).len(), target);
        let (raw, opens) = harness.raw().await;
        let before = snapshot(harness.home.as_ref());
        match raw.commit_encoded(compact.as_bytes(), None).await {
            Err(NativeEmbedSessionStoreError::TooLarge) => {}
            Err(error) => panic!("canonical output expansion must report TooLarge: {error:?}"),
            Ok(_) => {
                panic!("raw creation published a canonical value above its whole-state ceiling")
            }
        }
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn raw_recovery_duplicate_slots_are_admitted_before_any_body_open() {
    block_on(async {
        let harness = Harness::new().await;
        let each = MAX_SESSION_BYTES / 4 + 1;
        let (native, initial) = harness.seed_legacy(None, [each, each]).await;
        assert!(initial.len() < MAX_SESSION_BYTES);
        let mut execution = trogonai_harness_types::execution::ExecutionMemory::default();
        for turn in native.history.turns() {
            execution
                .tool_steps
                .extend(turn.execution().unwrap().tool_steps.clone());
        }
        let checkpoint = trogonai_harness_session::durable_state::RecoveryCheckpoint {
            disposition: trogonai_harness_session::durable_state::RecoveryCheckpointDisposition::Continuable,
            turn_id: std::num::NonZeroU64::new(3).unwrap(),
            user: UserTurn::new("Continue the retained read"),
            assistant_source: trogonai_harness_session::durable::DurableBytes::new("partial"),
            execution,
            cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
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
                    trogonai_harness_session::event_log::RecoveryCheckpointSet {
                        checkpoint: checkpoint.clone(),
                    },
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
        assert_eq!(
            wide.recovery_checkpoint.as_ref().unwrap().execution,
            checkpoint.execution
        );
        let mut handles = Vec::new();
        let mut aggregate = 0usize;
        for execution in wide.history.turns().iter().filter_map(HistoryTurn::execution).chain(
            wide.recovery_checkpoint
                .as_ref()
                .map(|checkpoint| &checkpoint.execution),
        ) {
            for result in execution.tool_steps.iter().flat_map(|step| &step.tool_results) {
                aggregate = aggregate.checked_add(result.memory.stored_output_bytes()).unwrap();
                handles.push(result.memory.output().handle().unwrap().to_owned());
            }
        }
        assert_eq!(aggregate, MAX_SESSION_BYTES + 4);
        assert_eq!(handles.len(), 4);
        assert_eq!(&handles[..2], &handles[2..]);
        assert!(encoded(&wide).len() > MAX_SESSION_BYTES);
        let (raw, opens) = harness.raw().await;
        let before = snapshot(harness.home.as_ref());
        assert_too_large(raw.load_encoded(&native.id).await);
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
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

#[test]
fn raw_current_cas_admits_growth_after_lock_open_without_opening_grown_bodies() {
    block_on(async {
        let harness = Harness::new().await;
        let (_initial, initial_bytes) = harness.seed_legacy(None, [8192, 8192]).await;
        assert!(initial_bytes.len() < MAX_SESSION_BYTES);
        let small_revision = ContentHash::of(&initial_bytes);
        let replacement = encoded(&state());
        let counted = CountingPrivateDir::wrap(harness.home.clone());
        let root = SessionsRoot::from_home(counted.as_ref(), "/home/fixture", OpenMode::Writable)
            .await
            .unwrap();
        let raw_store = SessionStore::new(root, WorkspaceRoot::new("/workspace").unwrap(), Arc::new(Settings));
        let fixed = FixedClock::new();
        let raw = NativeEmbedSessionStore::new(
            raw_store,
            Arc::new(fixed.clone()),
            Arc::new(FixedTimer::on(fixed)),
            CancelToken::new(),
            Arc::new(Tracer::disabled()),
        );
        let (start_tx, start_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let home = harness.home.clone();
        let growth = std::thread::spawn(move || {
            start_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            block_on(async {
                let root = SessionsRoot::from_home(home.as_ref(), "/home/fixture", OpenMode::Writable)
                    .await
                    .unwrap();
                let store = SessionStore::new(root, WorkspaceRoot::new("/workspace").unwrap(), Arc::new(Settings));
                let fixed = FixedClock::new();
                let timer = FixedTimer::on(fixed.clone());
                let clock: Arc<dyn Clock> = Arc::new(fixed);
                let cancel = CancelToken::new();
                let tracer = Arc::new(Tracer::disabled());
                let entropy = Counter(AtomicU8::new(81));
                let host = SessionHost {
                    clock: &clock,
                    timer: &timer,
                    entropy: &entropy,
                    cancel: &cancel,
                    tracer: &tracer,
                };
                let wait = trogonai_harness_session::latest_publish::HeldCommitWait {
                    within: std::time::Duration::from_secs(2),
                    clock: clock.clone(),
                    timer: Arc::new(timer.clone()),
                    cancel: cancel.clone(),
                };
                let mut next = state_with_lengths([MAX_SESSION_BYTES / 2 + 1; 2]);
                let mut writer = store
                    .resume_for_write(&next.id, &ResumeOptions::default(), &NoRepair, &wait, &host)
                    .await
                    .unwrap();
                for turn in next.history.turns_mut() {
                    writer.prepare_history_turn_for_commit(turn).await.unwrap();
                }
                writer
                    .commit_durable_state_replacement(next.clone(), next.updated_at.as_millis())
                    .await
                    .unwrap();
                drop(writer);
                assert!(encoded(&next).len() > MAX_SESSION_BYTES);
                let witness = snapshot(home.as_ref());
                done_tx.send(witness).unwrap();
            });
        });
        let after_growth_opens = Arc::new(AtomicUsize::new(0));
        let opens = after_growth_opens.clone();
        let growth_done = Arc::new(std::sync::Mutex::new(None));
        let witnessed = growth_done.clone();
        let mut grew = false;
        counted.on_open(move |path| {
            if path.as_str().ends_with("/session.lock") && !grew {
                start_tx.send(()).unwrap();
                let tree = done_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
                *witnessed.lock().unwrap() = Some(tree);
                grew = true;
            }
            if grew && path.as_str().contains("/tool-results/") {
                opens.fetch_add(1, Ordering::SeqCst);
            }
        });
        let actual = raw.commit_encoded(&replacement, Some(&small_revision)).await;
        growth.join().unwrap();
        assert_eq!(actual, Err(NativeEmbedSessionStoreError::TooLarge));
        assert_eq!(after_growth_opens.load(Ordering::SeqCst), 0);
        let witness = growth_done
            .lock()
            .unwrap()
            .take()
            .expect("actual competing native writer ran");
        assert_eq!(snapshot(harness.home.as_ref()), witness);
    });
}

#[test]
fn raw_pending_legacy_turn_is_bounded_before_resume_appends_interrupted() {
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
        assert_eq!(
            raw.commit_encoded(&encoded(&state()), Some(&revision)).await,
            Err(NativeEmbedSessionStoreError::TooLarge)
        );
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn raw_compaction_prepared_growth_is_refused_before_resume_publishes_history() {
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
        let actual = raw
            .commit_encoded(&encoded(&state()), Some(&before_state.revision))
            .await;
        assert_eq!(actual, Err(NativeEmbedSessionStoreError::TooLarge));
        assert_eq!(
            snapshot(harness.home.as_ref()),
            before,
            "a resume projection that exceeds the raw byte boundary must be refused before publishing Interrupted or clearing recovery"
        );
    });
}
