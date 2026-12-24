//! Canonical native persistence must retain logical history alongside stored artifacts.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_executor::block_on;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::conversation_event::{
    ArtifactCompleteness, ConversationEvent, decode_conversation_envelope,
};
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState,
};
use trogonai_harness_session::durable_state::{
    ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::history_messages::append_history_messages;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::native_embed::NativeEmbedSessionStore;
use trogonai_harness_session::native_embed::NativeEmbedSessionStoreError;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
use trogonai_harness_session::turn_authority::TurnAuthority;
use trogonai_harness_types::chat::{Message, ToolCall};
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::reads::ReadCoverage;
use trogonai_harness_types::tool_output::{ToolReadEvidence, ToolResultObservations};
use trogonai_harness_types::{
    ArtifactHandle, AssistantHistoryTurn, ContentHash, HistoryTurn, ModelId, PersistedToolResult, PersistedToolStatus,
    Profile, SessionId, ToolCallId, ToolName, UnixMillis, UserTurn,
};
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};

const SOURCE: &str = "pub const ANSWER: u32 = 42;\n";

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

struct Harness {
    home: Arc<MemoryPrivateDir>,
    sessions: Arc<MemoryPrivateDir>,
}

impl Harness {
    fn new() -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let sessions = home
            .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
        Self { home, sessions }
    }

    async fn adapter(&self) -> NativeEmbedSessionStore {
        let root = SessionsRoot::from_home(self.home.as_ref(), "/home/fixture", OpenMode::Writable)
            .await
            .unwrap();
        let store = SessionStore::new(root, WorkspaceRoot::new("/workspace").unwrap(), Arc::new(Settings));
        let clock = FixedClock::new();
        NativeEmbedSessionStore::new(
            store,
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            CancelToken::new(),
            Arc::new(Tracer::disabled()),
        )
    }

    fn directory(&self, id: &SessionId) -> Arc<MemoryPrivateDir> {
        self.sessions.dir(id.as_str()).unwrap()
    }
}

fn state(id: &str) -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new(id).unwrap(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(10),
        preferences(),
    )
}

fn encoded(state: &DurableSessionState) -> Vec<u8> {
    let mut text = String::new();
    encode_state(&mut text, state).unwrap();
    text.into_bytes()
}

fn decoded(value: &[u8]) -> DurableSessionState {
    decode_state(std::str::from_utf8(value).unwrap(), DecodeLimits::default()).unwrap()
}

fn read_turn(call_id: &str, body: &str) -> HistoryTurn {
    let call = ToolCall::local(
        ToolCallId::new(call_id).unwrap(),
        ToolName::new("read_file").unwrap(),
        serde_json::json!({"path": "example.rs"}).to_string(),
    );
    let mut result = PersistedToolResult::new(call.id.clone(), call.name.clone(), PersistedToolStatus::Success, body);
    result.memory = result
        .memory
        .covering(ReadCoverage::FileShown)
        .observing(ToolResultObservations {
            coverage: Some(ReadCoverage::FileShown),
            read: Some(ToolReadEvidence {
                path: "/workspace/example.rs".into(),
                modified: Some(UnixMillis::new(12)),
                content_hash: ContentHash::of(body.as_bytes()),
            }),
            ..ToolResultObservations::default()
        });
    result.created_at = Some(UnixMillis::new(20));
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("Read example.rs"), "Read complete.");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    HistoryTurn::from(turn)
}

fn messages(history: &[HistoryTurn]) -> Vec<Message> {
    let mut messages = Vec::new();
    append_history_messages(&mut messages, history);
    messages
}

fn snapshot(directory: &MemoryPrivateDir) -> BTreeMap<String, Vec<u8>> {
    fn visit(directory: &MemoryPrivateDir, prefix: &str, result: &mut BTreeMap<String, Vec<u8>>) {
        for name in directory.names() {
            let path = format!("{prefix}{name}");
            if let Some(child) = directory.dir(&name) {
                result.insert(format!("{path}/"), Vec::new());
                visit(child.as_ref(), &format!("{path}/"), result);
            } else {
                result.insert(path, directory.read(&name).unwrap());
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(directory, "", &mut result);
    result
}

async fn assert_physical_read_result(
    harness: &Harness,
    adapter: &NativeEmbedSessionStore,
    id: &SessionId,
    call_id: &str,
    body: &str,
) {
    let bytes = harness.directory(id).read("events.jsonl").unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let mut descriptors = Vec::new();
    for line in text.split_inclusive('\n') {
        let envelope = decode_conversation_envelope(line).unwrap();
        if let ConversationEvent::ToolResult(result) = envelope.event
            && result.call_id == call_id
        {
            descriptors.push(result);
        }
    }
    assert_eq!(descriptors.len(), 1);
    let descriptor = &descriptors[0];
    assert_eq!(descriptor.tool_name, "read_file");
    assert_eq!(descriptor.stored_bytes, body.len() as u64);
    assert_eq!(descriptor.output_bytes, Some(body.len() as u64));
    assert_eq!(descriptor.completeness, ArtifactCompleteness::Complete);
    assert!(descriptor.artifact_ref.starts_with("result-read_file-"));
    let artifact = ArtifactHandle::new(descriptor.artifact_ref.clone(), ".txt").unwrap();
    assert!(artifact.matches_digest(&ContentHash::of(body.as_bytes())));
    assert!(!artifact.matches_digest(&ContentHash::of(b"different result")));

    let directory = adapter.session_store().open_session_dir(id).await.unwrap();
    let mut capability = SessionChildCapability::init(directory, "/session", ChildMode::ReadOnly)
        .await
        .unwrap();
    let file = capability
        .open_file_read_only(
            ManagedChildKind::ToolResults,
            &ManagedName::new(descriptor.artifact_ref.clone()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(file.stat().await.unwrap().size, body.len() as u64);
    assert_eq!(file.read_to_end(body.len()).await.unwrap(), body.as_bytes());
}

async fn projected_recovery_fixture(
    id: &str,
) -> (Harness, NativeEmbedSessionStore, DurableSessionState, Vec<u8>, Vec<u8>) {
    let harness = Harness::new();
    let adapter = harness.adapter().await;
    let mut expected = state(id);
    let revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
    let previous_events = harness.directory(&expected.id).read("events.jsonl").unwrap();
    let body = format!("{}END_OF_RECOVERY_READ\n", SOURCE.repeat(1024));
    assert!(body.len() > 4 * 1024);
    let plain = HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new("Remember this completed exchange"),
        "The exchange precedes the read.",
    ));
    expected.updated_at = UnixMillis::new(30);
    expected.history = DurableHistory::new(vec![plain, read_turn("read-recovery", &body)]);
    assert_eq!(decoded(&encoded(&expected)).history, expected.history);
    let committed = adapter
        .commit_encoded(&encoded(&expected), Some(&revision))
        .await
        .unwrap();
    assert_physical_read_result(&harness, &adapter, &expected.id, "read-recovery", &body).await;
    let stored = adapter.load_encoded(&expected.id).await.unwrap().unwrap();
    assert_eq!(stored.revision, committed);
    assert_eq!(stored.revision, ContentHash::of(&stored.value));
    let restored = decoded(&stored.value);
    assert_eq!(restored.history, expected.history);
    assert_eq!(
        messages(restored.history.context()),
        messages(expected.history.context())
    );
    let events = harness.directory(&expected.id).read("events.jsonl").unwrap();
    let frames = std::str::from_utf8(&events).unwrap().split_inclusive('\n');
    let projected: Vec<_> = frames
        .filter(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["schema_version"] == 5 && value["event"].get("tool_result").is_some()
        })
        .collect();
    assert_eq!(projected.len(), 1, "fixture must come from the real schema5 writer");
    let frame: serde_json::Value = serde_json::from_str(projected[0]).unwrap();
    assert!(frame.get("read_projection").is_some());
    let private = trogonai_harness_host::private_state::PrivateStore::new(
        adapter.session_store().open_session_dir(&expected.id).await.unwrap(),
    );
    let metadata = trogonai_harness_session::read_conversation_metadata(&private)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(metadata.schema_version, 8);
    (harness, adapter, expected, events, previous_events)
}

struct UnexpectedRecoverySupport;

impl trogonai_harness_session::recover_copy::RecoveredSnapshots for UnexpectedRecoverySupport {
    fn copy(
        &self,
        _: &std::path::Path,
        _: &trogonai_harness_types::chat::ImageAttachment,
    ) -> Result<trogonai_harness_types::chat::ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        panic!("refused projected history must not invoke recovery support");
    }
}

#[async_trait::async_trait]
impl trogonai_harness_session::recover_copy::RecoveredReplay for UnexpectedRecoverySupport {
    async fn reads_through(
        &self,
        _: &mut SessionChildCapability,
        _: &trogonai_harness_types::CommandOutputReplayDescriptor,
    ) -> bool {
        panic!("refused projected history must not invoke recovery support");
    }
}

#[test]
fn projected_history_cannot_be_offered_as_an_earlier_recovery_prefix_or_copied() {
    block_on(async {
        for (id, damage) in [
            ("projected-recovery-valid", 0),
            ("projected-recovery-tail", 1),
            ("projected-recovery-leading-damage", 2),
            ("projected-recovery-fence-only", 3),
        ] {
            let (harness, adapter, expected, mut events, previous_events) = projected_recovery_fixture(id).await;
            if damage == 1 {
                events.extend_from_slice(b"{\"schema_version\":");
            } else if damage == 2 {
                let text = std::str::from_utf8(&events).unwrap();
                let offset: usize = text
                    .split_inclusive('\n')
                    .take_while(|line| {
                        let value: serde_json::Value = serde_json::from_str(line).unwrap();
                        value["schema_version"] != 5
                    })
                    .map(str::len)
                    .sum();
                let mut broken = events[..offset].to_vec();
                broken.extend_from_slice(b"not-a-conversation-frame\n");
                broken.extend_from_slice(&events[offset..]);
                events = broken;
            } else if damage == 3 {
                events = previous_events;
            }
            if damage != 0 {
                harness
                    .directory(&expected.id)
                    .put_file("events.jsonl", events, Mode::PRIVATE_FILE);
            }
            let before = snapshot(harness.home.as_ref());
            let private = trogonai_harness_host::private_state::PrivateStore::new(
                adapter.session_store().open_session_dir(&expected.id).await.unwrap(),
            );
            assert_eq!(
                trogonai_harness_session::classify_conversation_recovery(&private).await,
                Err(trogonai_harness_session::ConversationRecoveryError::BoundaryInvalid),
            );
            assert_eq!(snapshot(harness.home.as_ref()), before);
            assert_eq!(
                trogonai_harness_session::find_conversation_recovery_boundary(&private).await,
                Err(trogonai_harness_session::ConversationRecoveryError::BoundaryInvalid),
            );
            assert_eq!(snapshot(harness.home.as_ref()), before);
            let result = adapter
                .session_store()
                .recover_session_copy(
                    &expected.id,
                    &trogonai_harness_session::log::Options::default(),
                    &trogonai_harness_session::recover_copy::RecoverySupport {
                        snapshots: &UnexpectedRecoverySupport,
                        replay: &UnexpectedRecoverySupport,
                    },
                    &adapter.wait(),
                    &adapter.host(),
                )
                .await;
            assert!(matches!(
                result,
                Err(trogonai_harness_session::recover_copy::SessionRecoveryError::BoundaryInvalid)
            ));
            assert_eq!(
                snapshot(harness.home.as_ref()),
                before,
                "refusal must not create a recovered session, staging files or controls"
            );
        }
    });
}

#[test]
fn capability_free_history_and_public_reencoding_refuse_projected_frames() {
    block_on(async {
        let (harness, adapter, expected, events, _) = projected_recovery_fixture("projected-public-readers").await;
        let before = snapshot(harness.home.as_ref());
        let text = std::str::from_utf8(&events).unwrap();
        let physical = text
            .split_inclusive('\n')
            .find_map(|line| {
                let envelope = decode_conversation_envelope(line).unwrap();
                (envelope.schema_version == 5).then_some(envelope)
            })
            .unwrap();
        assert!(matches!(&physical.event, ConversationEvent::ToolResult(_)));
        assert!(trogonai_harness_session::conversation_event::encode_conversation_frame(&physical).is_err());
        let mut reader = trogonai_harness_session::ConversationHistoryReader::over(text);
        assert!(
            reader.next().is_err(),
            "the whole opaque projected archive must refuse before yielding a prefix"
        );
        assert!(
            trogonai_harness_session::conversation_replay::replay_conversation_history(text, events.len() as u64, None)
                .is_err()
        );
        assert!(
            trogonai_harness_session::conversation_replay::load_conversation_archive_from_text(
                text,
                events.len() as u64,
                false
            )
            .is_err()
        );
        let private = trogonai_harness_host::private_state::PrivateStore::new(
            adapter.session_store().open_session_dir(&expected.id).await.unwrap(),
        );
        assert!(
            trogonai_harness_session::load_conversation_archive(&private)
                .await
                .is_err()
        );
        assert!(
            trogonai_harness_session::load_conversation_history_range(&private, 0, usize::MAX)
                .await
                .is_err()
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value).history,
            expected.history
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn fast_discovery_validates_the_same_new_projection_without_writing() {
    block_on(async {
        let (harness, adapter, expected, events, _) = projected_recovery_fixture("projected-fast-discovery").await;
        let before = snapshot(harness.home.as_ref());
        let private = trogonai_harness_host::private_state::PrivateStore::new(
            adapter.session_store().open_session_dir(&expected.id).await.unwrap(),
        );
        let metadata = trogonai_harness_session::read_conversation_metadata(&private)
            .await
            .unwrap()
            .unwrap();
        let candidate =
            trogonai_harness_session::discovery::classify_conversation_candidate(&private, &expected.id, metadata)
                .await
                .unwrap();
        assert_eq!(candidate.summary.history_len, 2);
        assert_eq!(snapshot(harness.home.as_ref()), before);
        let text = std::str::from_utf8(&events).unwrap();
        let line = text
            .split_inclusive('\n')
            .find(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["schema_version"] == 5
            })
            .unwrap();
        assert!(trogonai_harness_session::conversation_frame::decode_conversation_frame(line).is_ok());
        let physical = decode_conversation_envelope(line).unwrap();
        let ConversationEvent::ToolResult(result) = &physical.event else {
            panic!("the new projection belongs to a tool result");
        };
        let transition = trogonai_harness_session::conversation_transition::ConversationStateView {
            last_seq: physical.seq - 1,
            latest_checkpoint_coverage: 0,
            pending_tool_calls: vec![trogonai_harness_session::conversation_transition::PendingToolCall {
                call_id: result.call_id.clone(),
                tool_name: result.tool_name.clone(),
                seq: physical.seq - 1,
            }],
        };
        assert!(
            trogonai_harness_session::conversation_transition::validate_conversation_transition_line(&transition, line)
                .is_ok()
        );
        let original: serde_json::Value = serde_json::from_str(line).unwrap();
        let mut missing = original.clone();
        missing.as_object_mut().unwrap().remove("read_projection");
        let mut downgraded = original.clone();
        downgraded["schema_version"] = serde_json::json!(1);
        let mut unknown = original.clone();
        unknown["read_projection"]["unrecognized_field"] = serde_json::json!(true);
        let mut nested_unknown = original;
        nested_unknown["read_projection"]["observations"]["unrecognized_field"] = serde_json::json!(true);
        for invalid in [missing, downgraded, unknown, nested_unknown] {
            let wire = format!("{invalid}\n");
            assert!(decode_conversation_envelope(&wire).is_err());
            assert!(trogonai_harness_session::conversation_frame::decode_conversation_frame(&wire).is_err());
            assert!(
                trogonai_harness_session::conversation_transition::validate_conversation_transition_line(
                    &transition,
                    &wire
                )
                .is_err()
            );
        }
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

fn readonly_turn(name: &str, status: PersistedToolStatus) -> HistoryTurn {
    let call = ToolCall::local(
        ToolCallId::new("readonly-call").unwrap(),
        ToolName::new(name).unwrap(),
        "{}".to_owned(),
    );
    let mut result = PersistedToolResult::new(call.id.clone(), call.name.clone(), status, "bounded readonly result");
    result.created_at = Some(UnixMillis::new(20));
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("Inspect files"), "Done.");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    HistoryTurn::from(turn)
}

#[test]
fn readonly_text_projection_preserves_exact_state_and_its_monotone_reader() {
    block_on(async {
        for (index, name, status) in [
            (0, "list_files", PersistedToolStatus::Success),
            (1, "glob_files", PersistedToolStatus::Success),
            (2, "grep_files", PersistedToolStatus::Success),
            (3, "read_file", PersistedToolStatus::Failure),
        ] {
            let harness = Harness::new();
            let adapter = harness.adapter().await;
            let mut expected = state(&format!("readonly-text-{index}"));
            expected.history = DurableHistory::new(vec![readonly_turn(name, status)]);
            let revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
            let directory = harness.directory(&expected.id);
            let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
            assert_eq!(metadata["read_projection"], "logical-read-v2");
            let before = snapshot(harness.home.as_ref());
            let loaded = adapter.load_encoded(&expected.id).await.unwrap().unwrap();
            assert_eq!(loaded.revision, revision);
            assert_eq!(decoded(&loaded.value), expected);
            assert_eq!(
                snapshot(harness.home.as_ref()),
                before,
                "pure load must not rewrite metadata or artifacts"
            );
            expected.history = DurableHistory::default();
            expected.updated_at = UnixMillis::new(30);
            adapter
                .commit_encoded(&encoded(&expected), Some(&revision))
                .await
                .unwrap();
            let retained: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
            assert_eq!(
                retained["read_projection"], "logical-read-v2",
                "removing history must not lower the reader requirement"
            );
            assert_eq!(
                decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
                expected
            );
        }
    });
}

#[test]
fn a_v1_archive_can_publish_v2_text_without_reencoding_its_old_read_semantics() {
    block_on(async {
        let (harness, adapter, mut expected, _, _) = projected_recovery_fixture("readonly-text-upgrade").await;
        let revision = adapter.load_encoded(&expected.id).await.unwrap().unwrap().revision;
        let mut turns = expected.history.turns().to_vec();
        turns.push(readonly_turn("list_files", PersistedToolStatus::Success));
        expected.history = DurableHistory::new(turns);
        expected.updated_at = UnixMillis::new(40);
        adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        let directory = harness.directory(&expected.id);
        let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
        assert_eq!(metadata["read_projection"], "logical-read-v2");
        let events = directory.read("events.jsonl").unwrap();
        let versions: Vec<_> = std::str::from_utf8(&events)
            .unwrap()
            .split_inclusive('\n')
            .filter_map(|line| {
                let envelope = decode_conversation_envelope(line).unwrap();
                matches!(envelope.event, ConversationEvent::ToolResult(_)).then_some(envelope.schema_version)
            })
            .collect();
        assert_eq!(versions, vec![5, 6]);
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn readonly_text_frames_refuse_ambiguous_memory_and_physical_descriptor_mismatches() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut expected = state("readonly-text-guards");
        expected.history = DurableHistory::new(vec![readonly_turn("list_files", PersistedToolStatus::Success)]);
        adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
        let events = harness.directory(&expected.id).read("events.jsonl").unwrap();
        let line = std::str::from_utf8(&events)
            .unwrap()
            .split_inclusive('\n')
            .find(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["schema_version"] == 6
            })
            .unwrap();
        let physical = decode_conversation_envelope(line).unwrap();
        assert!(trogonai_harness_session::conversation_event::encode_conversation_frame(&physical).is_err());
        let original: serde_json::Value = serde_json::from_str(line).unwrap();
        let mut unknown = original.clone();
        unknown["read_projection"]["logical_memory"]["unknown_field"] = true.into();
        let mut count = original.clone();
        count["read_projection"]["logical_memory"]["stored_output_bytes"] = 1.into();
        let mut completeness = original.clone();
        completeness["event"]["tool_result"]["completeness"] = "partial".into();
        let mut tool = original.clone();
        tool["event"]["tool_result"]["tool_name"] = "write_file".into();
        let mut downgraded = original;
        downgraded["schema_version"] = 5.into();
        for invalid in [unknown, count, completeness, tool, downgraded] {
            let wire = format!("{invalid}\n");
            assert!(decode_conversation_envelope(&wire).is_err());
            assert!(trogonai_harness_session::conversation_frame::decode_conversation_frame(&wire).is_err());
        }
        let duplicate = line.replacen(
            "\"logical_memory\":{",
            "\"logical_memory\":null,\"logical_memory\":{",
            1,
        );
        assert_ne!(duplicate, line);
        assert!(decode_conversation_envelope(&duplicate).is_err());
    });
}

const V3_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn v3_image() -> trogonai_harness_types::ToolImage {
    trogonai_harness_types::ToolImage {
        data: V3_PNG.to_owned(),
        mime_type: "image/png".to_owned(),
    }
}

fn v3_image_turn() -> HistoryTurn {
    let mut turn = read_turn("image-read", "Image attached");
    let step = &mut turn.execution_mut().unwrap().tool_steps[0];
    step.tool_calls[0].arguments_json = r#"{"path":"example.png"}"#.to_owned();
    let result = &mut step.tool_results[0];
    result.memory =
        trogonai_harness_types::memory::ToolResultMemory::inline(result.output.len(), result.output.len(), false)
            .carrying(vec![v3_image()]);
    turn
}

#[test]
fn image_progress_checkpoint_reopen_preserves_exact_tool_memory() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut expected = state("image-v3-progress");
        let revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        let turn = v3_image_turn();
        expected.recovery_checkpoint = Some(RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(1).unwrap(),
            user: UserTurn::new("Read example.png"),
            assistant_source: DurableBytes::new("partial"),
            execution: turn.execution().unwrap().clone(),
            cause: ModelRecoveryCause::NetworkInterrupted,
            action: ModelRecoveryAction::Paused,
            tool_state: RecoveryToolState::None,
            authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("rust/fixture1").unwrap()),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
        });
        expected.updated_at = UnixMillis::new(30);
        let checkpoint_bytes = encoded(&expected);
        assert!(checkpoint_bytes.len() < trogonai_harness_session::store_types::MAX_SESSION_BYTES);
        assert_eq!(
            decoded(&checkpoint_bytes),
            expected,
            "codec16 exact typed positive control before native publication"
        );
        adapter
            .commit_encoded(&checkpoint_bytes, Some(&revision))
            .await
            .unwrap();
        let fresh = harness.adapter().await;
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            decoded(&fresh.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected,
            "live checkpoint must retain exact images, original absent handle, authority and provider attempts"
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        let directory = harness.directory(&expected.id);
        let raw: serde_json::Value = serde_json::from_slice(&directory.read("recovery.json").unwrap()).unwrap();
        let control =
            trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&raw["checkpoint"]).unwrap();
        assert_eq!(
            Some(control),
            expected.recovery_checkpoint,
            "matching recovery control cannot override canonical exact memory with a spilled shape"
        );
    });
}

fn v3_image_descriptor(directory: &MemoryPrivateDir) -> (serde_json::Value, String) {
    let events = directory.read("events.jsonl").unwrap();
    let mut frames: Vec<serde_json::Value> = std::str::from_utf8(&events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|value| value["schema_version"] == 7 && value["event"]["tool_result"]["call_id"] == "image-read")
        .collect();
    assert_eq!(
        frames.len(),
        1,
        "fixture must identify one authoritative image descriptor"
    );
    let value = frames.pop().unwrap();
    let handle = value["event"]["tool_result"]["tool_image_handle"]
        .as_str()
        .unwrap()
        .to_owned();
    (value, handle)
}

async fn v3_seed_inline_image(id: &str) -> (Harness, NativeEmbedSessionStore, DurableSessionState, ContentHash) {
    let harness = Harness::new();
    let adapter = harness.adapter().await;
    let mut expected = state(id);
    let base_revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
    assert_eq!(
        decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
        expected,
        "ordinary native positive control"
    );
    expected.updated_at = UnixMillis::new(30);
    expected.history = DurableHistory::new(vec![v3_image_turn()]);
    assert!(encoded(&expected).len() < trogonai_harness_session::store_types::MAX_SESSION_BYTES);
    assert_eq!(decoded(&encoded(&expected)), expected, "exact pure codec image premise");
    let revision = adapter
        .commit_encoded(&encoded(&expected), Some(&base_revision))
        .await
        .expect("bounded image history is an ordinary native commit");
    let loaded = adapter.load_encoded(&expected.id).await.unwrap().unwrap();
    assert_eq!(
        decoded(&loaded.value),
        expected,
        "native publication must restore exact original image memory"
    );
    assert_eq!(loaded.revision, revision);
    assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
    assert_eq!(loaded.value, encoded(&expected));
    (harness, adapter, expected, revision)
}

#[test]
fn image_v3_preserves_logical_inline_memory_and_changes_cas_for_image_only_updates() {
    block_on(async {
        let (harness, adapter, mut expected, revision) = v3_seed_inline_image("image-v3-cas").await;
        let result = &expected.history.turns()[0].execution().unwrap().tool_steps[0].tool_results[0];
        assert!(result.memory.image_handle().is_none());
        assert_eq!(result.memory.images(), &[v3_image()]);
        let directory = harness.directory(&expected.id);
        let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
        assert_eq!(metadata["schema_version"], 9);
        assert_eq!(metadata["tool_memory"], "tool-memory-v1");
        assert_eq!(metadata["read_projection"], "logical-read-v3");
        let (frame, handle) = v3_image_descriptor(&directory);
        let artifact = directory.dir("tool-results").unwrap().read(&handle).unwrap();
        let binding = &frame["read_projection"]["image_artifact"];
        assert_eq!(binding["handle"], handle);
        assert_eq!(binding["encoded_bytes"].as_u64(), Some(artifact.len() as u64));
        assert_eq!(
            serde_json::from_value::<ContentHash>(binding["sha256"].clone()).unwrap(),
            ContentHash::of(&artifact)
        );
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        assert_eq!(
            snapshot(harness.home.as_ref()),
            before,
            "pure image load cannot repair or rewrite"
        );
        let memory = &mut expected.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0].memory;
        *memory = memory.clone().carrying(vec![v3_image(), v3_image()]);
        let updated = adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        assert_ne!(
            updated, revision,
            "only the image vector changed, so it must change content CAS"
        );
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            adapter.commit_encoded(&encoded(&expected), Some(&revision)).await,
            Err(trogonai_harness_session::native_embed::NativeEmbedSessionStoreError::RevisionConflict)
        );
        assert_eq!(
            snapshot(harness.home.as_ref()),
            before,
            "stale image CAS must not publish"
        );
        let loaded = adapter.load_encoded(&expected.id).await.unwrap().unwrap();
        assert_eq!(loaded.revision, updated);
        assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
        assert_eq!(decoded(&loaded.value), expected);
    });
}

#[test]
fn image_v3_saved_handle_only_does_not_invent_inline_images_and_reader_never_downgrades() {
    block_on(async {
        let (harness, adapter, mut expected, mut revision) = v3_seed_inline_image("image-v3-saved").await;
        let (_, handle) = v3_image_descriptor(&harness.directory(&expected.id));
        let output_bytes = expected.history.turns()[0].execution().unwrap().tool_steps[0].tool_results[0]
            .output
            .len();
        expected.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0].memory =
            trogonai_harness_types::memory::ToolResultMemory::inline(output_bytes, output_bytes, false)
                .saving_images(&handle);
        revision = adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        let loaded = adapter.load_encoded(&expected.id).await.unwrap().unwrap();
        assert_eq!(
            decoded(&loaded.value),
            expected,
            "saved handle alone is a distinct logical memory state"
        );
        assert!(
            decoded(&loaded.value).history.turns()[0]
                .execution()
                .unwrap()
                .tool_steps[0]
                .tool_results[0]
                .memory
                .images()
                .is_empty()
        );
        let memory = &mut expected.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0].memory;
        *memory = memory.clone().carrying(vec![v3_image()]);
        revision = adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected,
            "inline plus saved handle must also remain exact"
        );
        let mut turns = expected.history.turns().to_vec();
        turns.push(readonly_turn("list_files", PersistedToolStatus::Success));
        expected.history = DurableHistory::new(turns);
        revision = adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        let fresh = harness.adapter().await;
        let before = snapshot(harness.home.as_ref());
        let loaded = fresh.load_encoded(&expected.id).await.unwrap().unwrap();
        assert_eq!(loaded.value, encoded(&expected));
        assert_eq!(loaded.revision, revision);
        assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
        assert_eq!(snapshot(harness.home.as_ref()), before);
        let directory = harness.directory(&expected.id);
        let joined: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
        assert_eq!(
            joined["read_projection"], "logical-read-v3",
            "adding a V2 text turn cannot lower an Images reader"
        );
        expected.preferences.fast_mode = true;
        revision = fresh
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        let rewritten: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
        assert_eq!(
            rewritten["read_projection"], "logical-read-v3",
            "a preference rewrite retains the maximum reader"
        );
        expected.history = DurableHistory::default();
        let removed_revision = adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        let loaded = fresh.load_encoded(&expected.id).await.unwrap().unwrap();
        assert_eq!(loaded.revision, removed_revision);
        assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
        assert_eq!(loaded.value, encoded(&expected));
        let directory = harness.directory(&expected.id);
        let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
        assert_eq!(metadata["schema_version"], 9);
        assert_eq!(metadata["tool_memory"], "tool-memory-v1");
        assert_eq!(
            metadata["read_projection"], "logical-read-v3",
            "history removal cannot lower the reader"
        );
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
    });
}

#[test]
fn image_v3_missing_or_corrupt_native_artifacts_refuse_without_repair() {
    block_on(async {
        for missing in [false, true] {
            let id = if missing {
                "image-v3-missing"
            } else {
                "image-v3-corrupt"
            };
            let (harness, adapter, expected, revision) = v3_seed_inline_image(id).await;
            let (_, handle) = v3_image_descriptor(&harness.directory(&expected.id));
            let directory = adapter.session_store().open_session_dir(&expected.id).await.unwrap();
            let mut capability = SessionChildCapability::init(directory, "/session", ChildMode::Writable)
                .await
                .unwrap();
            if missing {
                capability
                    .delete(ManagedChildKind::ToolResults, &ManagedName::new(&handle).unwrap())
                    .await
                    .unwrap();
            } else {
                capability
                    .atomic_replace(
                        ManagedChildKind::ToolResults,
                        &ManagedName::new(&handle).unwrap(),
                        b"[]",
                    )
                    .await
                    .unwrap();
            }
            drop(capability);
            let before = snapshot(harness.home.as_ref());
            assert_eq!(
                adapter.load_encoded(&expected.id).await,
                Err(trogonai_harness_session::native_embed::NativeEmbedSessionStoreError::Malformed)
            );
            assert_eq!(
                snapshot(harness.home.as_ref()),
                before,
                "load must neither re-create images nor mark data unavailable"
            );
            assert_eq!(
                adapter.commit_encoded(&encoded(&expected), Some(&revision)).await,
                Err(trogonai_harness_session::native_embed::NativeEmbedSessionStoreError::Malformed)
            );
            assert_eq!(
                snapshot(harness.home.as_ref()),
                before,
                "refused current image state cannot be overwritten"
            );
        }
        for (index, rows) in [
            serde_json::json!([{"type":"image","data":V3_PNG,"mimeType":"image/png","unknown":true}]),
            serde_json::json!([{"type":"resource","data":V3_PNG,"mimeType":"image/png"}]),
            serde_json::json!([{"type":"image","data":V3_PNG,"mimeType":"image/png","mime_type":"image/png"}]),
        ]
        .into_iter()
        .enumerate()
        {
            let (harness, adapter, mut expected, revision) =
                v3_seed_inline_image(&format!("image-v3-shape-{index}")).await;
            let (_, original_handle) = v3_image_descriptor(&harness.directory(&expected.id));
            let bytes = serde_json::to_vec(&rows).unwrap();
            let digest = ContentHash::of(&bytes);
            let handle = ArtifactHandle::new(original_handle, ".txt")
                .unwrap()
                .content_addressed(&digest);
            assert!(handle.matches_digest(&digest));
            let directory = adapter.session_store().open_session_dir(&expected.id).await.unwrap();
            let mut capability = SessionChildCapability::init(directory, "/session", ChildMode::Writable)
                .await
                .unwrap();
            capability
                .atomic_replace(
                    ManagedChildKind::ToolResults,
                    &ManagedName::new(handle.as_str()).unwrap(),
                    &bytes,
                )
                .await
                .unwrap();
            drop(capability);
            let result = &mut expected.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0];
            result.memory = trogonai_harness_types::memory::ToolResultMemory::inline(
                result.output.len(),
                result.output.len(),
                false,
            )
            .saving_images(handle.as_str());
            assert_eq!(decoded(&encoded(&expected)), expected);
            let (counted, opens) = v3_count_image_opens(&harness, handle.as_str()).await;
            let before = snapshot(harness.home.as_ref());
            assert_eq!(
                counted.commit_encoded(&encoded(&expected), Some(&revision)).await,
                Err(trogonai_harness_session::native_embed::NativeEmbedSessionStoreError::Malformed)
            );
            assert!(
                opens.load(std::sync::atomic::Ordering::SeqCst) > 0,
                "strict native shape rejection must actually open the fully digest-matching candidate artifact"
            );
            assert_eq!(
                snapshot(harness.home.as_ref()),
                before,
                "failed prepared image shape cannot publish or repair"
            );
        }
    });
}

#[test]
fn image_v3_saved_artifact_requires_the_full_hash_not_only_its_handle_prefix() {
    block_on(async {
        let (harness, adapter, mut expected, revision) = v3_seed_inline_image("image-v3-fullhash").await;
        let directory = harness.directory(&expected.id);
        let (_, handle) = v3_image_descriptor(&directory);
        let result = &mut expected.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0];
        result.memory =
            trogonai_harness_types::memory::ToolResultMemory::inline(result.output.len(), result.output.len(), false)
                .saving_images(&handle);
        adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        let (counted, opens) = v3_count_image_opens(&harness, &handle).await;
        let before_control = snapshot(harness.home.as_ref());
        assert_eq!(
            counted.load_encoded(&expected.id).await.unwrap().unwrap().value,
            encoded(&expected)
        );
        assert!(
            opens.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "counted native path must read the valid saved-only artifact"
        );
        assert_eq!(snapshot(harness.home.as_ref()), before_control);
        opens.store(0, std::sync::atomic::Ordering::SeqCst);
        let (mut frame, _) = v3_image_descriptor(&directory);
        let original: ContentHash =
            serde_json::from_value(frame["read_projection"]["image_artifact"]["sha256"].clone()).unwrap();
        let mut bytes = *original.as_bytes();
        bytes[31] ^= 1;
        let wrong = ContentHash::from_bytes(bytes);
        assert_ne!(wrong, original);
        assert!(
            ArtifactHandle::new(&handle, ".txt").unwrap().matches_digest(&wrong),
            "the existing short handle prefix deliberately still matches"
        );
        frame["read_projection"]["image_artifact"]["sha256"] = serde_json::to_value(wrong).unwrap();
        let tampered = format!("{frame}\n");
        assert!(
            decode_conversation_envelope(&tampered).is_ok(),
            "well-shaped binding must be checked against actual artifact bytes by the native reader"
        );
        let events = directory.read("events.jsonl").unwrap();
        let mut replaced = 0;
        let rewritten: String = std::str::from_utf8(&events)
            .unwrap()
            .split_inclusive('\n')
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                if value["schema_version"] == 7 && value["event"]["tool_result"]["call_id"] == "image-read" {
                    replaced += 1;
                    tampered.clone()
                } else {
                    line.to_owned()
                }
            })
            .collect();
        assert_eq!(replaced, 1);
        directory.put_file("events.jsonl", rewritten.into_bytes(), Mode::PRIVATE_FILE);
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            counted.load_encoded(&expected.id).await,
            Err(trogonai_harness_session::native_embed::NativeEmbedSessionStoreError::Malformed)
        );
        assert!(
            opens.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "refusal must reach the actual artifact after the well-shaped frame premise"
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn image_v3_wire_and_metadata_cannot_be_downgraded_or_extended_ambiguously() {
    block_on(async {
        let (harness, adapter, expected, _) = v3_seed_inline_image("image-v3-reader-fence").await;
        let directory = harness.directory(&expected.id);
        let (original, _) = v3_image_descriptor(&directory);
        let mut downgraded = original.clone();
        downgraded["schema_version"] = 6.into();
        let mut unknown = original.clone();
        unknown["read_projection"]["image_artifact"]["unknown"] = true.into();
        for invalid in [downgraded, unknown] {
            assert!(decode_conversation_envelope(&format!("{invalid}\n")).is_err());
        }
        let original_text = format!("{original}\n");
        for key in ["image_artifact", "encoded_bytes"] {
            assert!(decode_conversation_envelope(&original_text).is_ok());
            let original_value = if key == "image_artifact" {
                &original["read_projection"][key]
            } else {
                &original["read_projection"]["image_artifact"][key]
            };
            assert!(!original_value.is_null());
            let needle = format!("\"{key}\":");
            let field = format!("{needle}{}", serde_json::to_string(original_value).unwrap());
            assert_eq!(original_text.matches(&needle).count(), 1);
            assert_eq!(original_text.matches(&field).count(), 1);
            let duplicate = original_text.replacen(&field, &format!("{field},{field}"), 1);
            assert_eq!(duplicate.matches(&needle).count(), 2);
            assert_eq!(duplicate.matches(&field).count(), 2);
            let values: Vec<serde_json::Value> = duplicate
                .match_indices(&needle)
                .map(|(offset, _)| {
                    serde_json::Deserializer::from_str(&duplicate[offset + needle.len()..])
                        .into_iter::<serde_json::Value>()
                        .next()
                        .unwrap()
                        .unwrap()
                })
                .collect();
            assert_eq!(values.len(), 2);
            for value in values {
                assert_eq!(&value, original_value);
            }
            assert!(decode_conversation_envelope(&duplicate).is_err());
        }
        let mut absent_binding = original.clone();
        absent_binding["read_projection"]
            .as_object_mut()
            .unwrap()
            .remove("image_artifact");
        assert!(decode_conversation_envelope(&format!("{absent_binding}\n")).is_err());
        let metadata_bytes = directory.read("session.json").unwrap();
        let mut metadata: serde_json::Value = serde_json::from_slice(&metadata_bytes).unwrap();
        let mut missing = metadata.clone();
        missing.as_object_mut().unwrap().remove("tool_memory");
        assert!(trogonai_harness_session::decode_session_metadata(&missing.to_string()).is_err());
        let mut absent_reader = metadata.clone();
        absent_reader.as_object_mut().unwrap().remove("read_projection");
        let mut floor_eight = metadata.clone();
        floor_eight["schema_version"] = 8.into();
        assert!(trogonai_harness_session::decode_session_metadata(&floor_eight.to_string()).is_err());
        metadata["read_projection"] = "logical-read-v2".into();
        for invalid in [missing, absent_reader, floor_eight, metadata] {
            directory.put_file("session.json", invalid.to_string().into_bytes(), Mode::PRIVATE_FILE);
            let before = snapshot(harness.home.as_ref());
            assert_eq!(
                adapter.load_encoded(&expected.id).await,
                Err(trogonai_harness_session::native_embed::NativeEmbedSessionStoreError::Malformed)
            );
            assert_eq!(
                snapshot(harness.home.as_ref()),
                before,
                "neither bare metadata9, an older marker nor missing tokens can admit frame7 or repair a pure load"
            );
        }
    });
}

async fn v3_count_image_opens(
    harness: &Harness,
    handle: &str,
) -> (NativeEmbedSessionStore, Arc<std::sync::atomic::AtomicUsize>) {
    let counted = trogonai_harness_host::private_state::counting::CountingPrivateDir::wrap(harness.home.clone());
    let root = SessionsRoot::from_home(counted.as_ref(), "/home/fixture", OpenMode::Writable)
        .await
        .unwrap();
    let store = SessionStore::new(root, WorkspaceRoot::new("/workspace").unwrap(), Arc::new(Settings));
    let opens = Arc::new(AtomicUsize::new(0));
    let seen = opens.clone();
    let suffix = format!("/tool-results/{handle}");
    counted.on_open(move |path| {
        if path.as_str().ends_with(&suffix) {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    let clock = FixedClock::new();
    (
        NativeEmbedSessionStore::new(
            store,
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            CancelToken::new(),
            Arc::new(Tracer::disabled()),
        ),
        opens,
    )
}

#[test]
fn image_v3_retains_whole_state_and_preimage_materialization_bounds() {
    block_on(async {
        assert_eq!(MAX_SESSION_BYTES, 512 * 1024);
        let (harness, _adapter, mut expected, revision) = v3_seed_inline_image("image-v3-bounds").await;
        let (_, handle) = v3_image_descriptor(&harness.directory(&expected.id));
        let (counted, opens) = v3_count_image_opens(&harness, &handle).await;
        let before_control = snapshot(harness.home.as_ref());
        let loaded = counted.load_encoded(&expected.id).await.unwrap().unwrap();
        assert_eq!(loaded.value, encoded(&expected));
        assert_eq!(loaded.revision, revision);
        assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
        assert!(
            opens.load(Ordering::SeqCst) > 0,
            "the counted path must detect an actual successful image artifact open"
        );
        assert_eq!(snapshot(harness.home.as_ref()), before_control);
        opens.store(0, Ordering::SeqCst);
        let memory = &mut expected.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0].memory;
        *memory = memory.clone().carrying(vec![trogonai_harness_types::ToolImage {
            data: "A".repeat(MAX_SESSION_BYTES),
            mime_type: "image/png".to_owned(),
        }]);
        let oversized = encoded(&expected);
        assert!(oversized.len() > MAX_SESSION_BYTES);
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            counted.commit_encoded(&oversized, Some(&revision)).await,
            Err(NativeEmbedSessionStoreError::TooLarge)
        );
        assert_eq!(
            opens.load(Ordering::SeqCst),
            0,
            "oversized replacement must fail before reading current image bodies"
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        let directory = harness.directory(&expected.id);
        directory
            .dir("tool-results")
            .unwrap()
            .put_file(&handle, vec![b'A'; MAX_SESSION_BYTES + 1], Mode::PRIVATE_FILE);
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            counted.load_encoded(&expected.id).await,
            Err(NativeEmbedSessionStoreError::TooLarge)
        );
        assert_eq!(
            opens.load(Ordering::SeqCst),
            0,
            "oversized stored image must be refused from stat before body allocation"
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

async fn v3_checkpoint_reader_fixture(
    id: &str,
) -> (Harness, NativeEmbedSessionStore, DurableSessionState, ContentHash) {
    let harness = Harness::new();
    let adapter = harness.adapter().await;
    let mut expected = state(id);
    let revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
    assert_eq!(
        decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
        expected
    );
    let turn = v3_image_turn();
    expected.recovery_checkpoint = Some(RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(1).unwrap(),
        user: UserTurn::new("Read example.png"),
        assistant_source: DurableBytes::new("partial"),
        execution: turn.execution().unwrap().clone(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::Paused,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("rust/fixture1").unwrap()),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
    });
    expected.updated_at = UnixMillis::new(30);
    let checkpoint_bytes = encoded(&expected);
    assert!(checkpoint_bytes.len() < trogonai_harness_session::store_types::MAX_SESSION_BYTES);
    assert_eq!(
        decoded(&checkpoint_bytes),
        expected,
        "codec16 exact typed positive control before native publication"
    );
    adapter
        .commit_encoded(&checkpoint_bytes, Some(&revision))
        .await
        .unwrap();
    let fresh = harness.adapter().await;
    let before = snapshot(harness.home.as_ref());
    assert_eq!(
        decoded(&fresh.load_encoded(&expected.id).await.unwrap().unwrap().value),
        expected,
        "live checkpoint must retain exact images, original absent handle, authority and provider attempts"
    );
    assert_eq!(snapshot(harness.home.as_ref()), before);
    let directory = harness.directory(&expected.id);
    let raw: serde_json::Value = serde_json::from_slice(&directory.read("recovery.json").unwrap()).unwrap();
    let control = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&raw["checkpoint"]).unwrap();
    assert_eq!(
        Some(control),
        expected.recovery_checkpoint,
        "matching recovery control cannot override canonical exact memory with a spilled shape"
    );

    assert!(
        expected.history.is_empty(),
        "checkpoint-only premise has no completed history"
    );
    let events = directory.read("events.jsonl").unwrap();
    let frames: Vec<serde_json::Value> = std::str::from_utf8(&events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(!frames.is_empty());
    assert!(
        frames.iter().all(|frame| frame["schema_version"] != 7),
        "checkpoint-only premise must not depend on frame7 reader validation"
    );
    let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
    assert_eq!(metadata["schema_version"], 9);
    assert_eq!(metadata["tool_memory"], "tool-memory-v1");
    assert_eq!(metadata["read_projection"], "logical-read-v3");
    let loaded = fresh.load_encoded(&expected.id).await.unwrap().unwrap();
    assert_eq!(loaded.value, encoded(&expected));
    assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
    (harness, fresh, expected, loaded.revision)
}

async fn v3_checkpoint_requires_reader(id: &str, reader: Option<&str>) {
    let (harness, adapter, expected, _) = v3_checkpoint_reader_fixture(id).await;
    let directory = harness.directory(&expected.id);
    let mut metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
    if let Some(reader) = reader {
        metadata["read_projection"] = reader.into();
    } else {
        metadata.as_object_mut().unwrap().remove("read_projection");
    }
    assert!(
        trogonai_harness_session::decode_session_metadata(&metadata.to_string()).is_ok(),
        "older metadata shape is independently supported; actual checkpoint owns the stronger requirement"
    );
    directory.put_file("session.json", metadata.to_string().into_bytes(), Mode::PRIVATE_FILE);
    let before = snapshot(harness.home.as_ref());
    assert_eq!(
        adapter.load_encoded(&expected.id).await,
        Err(trogonai_harness_session::native_embed::NativeEmbedSessionStoreError::Malformed),
        "image-bearing checkpoint without frame7 must require its exact V3 reader marker"
    );
    assert_eq!(
        snapshot(harness.home.as_ref()),
        before,
        "downgraded checkpoint refusal must not rewrite metadata, controls or artifacts"
    );
}

#[test]
fn image_v3_checkpoint_without_frame7_refuses_v2_reader_metadata() {
    block_on(v3_checkpoint_requires_reader(
        "image-checkpoint-v2-downgrade",
        Some("logical-read-v2"),
    ));
}

#[test]
fn image_v3_checkpoint_without_frame7_refuses_bare_metadata9() {
    block_on(v3_checkpoint_requires_reader("image-checkpoint-reader-absent", None));
}

fn denied_native_state(id: &str, name: &str) -> DurableSessionState {
    let mut expected = state(id);
    expected.updated_at = UnixMillis::new(30);
    expected.history = DurableHistory::new(vec![readonly_turn(name, PersistedToolStatus::Denied)]);
    expected.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0].permission_feedback =
        vec!["Permission denied by fixture".to_owned()];
    expected
}

fn denied_native_frame(directory: &MemoryPrivateDir) -> serde_json::Value {
    let events = directory.read("events.jsonl").unwrap();
    std::str::from_utf8(&events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|value| value["event"]["tool_result"]["status"] == "denied")
        .unwrap()
}

#[test]
fn readonly_denied_requires_v3_without_an_image_binding_and_preserves_exact_state() {
    block_on(async {
        for (index, name) in ["read_file", "list_files", "glob_files", "grep_files"]
            .into_iter()
            .enumerate()
        {
            let harness = Harness::new();
            let adapter = harness.adapter().await;
            let expected = denied_native_state(&format!("denied-v3-{index}"), name);
            let empty = state(expected.id.as_str());
            let revision = adapter.commit_encoded(&encoded(&empty), None).await.unwrap();
            assert_eq!(
                decoded(&adapter.load_encoded(&empty.id).await.unwrap().unwrap().value),
                empty,
                "ordinary native positive control"
            );
            let committed = adapter
                .commit_encoded(&encoded(&expected), Some(&revision))
                .await
                .unwrap();
            let before = snapshot(harness.home.as_ref());
            let loaded = harness
                .adapter()
                .await
                .load_encoded(&expected.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(loaded.revision, committed);
            assert_eq!(loaded.revision, ContentHash::of(&loaded.value));
            assert_eq!(
                decoded(&loaded.value),
                expected,
                "Denied status, memory and permission feedback must remain exact"
            );
            assert_eq!(snapshot(harness.home.as_ref()), before);
            let directory = harness.directory(&expected.id);
            let frame = denied_native_frame(&directory);
            assert_eq!(frame["schema_version"], 7);
            assert!(
                frame["read_projection"]
                    .as_object()
                    .unwrap()
                    .contains_key("image_artifact")
            );
            assert!(
                frame["read_projection"]["image_artifact"].is_null(),
                "text denial has no image binding or digest"
            );
            assert_eq!(frame["event"]["tool_result"]["provider_native"], false);
            assert!(
                !frame["event"]["tool_result"]
                    .as_object()
                    .unwrap()
                    .contains_key("review_feedback")
            );
            let envelope = decode_conversation_envelope(&format!("{frame}\n")).unwrap();
            let ConversationEvent::ToolResult(result) = envelope.event else {
                panic!("the native Denied frame must decode as a typed tool result");
            };
            assert!(!result.review_feedback);
            let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
            assert_eq!(metadata["schema_version"], 9);
            assert_eq!(metadata["tool_memory"], "tool-memory-v1");
            assert_eq!(metadata["read_projection"], "logical-read-v3");
            assert!(
                directory
                    .dir("tool-results")
                    .unwrap()
                    .names()
                    .iter()
                    .all(|name| !name.starts_with("image-")),
                "do not fabricate an image artifact for Denied text"
            );
        }
    });
}

#[test]
fn denied_v3_does_not_change_v1_v2_or_accept_unsafe_flags() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let expected = denied_native_state("denied-v3-flags", "read_file");
        let revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        let original = denied_native_frame(&harness.directory(&expected.id));
        assert!(decode_conversation_envelope(&format!("{original}\n")).is_ok());
        for version in [5, 6] {
            let mut invalid = original.clone();
            invalid["schema_version"] = version.into();
            let projection = invalid["read_projection"].as_object_mut().unwrap();
            projection.remove("image_artifact");
            if version == 5 {
                projection.remove("logical_memory");
            }
            assert!(
                decode_conversation_envelope(&format!("{invalid}\n")).is_err(),
                "older projected readers must not acquire Denied semantics"
            );
        }
        let mut missing = original.clone();
        missing["read_projection"]
            .as_object_mut()
            .unwrap()
            .remove("image_artifact");
        assert!(decode_conversation_envelope(&format!("{missing}\n")).is_err());
        let mut memory_review = original;
        memory_review["read_projection"]["logical_memory"]["review_feedback"] = true.into();
        assert!(decode_conversation_envelope(&format!("{memory_review}\n")).is_err());
        for bad in 0..4 {
            let mut replacement = expected.clone();
            let step = &mut replacement.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0];
            match bad {
                0 => step.tool_results[0].provider_native = true,
                1 => step.tool_results[0].review_feedback = true,
                2 => {
                    step.tool_calls[0].name = ToolName::new("write_file").unwrap();
                    step.tool_results[0].tool_name = ToolName::new("write_file").unwrap();
                }
                _ => {
                    step.tool_results[0].memory = step.tool_results[0].memory.clone().carrying(vec![v3_image()]);
                }
            }
            let before = snapshot(harness.home.as_ref());
            assert_eq!(
                adapter.commit_encoded(&encoded(&replacement), Some(&revision)).await,
                Err(NativeEmbedSessionStoreError::Malformed)
            );
            assert_eq!(
                snapshot(harness.home.as_ref()),
                before,
                "unsafe Denied shape must refuse before publication"
            );
        }
    });
}

#[test]
fn denied_v3_to_v2_text_join_keeps_the_maximum_reader_requirement() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut expected = denied_native_state("denied-v3-text-join", "read_file");
        let revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        expected.history = DurableHistory::new(vec![readonly_turn("list_files", PersistedToolStatus::Success)]);
        adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        let directory = harness.directory(&expected.id);
        let events = directory.read("events.jsonl").unwrap();
        let versions: Vec<_> = std::str::from_utf8(&events)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["event"]
                    .get("tool_result")
                    .is_some()
                    .then(|| value["schema_version"].as_u64().unwrap())
            })
            .collect();
        assert_eq!(
            versions,
            vec![6],
            "the replacement must exercise the actual V2 text writer join"
        );
        let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
        assert_eq!(metadata["schema_version"], 9);
        assert_eq!(metadata["tool_memory"], "tool-memory-v1");
        assert_eq!(metadata["read_projection"], "logical-read-v3");
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
    });
}

#[test]
fn denied_checkpoint_only_writer_selects_the_honest_v3_floor() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut expected = state("denied-v3-checkpoint");
        let revision = adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        let turn = readonly_turn("read_file", PersistedToolStatus::Denied);
        expected.recovery_checkpoint = Some(RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(1).unwrap(),
            user: UserTurn::new("Read protected file"),
            assistant_source: DurableBytes::new("partial"),
            execution: turn.execution().unwrap().clone(),
            cause: ModelRecoveryCause::NetworkInterrupted,
            action: ModelRecoveryAction::Paused,
            tool_state: RecoveryToolState::None,
            authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("rust/fixture1").unwrap()),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
        });
        expected.updated_at = UnixMillis::new(30);
        adapter
            .commit_encoded(&encoded(&expected), Some(&revision))
            .await
            .unwrap();
        let before = snapshot(harness.home.as_ref());
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        let directory = harness.directory(&expected.id);
        let metadata: serde_json::Value = serde_json::from_slice(&directory.read("session.json").unwrap()).unwrap();
        assert_eq!(metadata["schema_version"], 9);
        assert_eq!(metadata["tool_memory"], "tool-memory-v1");
        assert_eq!(metadata["read_projection"], "logical-read-v3");
        let events = directory.read("events.jsonl").unwrap();
        assert!(
            std::str::from_utf8(&events).unwrap().lines().all(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["schema_version"] != 7
            }),
            "the fixture has no completed-history frame7"
        );
    });
}

#[test]
fn successful_image_v3_still_requires_its_real_binding() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut expected = state("denied-patch-image-control");
        expected.updated_at = UnixMillis::new(30);
        expected.history = DurableHistory::new(vec![v3_image_turn()]);
        adapter.commit_encoded(&encoded(&expected), None).await.unwrap();
        assert_eq!(
            decoded(&adapter.load_encoded(&expected.id).await.unwrap().unwrap().value),
            expected
        );
        let events = harness.directory(&expected.id).read("events.jsonl").unwrap();
        let original = std::str::from_utf8(&events)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|value| value["schema_version"] == 7)
            .unwrap();
        assert!(original["read_projection"]["image_artifact"].is_object());
        assert!(decode_conversation_envelope(&format!("{original}\n")).is_ok());
        let mut missing = original.clone();
        missing["read_projection"]
            .as_object_mut()
            .unwrap()
            .remove("image_artifact");
        let mut null = original.clone();
        null["read_projection"]["image_artifact"] = serde_json::Value::Null;
        let mut corrupt = original;
        corrupt["read_projection"]["image_artifact"]["sha256"][31] =
            ((corrupt["read_projection"]["image_artifact"]["sha256"][31]
                .as_u64()
                .unwrap()
                + 1)
                % 256)
                .into();
        for invalid in [missing, null, corrupt] {
            assert!(
                decode_conversation_envelope(&format!("{invalid}\n")).is_err(),
                "Denied text cannot loosen image Success integrity"
            );
        }
    });
}
