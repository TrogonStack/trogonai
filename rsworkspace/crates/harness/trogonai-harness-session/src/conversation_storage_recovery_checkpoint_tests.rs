use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, Entropy, LeafName, Mode, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn};
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{
    ConversationLanguage, ModelId, ModelRecoveryAction, ModelRecoveryCause, Profile, ToolCall, ToolCallId, ToolImage,
    ToolName, UnixMillis,
};

use crate::authority::read_optional_session_file;
use crate::conversation_event::{
    ConversationAssistant, ConversationEnvelope, ConversationEvent, ConversationTurnCompleted, ConversationUser,
    encode_conversation_frame,
};
use crate::durable::DurableBytes;
use crate::durable_state::{
    DurableSessionPreferences, DurableSessionState, ProviderAttempts, RecoveryCheckpoint,
    RecoveryCheckpointDisposition, RecoveryToolState,
};
use crate::durable_state_codec::encode_recovery_checkpoint;
use crate::event_log::{HistoryTurnCommitted, RecoveryCheckpointSet};
use crate::execution_externalization::spill_recovery_checkpoint_outputs;
use crate::layout::WorkspaceRoot;
use crate::loaded_writable::{LoadedWritableError, LoadedWritableSession, SessionUpdate};
use crate::log::Options;
use crate::log_markers::OpenMode;
use crate::migration::MigrationSettings;
use crate::replay::CommitPosition;
use crate::root::SessionsRoot;
use crate::start::attach_loaded_writable_child_capability;
use crate::store::SessionStore;
use crate::store_types::ResumeOptions;
use crate::turn_authority::TurnAuthority;
use crate::writable::SessionHost;

use super::*;

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(9);
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: trogonai_harness_host::CancelToken,
    tracer: Arc<Tracer>,
    entropy: NoEntropy,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        Self {
            timer: Arc::new(FixedTimer::on(clock.clone())),
            clock: Arc::new(clock),
            cancel: trogonai_harness_host::CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
            entropy: NoEntropy,
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("rust/test1").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn state(id: &str) -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new(id).expect("a session id"),
        workspace(),
        UnixMillis::new(100),
        preferences(),
    )
}

fn home() -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    home
}

fn store_over(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> SessionStore {
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn started(store: &SessionStore, harness: &Harness, session_state: DurableSessionState) -> LoadedWritableSession {
    let mut session = block_on(store.root().start_conversation_session(
        session_state,
        &Options::default(),
        &harness.host(),
    ))
    .expect("a fresh session");
    block_on(attach_loaded_writable_child_capability(
        store.root().display_root(),
        &mut session,
    ))
    .expect("a child hold beside the log");
    session
}

fn base_checkpoint(execution: ExecutionMemory) -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(7).expect("a turn id"),
        user: trogonai_harness_types::execution::UserTurn::new("continue the request"),
        assistant_source: DurableBytes::new("partial"),
        execution,
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::RetryingRequest,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(trogonai_harness_types::ProviderId::Gateway, preferences().model),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("three attempts")),
    }
}

fn read_recovery_sidecar(session: &LoadedWritableSession) -> String {
    let bytes = block_on(read_optional_session_file(
        session.log().store().handle().as_ref(),
        RECOVERY_CHECKPOINT_FILE,
        MAX_RECOVERY_CHECKPOINT_BYTES + 128,
    ))
    .expect("a readable directory")
    .expect("a recovery sidecar");
    String::from_utf8(bytes).expect("utf-8 recovery sidecar")
}

fn replace_memory_file(dir: &MemoryPrivateDir, name: &str, bytes: &[u8]) -> bool {
    if dir.names().iter().any(|candidate| candidate == name) {
        dir.put_file(name, bytes, Mode::PRIVATE_FILE);
        return true;
    }
    dir.names().into_iter().any(|child| {
        dir.dir(&child)
            .is_some_and(|child| replace_memory_file(child.as_ref(), name, bytes))
    })
}

fn remove_memory_file(dir: &MemoryPrivateDir, name: &str) -> bool {
    if dir.names().iter().any(|candidate| candidate == name) {
        let leaf = trogonai_harness_host::private_state::LeafName::new(name).expect("an artifact leaf");
        block_on(dir.remove_child(&leaf)).expect("remove image artifact");
        return true;
    }
    dir.names().into_iter().any(|child| {
        dir.dir(&child)
            .is_some_and(|child| remove_memory_file(child.as_ref(), name))
    })
}

fn find_memory_file(dir: &MemoryPrivateDir, prefix: &str) -> Option<String> {
    if let Some(name) = dir.names().into_iter().find(|candidate| candidate.starts_with(prefix)) {
        return Some(name);
    }
    dir.names().into_iter().find_map(|child| {
        dir.dir(&child)
            .and_then(|child| find_memory_file(child.as_ref(), prefix))
    })
}

#[test]
fn recovery_checkpoint_spills_oversized_tool_outputs_and_reload_restores_them() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut big = vec![b'x'; 8 * 1024];
    big.splice(big.len() - 9.., *b"ENDMARKER");
    let big = String::from_utf8(big).expect("utf-8 body");
    let call = ToolCallId::new("call-big").expect("a call id");
    let tool = ToolName::new("command").expect("a tool name");
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call.clone(), tool.clone(), "{}".to_owned())],
            vec![
                PersistedToolResult::new(call.clone(), tool.clone(), PersistedToolStatus::Success, big.clone()),
                PersistedToolResult::new(
                    ToolCallId::new("call-small").expect("a call id"),
                    tool.clone(),
                    PersistedToolStatus::Success,
                    "tiny output",
                ),
            ],
        )],
        ..ExecutionMemory::default()
    };
    let checkpoint = base_checkpoint(execution);
    let mut session = started(&store, &harness, state("conversation-recovery-spill"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint persisted");
    let sidecar = read_recovery_sidecar(&session);
    assert!(!sidecar.contains("ENDMARKER"));
    assert!(sidecar.contains("tiny output"));
    assert!(sidecar.contains("result-command-"));
    assert!(sidecar.len() < big.len());
    let session_id = session.log().session_id().clone();
    drop(session);

    let resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes");
    let restored = resumed
        .state()
        .recovery_checkpoint
        .as_ref()
        .expect("checkpoint restored");
    let restored_results = &restored.execution.tool_steps[0].tool_results;
    assert_eq!(restored_results[0].output.len(), big.len());
    assert!(restored_results[0].output.ends_with("ENDMARKER"));
    assert_eq!(restored_results[1].output, "tiny output");
}

#[test]
fn an_old_sessions_usage_file_readable_or_broken_is_left_alone_and_does_not_affect_loading() {
    for contents in [&b"{\"schema_version\":2}"[..], &b"{broken accounting"[..]] {
        let home = home();
        let store = store_over(&home, OpenMode::Writable);
        let harness = Harness::new();
        let mut session = started(&store, &harness, state("old-usage-file"));
        block_on(session.append_event(
            SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: ConversationLanguage::default(),
                total_input_tokens: 1,
                total_output_tokens: 1,
                work_id: None,
                turn: trogonai_harness_types::history::HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                    UserTurn::new("saved request"),
                    "saved answer",
                ))),
            }),
            110,
            &harness.tracer,
        ))
        .expect("the turn commits");
        let old_usage_file = LeafName::new("usage-v2.json").expect("a plain name");
        block_on(session.store().replace(&old_usage_file, contents)).expect("an old usage file is planted");
        let session_id = session.log().session_id().clone();
        drop(session);

        let read_only = block_on(store.load_read_only(&session_id, &ResumeOptions::default(), &harness.host()))
            .expect("the session reads back");
        let resumed = block_on(store.root().resume_conversation_for_write(
            &session_id,
            &Options::default(),
            &harness.host(),
        ))
        .expect("the session resumes");

        for state in [&read_only, resumed.state()] {
            let HistoryTurn::Assistant(turn) = &state.history.turns()[0] else {
                panic!("the saved turn is an assistant turn");
            };
            assert_eq!(turn.assistant, "saved answer");
        }
        let retained = block_on(read_optional_session_file(
            resumed.store().handle().as_ref(),
            "usage-v2.json",
            1024,
        ))
        .expect("a readable directory")
        .expect("the old usage file is still there");
        assert_eq!(retained, contents);
    }
}

#[test]
fn a_crashed_first_turn_keeps_its_original_prompt_as_the_title_after_resume() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut checkpoint = base_checkpoint(ExecutionMemory::default());
    checkpoint.user = UserTurn::new("The original durable prompt");
    let mut session = started(&store, &harness, state("crashed-first-title"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("the in-flight prompt is durable");
    let session_id = session.log().session_id().clone();
    drop(session);

    let mut resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("the interrupted conversation resumes");
    let original_prompt = resumed
        .state()
        .recovery_checkpoint
        .as_ref()
        .expect("the durable checkpoint is restored")
        .user
        .clone();
    assert_eq!(original_prompt.text, "The original durable prompt");
    block_on(resumed.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: trogonai_harness_types::ConversationLanguage::default(),
            total_input_tokens: 1,
            total_output_tokens: 1,
            work_id: None,
            turn: trogonai_harness_types::history::HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                original_prompt,
                "completed answer",
            ))),
        }),
        121,
        &harness.tracer,
    ))
    .expect("the resumed original turn commits");

    assert_eq!(
        block_on(resumed.conversation_title())
            .expect("the title can be read")
            .as_deref(),
        Some("The original durable prompt")
    );
    assert_eq!(
        block_on(DisplayMetadata::read_sidecar_or_fallback(resumed.log().store()))
            .expect("catalog display metadata is readable")
            .title(),
        "The original durable prompt"
    );
}

#[test]
fn recovery_checkpoint_externalizes_and_rehydrates_tool_images() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let call = ToolCallId::new("call-image").expect("a call id");
    let tool = ToolName::new("screenshot").expect("a tool name");
    let image = ToolImage {
        data: "aW1hZ2UtYnl0ZXM=".to_owned(),
        mime_type: "image/png".to_owned(),
    };
    let result = PersistedToolResult::new(call.clone(), tool.clone(), PersistedToolStatus::Success, "captured")
        .remembering(ToolResultMemory::inline(8, 8, false).carrying(vec![image.clone()]));
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call, tool, "{}".to_owned())],
            vec![result],
        )],
        ..ExecutionMemory::default()
    };
    let checkpoint = base_checkpoint(execution);
    let mut session = started(&store, &harness, state("conversation-recovery-image"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint persisted");
    let sidecar = read_recovery_sidecar(&session);
    assert!(!sidecar.contains(image.data.as_str()));
    assert!(sidecar.contains("image-result-screenshot-"), "checkpoint: {sidecar}");
    let session_id = session.log().session_id().clone();
    drop(session);

    let resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes");
    let restored = &resumed
        .state()
        .recovery_checkpoint
        .as_ref()
        .expect("checkpoint restored")
        .execution
        .tool_steps[0]
        .tool_results[0]
        .memory;
    assert_eq!(restored.images(), &[image]);
    assert!(restored.image_handle().is_some());
}

#[test]
fn corrupt_tool_image_artifact_is_marked_unavailable_for_provider_reconstruction() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let call = ToolCallId::new("call-missing-image").expect("a call id");
    let tool = ToolName::new("screenshot").expect("a tool name");
    let image = ToolImage {
        data: "aW1hZ2UtYnl0ZXM=".to_owned(),
        mime_type: "image/png".to_owned(),
    };
    let result = PersistedToolResult::new(call.clone(), tool.clone(), PersistedToolStatus::Success, "captured")
        .remembering(ToolResultMemory::inline(8, 8, false).carrying(vec![image]));
    let checkpoint = base_checkpoint(ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call, tool, "{}".to_owned())],
            vec![result],
        )],
        ..ExecutionMemory::default()
    });
    let mut session = started(&store, &harness, state("conversation-missing-image"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint persisted");
    let handle = find_memory_file(home.as_ref(), "image-result-screenshot-").expect("externalized image artifact");
    assert!(replace_memory_file(home.as_ref(), &handle, b"corrupt"));
    let session_id = session.log().session_id().clone();
    drop(session);

    let resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes despite corrupt image artifact");
    let memory = &resumed
        .state()
        .recovery_checkpoint
        .as_ref()
        .expect("checkpoint restored")
        .execution
        .tool_steps[0]
        .tool_results[0]
        .memory;
    assert!(memory.images_unavailable());
    assert!(!memory.has_images());
    assert_eq!(memory.image_handle(), Some(handle.as_str()));
}

#[test]
fn missing_tool_image_artifact_is_marked_unavailable_for_provider_reconstruction() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let call = ToolCallId::new("call-missing-image").expect("a call id");
    let tool = ToolName::new("screenshot").expect("a tool name");
    let image = ToolImage {
        data: "aW1hZ2UtYnl0ZXM=".to_owned(),
        mime_type: "image/png".to_owned(),
    };
    let result = PersistedToolResult::new(call.clone(), tool.clone(), PersistedToolStatus::Success, "captured")
        .remembering(ToolResultMemory::inline(8, 8, false).carrying(vec![image]));
    let checkpoint = base_checkpoint(ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call, tool, "{}".to_owned())],
            vec![result],
        )],
        ..ExecutionMemory::default()
    });
    let mut session = started(&store, &harness, state("conversation-missing-image"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint persisted");
    let handle = find_memory_file(home.as_ref(), "image-result-screenshot-").expect("externalized image artifact");
    assert!(remove_memory_file(home.as_ref(), &handle));
    let session_id = session.log().session_id().clone();
    drop(session);

    let resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes despite missing image artifact");
    let memory = &resumed
        .state()
        .recovery_checkpoint
        .as_ref()
        .expect("checkpoint restored")
        .execution
        .tool_steps[0]
        .tool_results[0]
        .memory;
    assert!(memory.images_unavailable());
    assert!(!memory.has_images());
    assert_eq!(memory.image_handle(), Some(handle.as_str()));
}

#[test]
fn committed_history_externalizes_and_rehydrates_tool_images() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let call = ToolCallId::new("call-image-history").expect("a call id");
    let tool = ToolName::new("screenshot").expect("a tool name");
    let image = ToolImage {
        data: "aGlzdG9yeS1pbWFnZQ==".to_owned(),
        mime_type: "image/webp".to_owned(),
    };
    let result = PersistedToolResult::new(call.clone(), tool.clone(), PersistedToolStatus::Success, "captured")
        .remembering(ToolResultMemory::inline(8, 8, false).carrying(vec![image.clone()]));
    let mut assistant = AssistantHistoryTurn::new(
        trogonai_harness_types::execution::UserTurn::new("capture it"),
        "captured it",
    );
    assistant.execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call, tool, "{}".to_owned())],
            vec![result],
        )],
        ..ExecutionMemory::default()
    };
    let mut turn = HistoryTurn::Assistant(Box::new(assistant));
    let mut session = started(&store, &harness, state("conversation-history-image"));
    block_on(session.prepare_history_turn_for_commit(&mut turn)).expect("tool images externalize");
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn,
        }),
        120,
        &harness.tracer,
    ))
    .expect("turn persisted");
    let session_id = session.log().session_id().clone();
    drop(session);

    let resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes");
    let HistoryTurn::Assistant(restored_turn) = &resumed.state().history.turns()[0] else {
        panic!("assistant turn restored");
    };
    let restored = &restored_turn.execution.tool_steps[0].tool_results[0].memory;
    assert_eq!(restored.images(), &[image]);
    assert!(restored.image_handle().is_some());
}

#[test]
fn oversized_recovery_checkpoint_keeps_the_previous_durable_checkpoint() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let first = base_checkpoint(ExecutionMemory::default());
    let oversized_source = "a".repeat(MAX_RECOVERY_CHECKPOINT_BYTES);
    let mut oversized = first.clone();
    oversized.turn_id = NonZeroU64::new(9).expect("a turn id");
    oversized.assistant_source = DurableBytes::new(oversized_source);
    let mut session = started(&store, &harness, state("conversation-recovery-oversized"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
            checkpoint: first.clone(),
        }),
        120,
        &harness.tracer,
    ))
    .expect("first checkpoint persisted");
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint: oversized }),
        121,
        &harness.tracer,
    ))
    .expect("oversized checkpoint does not fail the session update");
    assert_eq!(
        session
            .state()
            .recovery_checkpoint
            .as_ref()
            .expect("in-memory checkpoint")
            .turn_id,
        NonZeroU64::new(9).expect("a turn id")
    );
    let sidecar = read_recovery_sidecar(&session);
    assert!(sidecar.contains("\"turn_id\":7"));
    assert!(!sidecar.contains("\"turn_id\":9"));
    let session_id = session.log().session_id().clone();
    drop(session);

    let resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes");
    assert_eq!(
        resumed
            .state()
            .recovery_checkpoint
            .as_ref()
            .expect("durable checkpoint")
            .turn_id,
        NonZeroU64::new(7).expect("a turn id")
    );
}

#[test]
fn an_oversized_terminal_intent_is_never_acknowledged_as_durable() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let first = base_checkpoint(ExecutionMemory::default());
    let mut terminal = first.clone();
    terminal.disposition = crate::RecoveryCheckpointDisposition::HistoryOnly;
    terminal.assistant_source = DurableBytes::new("a".repeat(MAX_RECOVERY_CHECKPOINT_BYTES));
    let mut session = started(&store, &harness, state("terminal-intent-too-large"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
            checkpoint: first.clone(),
        }),
        120,
        &harness.tracer,
    ))
    .unwrap();
    assert!(
        block_on(session.append_event(
            SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint: terminal }),
            121,
            &harness.tracer
        ))
        .is_err(),
        "a retirement barrier cannot acknowledge retaining the previous continuable checkpoint"
    );
    assert_eq!(
        session.state().recovery_checkpoint.as_ref().unwrap().disposition,
        crate::RecoveryCheckpointDisposition::Continuable
    );
}

#[test]
fn compaction_prepared_checkpoint_becomes_interrupted_history_on_writable_open() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut checkpoint = base_checkpoint(ExecutionMemory::default());
    checkpoint.cause = ModelRecoveryCause::CompactionPrepared;
    checkpoint.user = trogonai_harness_types::execution::UserTurn::new("summarize this");
    checkpoint.assistant_source = DurableBytes::new("prepared source");
    let mut session = started(&store, &harness, state("conversation-compaction-prepared"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint persisted");
    let session_id = session.log().session_id().clone();
    drop(session);

    let resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes");
    assert!(resumed.state().recovery_checkpoint.is_none());
    let turns = resumed.state().history.turns();
    assert_eq!(turns.len(), 1);
    let HistoryTurn::Interrupted(entry) = &turns[0] else {
        panic!("compaction source became interrupted history");
    };
    assert_eq!(entry.user.text, "summarize this");
    assert_eq!(entry.assistant.as_deref(), Some("prepared source"));
}

#[test]
fn a_checkpoint_a_crash_left_behind_survives_the_next_prompt_as_interrupted_history() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let call_id = ToolCallId::new("call-crashed").expect("a call id");
    let mut execution = ExecutionMemory::default();
    execution.tool_steps.push(
        ToolExecutionStep::new(
            vec![ToolCall::local(
                call_id.clone(),
                ToolName::new("shell").expect("a tool name"),
                "{\"command\":\"make deploy\"}".to_owned(),
            )],
            Vec::new(),
        )
        .said("Running it."),
    );
    let mut checkpoint = base_checkpoint(execution);
    checkpoint.tool_state = RecoveryToolState::Uncertain;
    let mut session = started(&store, &harness, state("conversation-crash-superseded"));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint persisted");
    let session_id = session.log().session_id().clone();
    // The process dies here: nothing after the checkpoint is written.
    drop(session);

    let mut resumed = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes");
    block_on(attach_loaded_writable_child_capability(
        store.root().display_root(),
        &mut resumed,
    ))
    .expect("a child hold beside the log");
    let left_behind = resumed
        .state()
        .recovery_checkpoint
        .clone()
        .expect("the crash left its checkpoint behind");
    for (at, turn) in [
        (130, left_behind.superseded_turn()),
        (
            140,
            trogonai_harness_types::history::HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("Are you done?"),
                "Not sure.",
            ))),
        ),
    ] {
        let mut turn = turn;
        block_on(resumed.prepare_history_turn_for_commit(&mut turn))
            .expect("the turn's results are filed beside the log");
        block_on(resumed.append_event(
            SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: ConversationLanguage::default(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                work_id: None,
                turn,
            }),
            at,
            &harness.tracer,
        ))
        .expect("turn committed");
    }
    drop(resumed);

    let reopened = block_on(store.root().resume_conversation_for_write(
        &session_id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("session resumes again");
    assert!(reopened.state().recovery_checkpoint.is_none());
    let turns = reopened.state().history.turns();
    assert_eq!(turns.len(), 2);
    let HistoryTurn::Interrupted(entry) = &turns[0] else {
        panic!("the interrupted turn is kept as interrupted history");
    };
    assert_eq!(entry.user.text, "continue the request");
    assert!(entry.assistant.is_none(), "partly streamed text is not kept");

    let mut messages = Vec::new();
    crate::history_messages::append_history_messages(&mut messages, turns);
    let users: Vec<&str> = messages
        .iter()
        .filter_map(|message| match message {
            trogonai_harness_types::Message::User { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users.first(), Some(&"continue the request"));
    assert_eq!(users.last(), Some(&"Are you done?"));
    let call_at = messages
        .iter()
        .position(|message| {
            matches!(
                message,
                trogonai_harness_types::Message::Assistant { tool_calls, .. }
                    if tool_calls.iter().any(|call| call.id == call_id)
            )
        })
        .expect("the model is shown the call that was running");
    let trogonai_harness_types::Message::ToolResult {
        tool_call_id, content, ..
    } = &messages[call_at + 1]
    else {
        panic!("the call is answered right after it: {messages:#?}");
    };
    assert_eq!(tool_call_id, &call_id);
    assert_eq!(content, crate::turn::INTERRUPTED_TOOL_OUTPUT);
}

#[test]
fn recovery_checkpoint_spill_failure_keeps_the_result_inline() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut big = vec![b'y'; 8 * 1024];
    big.splice(big.len() - 9.., *b"ENDMARKER");
    let big = String::from_utf8(big).expect("utf-8 body");
    let call = ToolCallId::new("call-big").expect("a call id");
    let tool = ToolName::new("command").expect("a tool name");
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call.clone(), tool.clone(), "{}".to_owned())],
            vec![PersistedToolResult::new(
                call,
                tool,
                PersistedToolStatus::Success,
                big.clone(),
            )],
        )],
        ..ExecutionMemory::default()
    };
    let checkpoint = base_checkpoint(execution);
    let mut session = started(&store, &harness, state("conversation-recovery-spill-failure"));
    block_on(
        session
            .log()
            .store()
            .replace(&crate::log::managed_leaf("tool-results").expect("a leaf"), b"blocked"),
    )
    .expect("block the result store");
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint write survives store failure");
    let sidecar = read_recovery_sidecar(&session);
    assert!(sidecar.contains("ENDMARKER"));
}

#[test]
fn spill_projection_leaves_small_results_inline() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let session = started(&store, &harness, state("conversation-recovery-inline"));
    let call = ToolCallId::new("call-small").expect("a call id");
    let tool = ToolName::new("command").expect("a tool name");
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call.clone(), tool.clone(), "{}".to_owned())],
            vec![PersistedToolResult::new(
                call,
                tool,
                PersistedToolStatus::Success,
                "tiny output",
            )],
        )],
        ..ExecutionMemory::default()
    };
    let checkpoint = base_checkpoint(execution);
    let projected =
        block_on(spill_recovery_checkpoint_outputs(session.log().store(), &checkpoint)).expect("projection succeeds");
    assert_eq!(projected.execution.tool_steps[0].tool_results[0].output, "tiny output");
    assert!(
        projected.execution.tool_steps[0].tool_results[0]
            .memory
            .output()
            .handle()
            .is_none()
    );
    let encoded = encode_recovery_checkpoint(&projected).expect("checkpoint encodes");
    assert!(encoded.contains("tiny output"));
}
fn legacy_context_session(home: &Arc<MemoryPrivateDir>, harness: &Harness, id: &str) -> LoadedWritableSession {
    let initial = state(id);
    let metadata = metadata_from_state(&initial, None);
    assert_eq!(metadata.schema_version, 4);
    let dir = home
        .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR)
        .put_dir(id, Mode::PRIVATE_DIR);
    dir.put_file(
        MANIFEST_FILE,
        encode_session_metadata(&metadata).unwrap().into_bytes(),
        Mode::PRIVATE_FILE,
    );
    dir.put_file(EVENTS_FILE, Vec::new(), Mode::PRIVATE_FILE);
    dir.put_file(
        PERMISSION_STATE_FILE,
        encode_permission_state(&initial.permission_state).unwrap().into_bytes(),
        Mode::PRIVATE_FILE,
    );
    let store = store_over(home, OpenMode::Writable);
    let session = block_on(store.root().resume_conversation_for_write(
        &initial.id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("legacy conversation resumes through the public entry point");
    assert_eq!(session.state(), &initial);
    assert_eq!(
        block_on(read_conversation_metadata(session.log().store()))
            .unwrap()
            .unwrap()
            .schema_version,
        4,
    );
    session
}

fn context_turn() -> HistoryTurn {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect"), "done");
    turn.execution
        .context_notes
        .push(trogonai_harness_types::context_note::PersistedContextNote {
            note: trogonai_harness_types::context_note::ContextNote {
                kind: trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles,
                sources: Vec::new(),
                text: "Old shell handles are unavailable.".into(),
            },
            after_tool_steps: 0,
        });
    HistoryTurn::Assistant(Box::new(turn))
}

#[test]
fn context_requirement_is_durable_before_normal_history_publication() {
    let home = home();
    let harness = Harness::new();
    let mut session = legacy_context_session(&home, &harness, "context-publication");
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: Default::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: context_turn(),
        }),
        120,
        &harness.tracer,
    ))
    .unwrap();
    let metadata = block_on(read_conversation_metadata(session.log().store()))
        .unwrap()
        .unwrap();
    assert_eq!(metadata.schema_version, 5);
    let events = block_on(read_optional_session_file(
        session.log().store().handle().as_ref(),
        EVENTS_FILE,
        64 * 1024,
    ))
    .unwrap()
    .unwrap();
    assert!(String::from_utf8(events).unwrap().contains("context_state"));
}

#[test]
fn context_requirement_upgrade_failure_prevents_any_new_event() {
    let home = home();
    let harness = Harness::new();
    let mut session = legacy_context_session(&home, &harness, "context-failed-publication");
    let before = block_on(read_optional_session_file(
        session.log().store().handle().as_ref(),
        EVENTS_FILE,
        64 * 1024,
    ))
    .unwrap();
    home.faults().fail_rename();
    let result = block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: Default::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: context_turn(),
        }),
        120,
        &harness.tracer,
    ));
    assert!(result.is_err());
    let after = block_on(read_optional_session_file(
        session.log().store().handle().as_ref(),
        EVENTS_FILE,
        64 * 1024,
    ))
    .unwrap();
    assert_eq!(after, before);
    let metadata = block_on(read_conversation_metadata(session.log().store()))
        .unwrap()
        .unwrap();
    assert_eq!(metadata.schema_version, 4);
}

#[test]
fn context_requirement_preserves_canonical_checkpoint_reader_requirement() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut session = started(&store, &harness, state("context-canonical-publication"));
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: Default::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: context_turn(),
        }),
        120,
        &harness.tracer,
    ))
    .unwrap();
    let metadata = block_on(read_conversation_metadata(session.log().store()))
        .unwrap()
        .unwrap();
    assert_eq!(metadata.schema_version, 7);
    let events = block_on(read_optional_session_file(
        session.log().store().handle().as_ref(),
        EVENTS_FILE,
        64 * 1024,
    ))
    .unwrap()
    .unwrap();
    assert!(String::from_utf8(events).unwrap().contains("context_state"));
}

/// A log another session (or a restore from backup) could have left: whole
/// turns, no component publication, so it carries no instance evidence.
fn unpublished_log(turns: u64) -> String {
    let mut text = String::new();
    let mut seq = 0;
    for index in 0..turns {
        for event in [
            ConversationEvent::User(ConversationUser {
                text: format!("seeded turn {index}"),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            }),
            ConversationEvent::Assistant(ConversationAssistant {
                text: format!("seeded answer {index}"),
                provider_replay: None,
                standalone_response: false,
            }),
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ] {
            seq += 1;
            text.push_str(
                &encode_conversation_frame(&ConversationEnvelope {
                    compatibility_usage_totals: None,
                    schema_version: crate::constants::CONVERSATION_SCHEMA_VERSION,
                    seq,
                    timestamp_ms: 1,
                    event,
                })
                .expect("a seeded frame encodes"),
            );
        }
    }
    text
}

/// A session with one committed turn, closed cleanly.
fn session_with_one_turn(home: &Arc<MemoryPrivateDir>, harness: &Harness, id: &str) -> SessionId {
    let store = store_over(home, OpenMode::Writable);
    let mut session = started(&store, harness, state(id));
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 1,
            total_output_tokens: 1,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("saved request"),
                "saved answer",
            ))),
        }),
        110,
        &harness.tracer,
    ))
    .expect("the turn commits");
    session.log().session_id().clone()
}

#[test]
fn a_matching_recovery_record_resumes_the_session_as_before() {
    let home = home();
    let harness = Harness::new();
    let id = session_with_one_turn(&home, &harness, "recovery-matches-log");
    let store = store_over(&home, OpenMode::Writable);
    let resumed = block_on(
        store
            .root()
            .resume_conversation_for_write(&id, &Options::default(), &harness.host()),
    )
    .expect("a record that belongs to its log resumes");
    assert_eq!(resumed.state().history.turns().len(), 1);
    assert!(resumed.state().recovery_checkpoint.is_none());
}

#[test]
fn a_recovery_record_from_a_newer_log_refuses_the_resume_and_changes_nothing() {
    let home = home();
    let harness = Harness::new();
    let id = session_with_one_turn(&home, &harness, "recovery-from-newer-log");
    // The record names publication instance 1; the log put in its place has
    // never had one (a restore from an older copy, or a hand-copied log).
    assert!(find_file_bytes(&home, RECOVERY_CHECKPOINT_FILE).contains("\"component_generation\":\"instance-"));
    let foreign = unpublished_log(4);
    assert!(replace_memory_file(&home, "events.jsonl", foreign.as_bytes()));
    let record_before = find_file_bytes(&home, RECOVERY_CHECKPOINT_FILE);

    let store = store_over(&home, OpenMode::Writable);
    let error = block_on(
        store
            .root()
            .resume_conversation_for_write(&id, &Options::default(), &harness.host()),
    )
    .expect_err("the stale record is not skipped over");
    assert!(
        matches!(
            error,
            crate::writable::SessionResumeError::Conversation(ConversationStorageError::ControlRecordAheadOfLog {
                file: RECOVERY_CHECKPOINT_FILE
            })
        ),
        "{error:?}"
    );
    assert_eq!(
        find_file_bytes(&home, RECOVERY_CHECKPOINT_FILE),
        record_before,
        "the record is left as found"
    );
    assert_eq!(
        find_file_bytes(&home, "events.jsonl"),
        foreign,
        "the log is left as found"
    );
}

/// Stamps a control record with the publication instance after the log's, as
/// a restore of the record from a newer copy would. The log's own instance is
/// the one its recovery record carries.
fn push_control_record_ahead(home: &Arc<MemoryPrivateDir>, name: &str) -> String {
    let recovery: serde_json::Value =
        serde_json::from_str(&find_file_bytes(home, RECOVERY_CHECKPOINT_FILE)).expect("the recovery record is JSON");
    let generation = recovery["component_generation"]
        .as_str()
        .expect("the recovery record carries the log's publication instance");
    let instance: u64 = generation
        .strip_prefix("instance-")
        .and_then(|raw| raw.parse().ok())
        .unwrap_or_else(|| panic!("a numeric instance: {generation}"));
    let mut value: serde_json::Value =
        serde_json::from_str(&find_file_bytes(home, name)).expect("a control record is JSON");
    value["component_generation"] = serde_json::Value::String(format!("instance-{}", instance + 1));
    let ahead = serde_json::to_string(&value).expect("a control record encodes");
    assert!(replace_memory_file(home, name, ahead.as_bytes()));
    ahead
}

fn canonical_control_record_ahead_of_log(file: &'static str) {
    let home = home();
    let harness = Harness::new();
    let id = session_with_one_turn(&home, &harness, "canonical-record-ahead");
    assert!(
        find_file_bytes(&home, "events.jsonl").contains("\"kind\":\"descriptor\""),
        "the seeded log is a canonical one"
    );
    let record_before = push_control_record_ahead(&home, file);
    let log_before = find_file_bytes(&home, "events.jsonl");

    let store = store_over(&home, OpenMode::Writable);
    let error = block_on(
        store
            .root()
            .resume_conversation_for_write(&id, &Options::default(), &harness.host()),
    )
    .expect_err("a record from a newer publication is not skipped over");
    assert!(
        matches!(
            &error,
            crate::writable::SessionResumeError::Conversation(ConversationStorageError::ControlRecordAheadOfLog {
                file: refused
            }) if *refused == file
        ),
        "{error:?}"
    );
    assert_eq!(
        find_file_bytes(&home, file),
        record_before,
        "the record is left as found"
    );
    assert_eq!(
        find_file_bytes(&home, "events.jsonl"),
        log_before,
        "the log is left as found"
    );
}

#[test]
fn a_canonical_log_refuses_a_recovery_record_from_a_newer_publication_and_names_it() {
    canonical_control_record_ahead_of_log(RECOVERY_CHECKPOINT_FILE);
}

#[test]
fn a_canonical_log_refuses_a_manifest_from_a_newer_publication_and_names_it() {
    canonical_control_record_ahead_of_log(MANIFEST_FILE);
}

#[test]
fn a_canonical_log_refuses_a_permission_state_from_a_newer_publication_and_names_it() {
    canonical_control_record_ahead_of_log(PERMISSION_STATE_FILE);
}

fn find_file_bytes(dir: &Arc<MemoryPrivateDir>, name: &str) -> String {
    fn walk(dir: &MemoryPrivateDir, name: &str) -> Option<String> {
        if let Some(bytes) = dir.read(name) {
            return String::from_utf8(bytes).ok();
        }
        dir.names()
            .into_iter()
            .find_map(|child| dir.dir(&child).and_then(|child| walk(child.as_ref(), name)))
    }
    walk(dir.as_ref(), name).unwrap_or_else(|| panic!("{name} is somewhere under the home"))
}

/// A new session holding one recovery checkpoint, as a turn has just before it commits.
const TURN_COMMIT_SESSION: &str = "conversation-turn-commit";

fn awaiting_commit(
    home: &Arc<MemoryPrivateDir>,
    harness: &Harness,
) -> (SessionStore, LoadedWritableSession, RecoveryCheckpoint) {
    let store = store_over(home, OpenMode::Writable);
    let checkpoint = base_checkpoint(ExecutionMemory::default());
    let mut session = started(&store, harness, state(TURN_COMMIT_SESSION));
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
            checkpoint: checkpoint.clone(),
        }),
        120,
        &harness.tracer,
    ))
    .expect("checkpoint persisted");
    (store, session, checkpoint)
}

/// A turn that raises the reader requirement, titles the session, and changes its language.
fn commit_turn(session: &mut LoadedWritableSession, harness: &Harness) -> Result<CommitPosition, LoadedWritableError> {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("name the release"), "Done.");
    turn.definition = Some(trogonai_harness_types::ContentHash::of(b"agent definition"));
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("fr").expect("a language tag"),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: trogonai_harness_types::history::HistoryTurn::Assistant(Box::new(turn)),
        }),
        130,
        &harness.tracer,
    ))
}

fn reopen(store: &SessionStore, harness: &Harness) -> LoadedWritableSession {
    let id = SessionId::new(TURN_COMMIT_SESSION).expect("a session id");
    block_on(
        store
            .root()
            .resume_conversation_for_write(&id, &Options::default(), &harness.host()),
    )
    .expect("session resumes")
}

#[test]
fn a_committed_turn_replaces_each_file_once_and_leaves_the_passed_checkpoint() {
    let home = home();
    let harness = Harness::new();
    let (store, mut session, _) = awaiting_commit(&home, &harness);
    let checkpoint_bytes = read_recovery_sidecar(&session);

    home.faults().fail_dir_sync_at(u32::MAX);
    commit_turn(&mut session, &harness).expect("turn committed");

    assert_eq!(
        home.faults().dir_syncs(),
        2,
        "one replace each for session.json and display.json"
    );
    assert_eq!(read_recovery_sidecar(&session), checkpoint_bytes);
    assert!(session.state().recovery_checkpoint.is_none());
    drop(session);

    let reopened = reopen(&store, &harness);
    assert!(reopened.state().recovery_checkpoint.is_none());
    assert_eq!(reopened.state().history.turns().len(), 1);
    assert_eq!(reopened.state().conversation_language.as_str(), "fr");
    assert_eq!(
        block_on(reopened.conversation_title()).expect("metadata").as_deref(),
        Some("name the release")
    );
}

#[test]
fn a_crash_between_any_two_writes_of_a_turn_commit_recovers() {
    #[derive(Clone, Copy, Debug)]
    enum Crash {
        AfterMetadata,
        AfterSidecar,
        MidFrame,
        BetweenFrames,
        AfterEvents,
    }

    for crash in [
        Crash::AfterMetadata,
        Crash::AfterSidecar,
        Crash::MidFrame,
        Crash::BetweenFrames,
        Crash::AfterEvents,
    ] {
        let home = home();
        let harness = Harness::new();
        let (store, mut session, checkpoint) = awaiting_commit(&home, &harness);
        let before = find_file_bytes(&home, EVENTS_FILE);
        commit_turn(&mut session, &harness).expect("turn committed");
        drop(session);
        let after = find_file_bytes(&home, EVENTS_FILE);
        let first_frame = before.len() + after[before.len()..].find('\n').expect("a framed event") + 1;
        assert!(first_frame < after.len(), "the turn appends more than one frame");

        // Put back what the disk held when the process died.
        let events = match crash {
            Crash::AfterMetadata | Crash::AfterSidecar => &after[..before.len()],
            Crash::MidFrame => &after[..first_frame - 2],
            Crash::BetweenFrames => &after[..first_frame],
            Crash::AfterEvents => after.as_str(),
        };
        assert!(replace_memory_file(&home, EVENTS_FILE, events.as_bytes()));
        if matches!(crash, Crash::AfterMetadata) {
            assert!(remove_memory_file(&home, crate::display_metadata::SIDECAR_FILE));
        }

        let reopened = reopen(&store, &harness);
        if matches!(crash, Crash::AfterEvents) {
            assert_eq!(reopened.state().recovery_checkpoint, None, "{crash:?}");
            assert_eq!(reopened.state().history.turns().len(), 1, "{crash:?}");
        } else {
            assert_eq!(
                reopened.state().recovery_checkpoint.as_ref(),
                Some(&checkpoint),
                "{crash:?}"
            );
            assert!(reopened.state().history.turns().is_empty(), "{crash:?}");
        }
        assert_eq!(
            block_on(reopened.conversation_title()).expect("metadata").as_deref(),
            Some("name the release"),
            "{crash:?}"
        );
    }
}

#[test]
fn a_turn_appends_nothing_until_its_reader_requirement_is_durable() {
    let home = home();
    let harness = Harness::new();
    let (store, mut session, checkpoint) = awaiting_commit(&home, &harness);
    let events = find_file_bytes(&home, EVENTS_FILE);
    let metadata = find_file_bytes(&home, MANIFEST_FILE);

    home.faults().fail_file_sync_at(1);
    assert!(commit_turn(&mut session, &harness).is_err());
    drop(session);

    assert_eq!(find_file_bytes(&home, EVENTS_FILE), events);
    assert_eq!(find_file_bytes(&home, MANIFEST_FILE), metadata);
    assert_eq!(reopen(&store, &harness).state().recovery_checkpoint, Some(checkpoint));
}

/// A turn that titles the session and changes nothing else in `session.json`.
fn commit_titling_turn(
    session: &mut LoadedWritableSession,
    harness: &Harness,
    timestamp_ms: i64,
) -> Result<CommitPosition, LoadedWritableError> {
    let turn = AssistantHistoryTurn::new(UserTurn::new("name the release"), "Done.");
    let conversation_language = session.state().conversation_language.clone();
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language,
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: trogonai_harness_types::history::HistoryTurn::Assistant(Box::new(turn)),
        }),
        timestamp_ms,
        &harness.tracer,
    ))
}

#[test]
fn a_turn_stamped_before_the_session_was_created_still_commits_and_titles() {
    let home = home();
    let harness = Harness::new();
    let (_, mut session, _) = awaiting_commit(&home, &harness);
    // The last event leaves the session's own clock behind its creation time.
    block_on(session.append_event(SessionUpdate::RecoveryCheckpointCleared, 0, &harness.tracer))
        .expect("checkpoint cleared");

    commit_titling_turn(&mut session, &harness, 0).expect("turn committed");

    assert_eq!(
        block_on(session.conversation_title()).expect("a title").as_deref(),
        Some("name the release")
    );
}

#[test]
fn a_title_that_cannot_be_written_does_not_fail_the_turn() {
    let home = home();
    let harness = Harness::new();
    let (store, mut session, _) = awaiting_commit(&home, &harness);

    home.faults().fail_rename();
    commit_titling_turn(&mut session, &harness, 130).expect("turn committed");
    home.faults().heal();

    assert_eq!(block_on(session.conversation_title()).expect("metadata reads"), None);
    drop(session);
    assert_eq!(reopen(&store, &harness).state().history.turns().len(), 1);
}

/// A compaction that spills the active prefix, raising the reader requirement when `raises`.
fn commit_compaction(
    session: &mut LoadedWritableSession,
    harness: &Harness,
    raises: bool,
) -> Result<CommitPosition, LoadedWritableError> {
    let mut prefix = AssistantHistoryTurn::new(UserTurn::new("name the release"), "");
    prefix.definition = raises.then(|| trogonai_harness_types::ContentHash::of(b"agent definition"));
    block_on(session.commit_context_compaction(
        CompactedSummaryHistoryTurn::new("the release still needs a name", 1, 1),
        Some(prefix),
        None,
        130,
        &harness.tracer,
    ))
}

#[test]
fn a_compaction_that_spills_the_prefix_replaces_each_file_once() {
    let home = home();
    let harness = Harness::new();
    let store = store_over(&home, OpenMode::Writable);
    let mut session = started(&store, &harness, state(TURN_COMMIT_SESSION));

    home.faults().fail_dir_sync_at(u32::MAX);
    commit_compaction(&mut session, &harness, true).expect("compaction committed");

    assert_eq!(
        home.faults().dir_syncs(),
        2,
        "one replace each for session.json and display.json"
    );
    drop(session);
    assert_eq!(
        block_on(reopen(&store, &harness).conversation_title())
            .expect("metadata")
            .as_deref(),
        Some("name the release")
    );
}

#[test]
fn a_crash_between_the_compaction_metadata_and_its_events_recovers() {
    let home = home();
    let harness = Harness::new();
    let store = store_over(&home, OpenMode::Writable);
    let mut session = started(&store, &harness, state(TURN_COMMIT_SESSION));
    let before = find_file_bytes(&home, EVENTS_FILE);
    commit_compaction(&mut session, &harness, true).expect("compaction committed");
    drop(session);

    // Put back what the disk held when the process died.
    assert!(replace_memory_file(&home, EVENTS_FILE, before.as_bytes()));
    assert!(remove_memory_file(&home, crate::display_metadata::SIDECAR_FILE));

    let mut reopened = reopen(&store, &harness);
    assert!(reopened.state().history.turns().is_empty());
    assert_eq!(
        block_on(reopened.conversation_title()).expect("metadata").as_deref(),
        Some("name the release")
    );
    commit_compaction(&mut reopened, &harness, true).expect("compaction committed again");
}

#[test]
fn a_compaction_appends_nothing_until_its_reader_requirement_is_durable() {
    let home = home();
    let harness = Harness::new();
    let store = store_over(&home, OpenMode::Writable);
    let mut session = started(&store, &harness, state(TURN_COMMIT_SESSION));
    let events = find_file_bytes(&home, EVENTS_FILE);
    let metadata = find_file_bytes(&home, MANIFEST_FILE);

    home.faults().fail_file_sync_at(1);
    assert!(commit_compaction(&mut session, &harness, true).is_err());
    drop(session);

    assert_eq!(find_file_bytes(&home, EVENTS_FILE), events);
    assert_eq!(find_file_bytes(&home, MANIFEST_FILE), metadata);
}

#[test]
fn a_title_that_cannot_be_written_does_not_fail_the_compaction() {
    let home = home();
    let harness = Harness::new();
    let store = store_over(&home, OpenMode::Writable);
    let mut session = started(&store, &harness, state(TURN_COMMIT_SESSION));
    let events = find_file_bytes(&home, EVENTS_FILE);

    home.faults().fail_rename();
    commit_compaction(&mut session, &harness, false).expect("compaction committed");
    home.faults().heal();

    assert_eq!(block_on(session.conversation_title()).expect("metadata reads"), None);
    assert_ne!(find_file_bytes(&home, EVENTS_FILE), events);
}

#[test]
fn a_crash_while_replacing_the_log_never_restores_a_passed_checkpoint() {
    let mut published = false;
    for sync in 1..=8 {
        let home = home();
        let harness = Harness::new();
        let store = store_over(&home, OpenMode::Writable);
        let mut session = started(&store, &harness, state(TURN_COMMIT_SESSION));
        // An earlier replacement, so that the records name a publication.
        block_on(session.commit_durable_state_replacement(session.state().clone(), 110)).expect("first replacement");
        for _ in 0..3 {
            commit_turn(&mut session, &harness).expect("turn committed");
        }
        block_on(session.append_event(
            SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
                checkpoint: base_checkpoint(ExecutionMemory::default()),
            }),
            120,
            &harness.tracer,
        ))
        .expect("checkpoint persisted");
        commit_turn(&mut session, &harness).expect("turn committed");
        // Shorter than the log the passed checkpoint counted in.
        let mut replacement = session.state().clone();
        replacement.history = Default::default();
        let events = find_file_bytes(&home, EVENTS_FILE);

        home.faults().fail_dir_sync_at(sync);
        let replaced = block_on(session.commit_durable_state_replacement(replacement, 140));
        home.faults().heal();
        drop(session);
        published |= replaced.is_err() && find_file_bytes(&home, EVENTS_FILE) != events;

        let mut reopened = reopen(&store, &harness);
        assert_eq!(reopened.state().recovery_checkpoint, None, "sync {sync}");
        commit_turn(&mut reopened, &harness).expect("turn committed");
        drop(reopened);
        assert_eq!(
            reopen(&store, &harness).state().recovery_checkpoint,
            None,
            "sync {sync}"
        );
    }
    assert!(published, "no crash point fell between the new log and its controls");
}

fn transcript_record(text: &str) -> crate::adopted_transcript::AdoptedTranscriptRecord {
    crate::adopted_transcript::AdoptedTranscriptRecord::new(
        "transcript-0123abcd.txt",
        text.len() as u64,
        trogonai_harness_types::ContentHash::of(text.as_bytes()),
        NonZeroU64::MIN,
    )
    .expect("valid transcript record")
}

#[test]
fn history_window_only_a_committed_checkpoint_retires_the_prior_adoption() {
    for direct in [false, true] {
        let home = home();
        let harness = Harness::new();
        let store = store_over(&home, OpenMode::Writable);
        let mut session = started(&store, &harness, state(TURN_COMMIT_SESSION));
        let before = transcript_record("earlier");
        let receipt = crate::reply_usage::ReplyUsage {
            id: EventIdentifier::generate(&harness.entropy),
            usage: trogonai_harness_types::ProviderUsage {
                input_tokens: Some(17),
                ..Default::default()
            },
        };
        block_on(session.append_event(SessionUpdate::ReplyUsageRecorded(receipt.clone()), 110, &harness.tracer))
            .expect("receipt");
        block_on(session.append_event(
            SessionUpdate::TranscriptAdopted(Box::new(before.clone())),
            111,
            &harness.tracer,
        ))
        .expect("adoption");
        commit_titling_turn(&mut session, &harness, 112).expect("turn");
        let summary = CompactedSummaryHistoryTurn::new("summary", 1, 1);
        home.faults().fail_file_sync_at(1);
        assert!(
            block_on(session.commit_context_compaction(summary.clone(), None, None, 113, &harness.tracer)).is_err()
        );
        home.faults().heal();
        assert_eq!(session.state().adopted_transcript.current(), Some(&before));
        drop(session);
        let mut session = reopen(&store, &harness);
        assert_eq!(session.state().adopted_transcript.current(), Some(&before));
        if direct {
            block_on(session.append_event(
                SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
                    turn: HistoryTurn::CompactedSummary(summary),
                    conversation_language: ConversationLanguage::default(),
                    total_input_tokens: 0,
                    total_output_tokens: 0,
                    work_id: None,
                }),
                114,
                &harness.tracer,
            ))
            .expect("summary event");
        } else {
            block_on(session.commit_context_compaction(summary, None, None, 114, &harness.tracer)).expect("checkpoint");
        }
        assert!(session.state().adopted_transcript.is_empty());
        drop(session);
        let mut session = reopen(&store, &harness);
        assert!(session.state().adopted_transcript.is_empty());
        assert_eq!(session.state().reply_usage.receipts(), std::slice::from_ref(&receipt));
        let after = transcript_record("later");
        block_on(session.append_event(
            SessionUpdate::TranscriptAdopted(Box::new(after.clone())),
            115,
            &harness.tracer,
        ))
        .expect("adoption after checkpoint");
        drop(session);
        let session = reopen(&store, &harness);
        assert_eq!(session.state().adopted_transcript.current(), Some(&after));
        assert_eq!(session.state().total_input_tokens, 17);
    }
}

#[test]
fn history_window_snapshot_and_rewrite_keep_the_post_checkpoint_adoption() {
    let home = home();
    let harness = Harness::new();
    let store = store_over(&home, OpenMode::Writable);
    let mut initial = state(TURN_COMMIT_SESSION);
    let adopted = transcript_record("after compaction");
    initial
        .history
        .push(HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
            "summary", 0, 1,
        )));
    initial
        .history
        .push(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("next"),
            "answer",
        ))));
    initial.adopted_transcript.record(adopted.clone());
    drop(started(&store, &harness, initial));
    let mut session = reopen(&store, &harness);
    assert_eq!(session.state().adopted_transcript.current(), Some(&adopted));
    assert!(matches!(
        session.state().history.turns(),
        [HistoryTurn::CompactedSummary(_), HistoryTurn::Assistant(_)]
    ));
    let mut stale = session.state().clone();
    stale.adopted_transcript = Default::default();
    assert!(block_on(session.commit_durable_state_replacement(stale, 120)).is_err());
    block_on(session.commit_durable_state_replacement(session.state().clone(), 121)).expect("rewrite");
    drop(session);
    let session = reopen(&store, &harness);
    assert_eq!(session.state().adopted_transcript.current(), Some(&adopted));
    assert!(matches!(
        session.state().history.turns(),
        [HistoryTurn::CompactedSummary(_), HistoryTurn::Assistant(_)]
    ));
}

#[test]
fn history_window_raw_replacement_needs_a_new_checkpoint_and_unchanged_archive() {
    use crate::native_embed::{NativeEmbedSessionStore, NativeEmbedSessionStoreError};
    fn encoded(state: &DurableSessionState) -> Vec<u8> {
        let mut bytes = String::new();
        crate::durable_state_codec::encode_state(&mut bytes, state).expect("encode");
        bytes.into_bytes()
    }
    let home = home();
    let harness = Harness::new();
    let raw = NativeEmbedSessionStore::new(
        store_over(&home, OpenMode::Writable),
        harness.clock.clone(),
        harness.timer.clone(),
        harness.cancel.clone(),
        harness.tracer.clone(),
    );
    block_on(async {
        let mut initial = state(TURN_COMMIT_SESSION);
        initial
            .history
            .push(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("input"),
                "answer",
            ))));
        initial.adopted_transcript.record(transcript_record("earlier"));
        let revision = raw.commit_encoded(&encoded(&initial), None).await.expect("create");
        let mut compacted = initial.clone();
        compacted
            .history
            .compact(CompactedSummaryHistoryTurn::new("summary", 1, 1), None, None)
            .expect("compact");
        compacted.adopted_transcript = Default::default();
        let mut cursor = initial.clone();
        assert!(cursor.history.start_context_at(1));
        cursor.adopted_transcript = Default::default();
        let mut changed = compacted.clone();
        changed.history.turns_mut()[0] =
            HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("edited"), "answer")));
        let mut swapped = compacted.clone();
        swapped.adopted_transcript.record(transcript_record("swapped"));
        for invalid in [cursor, changed, swapped] {
            assert_eq!(
                raw.commit_encoded(&encoded(&invalid), Some(&revision)).await,
                Err(NativeEmbedSessionStoreError::Malformed)
            );
            assert_eq!(raw.load_encoded(&initial.id).await.unwrap().unwrap().revision, revision);
        }
        let next = raw
            .commit_encoded(&encoded(&compacted), Some(&revision))
            .await
            .expect("compaction commits");
        let reopened = raw.load_encoded(&initial.id).await.unwrap().unwrap();
        assert_eq!(reopened.revision, next);
        assert_eq!(reopened.value, encoded(&compacted));
    });
}
