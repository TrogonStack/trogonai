//! Canonical native persistence must retain logical history alongside stored artifacts.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::compaction::build_compacted_summary_turn;
use trogonai_harness_session::conversation_event::{
    ArtifactCompleteness, ConversationEvent, decode_conversation_envelope,
};
use trogonai_harness_session::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::execution_externalization::externalize_conversation_turn_results;
use trogonai_harness_session::history_messages::append_history_messages;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::native_embed::{NativeEmbedSessionStore, NativeEmbedSessionStoreError};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_types::chat::{Message, ToolCall};
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::reads::ReadCoverage;
use trogonai_harness_types::tool_output::{ToolReadEvidence, ToolResultObservations};
use trogonai_harness_types::{
    ArtifactHandle, AssistantHistoryTurn, ContentHash, HistoryTurn, ModelId, PersistedToolResult, PersistedToolStatus,
    Profile, SessionId, ToolCallId, ToolName, UnixMillis, UserTurn,
};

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

#[test]
fn raw_update_preserves_inline_read_memory_and_stages_real_artifact() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut next = state("raw-read-update");
        let revision = adapter.commit_encoded(&encoded(&next), None).await.unwrap();
        assert!(!adapter.load_encoded(&next.id).await.unwrap().unwrap().value.is_empty());

        next.updated_at = UnixMillis::new(30);
        next.history = DurableHistory::new(vec![read_turn("read-update", SOURCE)]);
        assert_eq!(decoded(&encoded(&next)).history, next.history);
        let expected_messages = messages(next.history.context());
        let committed = adapter
            .commit_encoded(&encoded(&next), Some(&revision))
            .await
            .expect("raw canonical replacement must stage inline read results");
        assert_physical_read_result(&harness, &adapter, &next.id, "read-update", SOURCE).await;
        drop(adapter);

        let before_reopen = snapshot(harness.home.as_ref());
        let fresh = harness.adapter().await;
        let stored = fresh.load_encoded(&next.id).await.unwrap().unwrap();
        assert_eq!(stored.revision, committed);
        assert_eq!(stored.revision, ContentHash::of(&stored.value));
        let restored = decoded(&stored.value);
        assert_eq!(restored.history, next.history);
        assert_eq!(messages(restored.history.context()), expected_messages);
        assert_eq!(snapshot(harness.home.as_ref()), before_reopen);
    });
}

#[test]
fn raw_create_preserves_initial_inline_read_memory_and_real_artifact() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut first = state("raw-read-create");
        first.history = DurableHistory::new(vec![read_turn("read-create", SOURCE)]);
        assert_eq!(decoded(&encoded(&first)).history, first.history);
        let revision = adapter
            .commit_encoded(&encoded(&first), None)
            .await
            .expect("raw canonical creation must stage initial inline read results");
        assert_physical_read_result(&harness, &adapter, &first.id, "read-create", SOURCE).await;
        drop(adapter);
        let fresh = harness.adapter().await;
        let stored = fresh.load_encoded(&first.id).await.unwrap().unwrap();
        assert_eq!(stored.revision, revision);
        assert_eq!(decoded(&stored.value).history, first.history);
    });
}

#[test]
fn raw_load_hydrates_prefiled_large_read_and_preserves_full_context_boundary() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut next = state("raw-read-large");
        let revision = adapter.commit_encoded(&encoded(&next), None).await.unwrap();
        let body = format!("{}END_OF_READ\n", SOURCE.repeat(1024));
        let archived_body = format!("{}END_OF_ARCHIVED_READ\n", SOURCE.repeat(512));
        assert!(body.len() > 4 * 1024);
        assert!(archived_body.len() > 4 * 1024);
        let mut read = read_turn("read-large", &body);
        let mut earlier = read_turn("read-archived", &archived_body);
        let directory = adapter.session_store().open_session_dir(&next.id).await.unwrap();
        let mut capability = SessionChildCapability::init(directory, "/session", ChildMode::Writable)
            .await
            .unwrap();
        externalize_conversation_turn_results(&mut read, Some(&mut capability), false)
            .await
            .unwrap();
        externalize_conversation_turn_results(&mut earlier, Some(&mut capability), false)
            .await
            .unwrap();
        next.updated_at = UnixMillis::new(30);
        let summary = build_compacted_summary_turn(None, std::slice::from_ref(&earlier));
        assert_eq!(summary.removed_turn_count, 1);
        assert_eq!(summary.compaction_count, 1);
        assert!(!summary.legacy.root_user_messages_complete);
        assert!(!summary.legacy.permission_feedback_complete);
        let checkpoint = HistoryTurn::CompactedSummary(summary);
        next.history = DurableHistory::new(vec![earlier, checkpoint, read]);
        assert!(next.history.start_context_at(1));
        assert_eq!(decoded(&encoded(&next)).history, next.history);
        let expected_messages = messages(next.history.context());
        let committed = adapter
            .commit_encoded(&encoded(&next), Some(&revision))
            .await
            .expect("authentically prefiled read setup must publish before replay is examined");
        assert_physical_read_result(&harness, &adapter, &next.id, "read-large", &body).await;
        assert_physical_read_result(&harness, &adapter, &next.id, "read-archived", &archived_body).await;
        drop(capability);
        drop(adapter);

        let before_reopen = snapshot(harness.home.as_ref());
        let fresh = harness.adapter().await;
        let stored = fresh.load_encoded(&next.id).await.unwrap().unwrap();
        assert_eq!(stored.revision, committed);
        let restored = decoded(&stored.value);
        assert_eq!(restored.history.context_start(), 1);
        assert_eq!(restored.history.turns().len(), 3);
        let archived_result = &restored.history.turns()[0].execution().unwrap().tool_steps[0].tool_results[0];
        assert_eq!(archived_result.output, archived_body);
        let actual_result = &restored.history.turns()[2].execution().unwrap().tool_steps[0].tool_results[0];
        assert_eq!(actual_result.output, body);
        assert_eq!(restored.history, next.history);
        assert_eq!(messages(restored.history.context()), expected_messages);
        assert_eq!(snapshot(harness.home.as_ref()), before_reopen);
    });
}

#[test]
fn stale_cas_and_malformed_read_descriptors_do_not_mutate_native_storage() {
    block_on(async {
        let harness = Harness::new();
        let adapter = harness.adapter().await;
        let mut current = state("raw-read-refusal");
        let stale = adapter.commit_encoded(&encoded(&current), None).await.unwrap();
        current.updated_at = UnixMillis::new(15);
        let revision = adapter.commit_encoded(&encoded(&current), Some(&stale)).await.unwrap();
        assert_ne!(revision, stale);
        let before = snapshot(harness.home.as_ref());

        let mut next = current.clone();
        next.updated_at = UnixMillis::new(30);
        next.history = DurableHistory::new(vec![read_turn("read-refused", SOURCE)]);
        let valid = encoded(&next);
        assert_eq!(decoded(&valid).history, next.history);
        assert_eq!(
            adapter.commit_encoded(&valid, Some(&stale)).await,
            Err(NativeEmbedSessionStoreError::RevisionConflict)
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);

        let original = std::str::from_utf8(&valid).unwrap();
        assert_eq!(original.matches("\"output_handle\":null").count(), 1);
        let malformed = original.replacen("\"output_handle\":null", "\"output_handle\":\"result-unpaired.txt\"", 1);
        assert!(decode_state(&malformed, DecodeLimits::default()).is_err());
        assert_eq!(
            adapter.commit_encoded(malformed.as_bytes(), Some(&revision)).await,
            Err(NativeEmbedSessionStoreError::Malformed)
        );
        assert_eq!(snapshot(harness.home.as_ref()), before);
        let loaded = adapter.load_encoded(&current.id).await.unwrap().unwrap();
        assert_eq!(loaded.revision, revision);
        assert_eq!(decoded(&loaded.value).history, current.history);
    });
}
