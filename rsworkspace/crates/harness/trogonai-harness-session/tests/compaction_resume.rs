//! Persisted native compaction retains recoverable source and complete tool exchanges.
#![allow(clippy::expect_used, clippy::panic)]

use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode};
use trogonai_harness_session::TurnAuthority;
use trogonai_harness_session::conversation_history::load_conversation_archive;
use trogonai_harness_session::conversation_storage::ConversationStorageError;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{
    DurableSessionPreferences, DurableSessionState, ProviderAttempts, RecoveryCheckpoint,
    RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted, RecoveryCheckpointSet};
use trogonai_harness_session::history_messages::append_history_messages;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::{EVENTS_FILE, OpenMode};
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::runtime::{RestoredSession, SessionRuntime};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::writable::SessionResumeError;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_types::execution::{ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{Message, ModelId, Profile, SessionId, ToolCall, ToolCallId, ToolName, UnixMillis};

const GOAL: &str = "Publish the report using approved sources.";
const CORRECTION: &str = "Correction: exclude draft records and finish the published report.";

struct Sequence(AtomicU8);

impl Entropy for Sequence {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Sequence,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        Self {
            timer: FixedTimer::on(clock.clone()),
            clock: Arc::new(clock),
            entropy: Sequence(AtomicU8::new(1)),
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
}

struct Conversation {
    home: Arc<MemoryPrivateDir>,
    root: SessionsRoot,
    native: NativeWritableSession,
    id: SessionId,
}

impl Conversation {
    fn new(harness: &Harness) -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let root =
            block_on(SessionsRoot::from_home(home.as_ref(), "/home/test", OpenMode::Writable)).expect("sessions root");
        let id = SessionId::new("compaction-acceptance").expect("session id");
        let state = DurableSessionState::new(
            id.clone(),
            WorkspaceRoot::new("/work").expect("workspace"),
            UnixMillis::new(100),
            DurableSessionPreferences {
                provider: None,
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("r-model").expect("model"),
                effort: trogonai_harness_types::ReasoningEffort::Auto,
                fast_mode: false,
            },
        );
        let mut loaded = block_on(root.start_conversation_session(state, &Options::default(), &harness.host()))
            .expect("native conversation");
        block_on(
            trogonai_harness_session::start::attach_loaded_writable_child_capability(root.display_root(), &mut loaded),
        )
        .expect("native managed child capability");
        Self {
            home,
            root,
            native: NativeWritableSession::from_conversation(loaded),
            id,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.home
            .dir(Profile::DIR_NAME)
            .expect("profile")
            .dir(Profile::SESSIONS_DIR)
            .expect("sessions")
            .dir(self.id.as_str())
            .expect("session")
            .read(EVENTS_FILE)
            .expect("events")
    }

    fn append(&mut self, turn: HistoryTurn, harness: &Harness) {
        block_on(self.native.append_event(
            Event::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: self.native.state().conversation_language.clone(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                work_id: None,
                turn,
            }),
            UnixMillis::new(120),
            FailedTailDisposition::RollbackBeforeAdapterContinue,
            &Options::default(),
            &harness.host(),
        ))
        .expect("turn committed");
    }

    fn resume(self, harness: &Harness) -> trogonai_harness_session::LoadedWritableSession {
        drop(self.native);
        block_on(
            self.root
                .resume_conversation_for_write(&self.id, &Options::default(), &harness.host()),
        )
        .expect("public native resume")
    }
}

fn source_turn() -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(GOAL), "Started.")))
}

fn prefix() -> AssistantHistoryTurn {
    let call = ToolCall::local(
        ToolCallId::new("report-read").expect("call id"),
        ToolName::new("read_file").expect("tool name"),
        r#"{"path":"report.md"}"#.to_owned(),
    );
    let result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        "Published records verified.",
    );
    let mut prefix = AssistantHistoryTurn::new(UserTurn::new(CORRECTION), "");
    prefix
        .execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    prefix
}

fn assert_tool_evidence(turn: &HistoryTurn) {
    let execution = turn.execution().expect("retained execution");
    assert_eq!(execution.tool_steps.len(), 1);
    let step = &execution.tool_steps[0];
    assert_eq!(step.tool_calls, prefix().execution.tool_steps[0].tool_calls);
    assert_eq!(step.tool_results.len(), 1);
    assert_eq!(step.tool_results[0].call, step.tool_calls[0].id);
    assert_eq!(step.tool_results[0].output, "Published records verified.");
    assert!(step.tool_results[0].memory.output().handle().is_some());
}

#[test]
fn blank_compaction_candidates_leave_the_committed_history_available_after_resume() {
    for candidate in ["", " \t\r\n", "\u{2003}"] {
        let harness = Harness::new();
        let mut conversation = Conversation::new(&harness);
        conversation.append(source_turn(), &harness);
        let before = conversation.bytes();
        let outcome = block_on(conversation.native.commit_context_compaction(
            CompactedSummaryHistoryTurn::new(candidate, 1, 1),
            None,
            None,
            &harness.host(),
        ));
        assert_eq!(outcome, Err(CommitError::EmptyCompactionSummary));
        assert_eq!(conversation.bytes(), before);
        let resumed = conversation.resume(&harness);
        assert_eq!(resumed.state().history.turns(), &[source_turn()]);
    }
}

#[test]
fn the_direct_conversation_commit_boundary_also_refuses_a_blank_candidate() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(source_turn(), &harness);
    let mut loaded = conversation.native.into_conversation().expect("conversation variant");
    let position = loaded.position();
    assert!(
        block_on(loaded.commit_context_compaction(
            CompactedSummaryHistoryTurn::new(" \t\n", 1, 1),
            None,
            None,
            130,
            &harness.tracer,
        ))
        .is_err(),
        "direct public persistence must validate before publishing a checkpoint"
    );
    assert_eq!(loaded.position(), position);
    drop(loaded);
    let resumed = block_on(conversation.root.resume_conversation_for_write(
        &conversation.id,
        &Options::default(),
        &harness.host(),
    ))
    .expect("resume");
    assert_eq!(resumed.state().history.turns(), &[source_turn()]);
}

#[test]
fn the_native_legacy_event_log_boundary_also_refuses_a_blank_candidate() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness);
    let mut state = conversation.native.state().clone();
    state.id = SessionId::new("event-log-blank-summary").expect("session id");
    let event_log = block_on(
        conversation
            .root
            .start_writable_session(state, &Options::default(), &harness.host()),
    )
    .expect("legacy event-log session");
    let mut native = NativeWritableSession::from_event_log(event_log);
    let before = native.state().clone();
    assert_eq!(
        block_on(native.commit_context_compaction(
            CompactedSummaryHistoryTurn::new(" \t\n", 1, 1),
            None,
            None,
            &harness.host(),
        )),
        Err(CommitError::EmptyCompactionSummary)
    );
    assert_eq!(native.state(), &before);
}

#[test]
fn a_rejected_empty_summary_keeps_prepared_turn_evidence_recoverable_after_resume() {
    prepared_turn_resume(PreparedResume::RejectBlank);
}

#[test]
fn a_prepared_compaction_with_inline_tool_evidence_can_resume_without_a_summary() {
    prepared_turn_resume(PreparedResume::Inline);
}

#[test]
fn prepared_compaction_recovery_keeps_already_stored_tool_evidence() {
    prepared_turn_resume(PreparedResume::Stored);
}

#[test]
fn a_failed_recovery_artifact_write_keeps_the_prepared_checkpoint_for_retry() {
    prepared_turn_resume(PreparedResume::FailedArtifactSync);
}

enum PreparedResume {
    RejectBlank,
    Inline,
    Stored,
    FailedArtifactSync,
}

fn prepared_turn_resume(case: PreparedResume) {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(source_turn(), &harness);
    let mut active = prefix();
    if matches!(case, PreparedResume::Stored) {
        let mut turn = HistoryTurn::Assistant(Box::new(active));
        block_on(conversation.native.prepare_history_turn_for_commit(&mut turn))
            .expect("existing stored tool evidence");
        let HistoryTurn::Assistant(prepared) = turn else {
            unreachable!("the same assistant turn is prepared");
        };
        active = *prepared;
    }
    let checkpoint = RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(7).expect("turn id"),
        user: active.user.clone(),
        assistant_source: DurableBytes::new("Next: finish the verified report."),
        execution: active.execution.clone(),
        cause: trogonai_harness_types::ModelRecoveryCause::CompactionPrepared,
        action: trogonai_harness_types::ModelRecoveryAction::RetryingRequest,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(
            trogonai_harness_types::ProviderId::Gateway,
            ModelId::new("r-model").expect("model"),
        ),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("attempts")),
    };
    block_on(conversation.native.append_event(
        Event::RecoveryCheckpointSet(Box::new(RecoveryCheckpointSet {
            checkpoint: checkpoint.clone(),
        })),
        UnixMillis::new(125),
        FailedTailDisposition::RollbackBeforeAdapterContinue,
        &Options::default(),
        &harness.host(),
    ))
    .expect("prepared source checkpoint");
    let before = conversation.bytes();
    if matches!(case, PreparedResume::RejectBlank) {
        assert_eq!(
            block_on(conversation.native.commit_context_compaction(
                CompactedSummaryHistoryTurn::new("", 1, 1),
                Some(active),
                None,
                &harness.host(),
            )),
            Err(CommitError::EmptyCompactionSummary)
        );
    }
    assert_eq!(conversation.bytes(), before);
    assert_eq!(
        conversation.native.state().recovery_checkpoint.as_ref(),
        Some(&checkpoint)
    );
    let resumed = if matches!(case, PreparedResume::FailedArtifactSync) {
        conversation.home.faults().fail_file_sync_at(1);
        drop(conversation.native);
        let outcome = block_on(conversation.root.resume_conversation_for_write(
            &conversation.id,
            &Options::default(),
            &harness.host(),
        ));
        assert!(matches!(
            outcome,
            Err(SessionResumeError::Conversation(ConversationStorageError::Externalize(
                _
            )))
        ));
        let directory = conversation
            .home
            .dir(Profile::DIR_NAME)
            .expect("profile")
            .dir(Profile::SESSIONS_DIR)
            .expect("sessions")
            .dir(conversation.id.as_str())
            .expect("session");
        assert_eq!(directory.read(EVENTS_FILE).expect("source log"), before);
        assert!(
            directory
                .read(trogonai_harness_session::session_metadata::RECOVERY_CHECKPOINT_FILE)
                .is_some()
        );
        conversation.home.faults().heal();
        block_on(conversation.root.resume_conversation_for_write(
            &conversation.id,
            &Options::default(),
            &harness.host(),
        ))
        .expect("prepared checkpoint remains available for retry")
    } else {
        conversation.resume(&harness)
    };
    assert!(resumed.state().recovery_checkpoint.is_none());
    let history = resumed.state().history.turns();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0], source_turn());
    let HistoryTurn::Interrupted(recovered) = &history[1] else {
        panic!("prepared source must recover as an interrupted turn");
    };
    assert_eq!(recovered.user, checkpoint.user);
    assert_eq!(recovered.assistant.as_deref(), checkpoint.assistant_source.as_str());
    assert_tool_evidence(&history[1]);
}

#[test]
fn a_failed_compaction_sync_rolls_back_and_resumes_the_original_history() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(source_turn(), &harness);
    let before = conversation.bytes();
    conversation.home.faults().fail_file_sync_at(1);
    let outcome = block_on(conversation.native.commit_context_compaction(
        CompactedSummaryHistoryTurn::new("Prior goal preserved.", 1, 1),
        Some(prefix()),
        None,
        &harness.host(),
    ));
    assert!(outcome.is_err(), "failed sync must report an explicit commit failure");
    assert_eq!(
        conversation.bytes(),
        before,
        "rollback must remove the entire checkpoint batch"
    );
    let resumed = conversation.resume(&harness);
    assert_eq!(resumed.state().history.turns(), &[source_turn()]);
    assert_eq!(
        block_on(load_conversation_archive(resumed.store())).expect("archive"),
        vec![source_turn()]
    );
}

#[test]
fn an_unresolved_tool_prefix_cannot_publish_a_compaction_checkpoint() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(source_turn(), &harness);
    let before = conversation.bytes();
    let mut unresolved = prefix();
    unresolved.execution.tool_steps[0].tool_results.clear();
    assert!(
        block_on(conversation.native.commit_context_compaction(
            CompactedSummaryHistoryTurn::new("Prior goal preserved.", 1, 1),
            Some(unresolved),
            None,
            &harness.host(),
        ))
        .is_err()
    );
    assert_eq!(conversation.bytes(), before);
    assert_eq!(conversation.resume(&harness).state().history.turns(), &[source_turn()]);
}

#[test]
fn an_invalid_retention_cut_cannot_replace_recoverable_source_history() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(source_turn(), &harness);
    let before = conversation.bytes();
    assert!(
        block_on(conversation.native.commit_context_compaction(
            CompactedSummaryHistoryTurn::new("Prior goal preserved.", 1, 1),
            None,
            Some(ContextHistoryCut {
                turns: 99,
                ..ContextHistoryCut::default()
            }),
            &harness.host(),
        ))
        .is_err()
    );
    assert_eq!(conversation.bytes(), before);
    assert_eq!(conversation.resume(&harness).state().history.turns(), &[source_turn()]);
}

#[test]
fn an_oversized_summary_cannot_publish_a_checkpoint_or_remove_its_source() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(source_turn(), &harness);
    let before = conversation.bytes();
    assert!(
        block_on(conversation.native.commit_context_compaction(
            CompactedSummaryHistoryTurn::new(
                "x".repeat(trogonai_harness_session::conversation_frame::MAX_CONVERSATION_TEXT_BYTES + 1),
                1,
                1
            ),
            None,
            None,
            &harness.host(),
        ))
        .is_err()
    );
    assert_eq!(conversation.bytes(), before);
    assert_eq!(conversation.resume(&harness).state().history.turns(), &[source_turn()]);
}

#[test]
fn repeated_persisted_compaction_keeps_the_current_correction_and_one_complete_tool_exchange() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(source_turn(), &harness);
    let summary = format!(" {GOAL}\n{CORRECTION}\n概要。 ");
    for (index, cut) in [
        ContextHistoryCut {
            turns: 1,
            ..ContextHistoryCut::default()
        },
        ContextHistoryCut::default(),
    ]
    .into_iter()
    .enumerate()
    {
        block_on(conversation.native.commit_context_compaction(
            CompactedSummaryHistoryTurn::new(summary.clone(), 1, index + 1),
            Some(prefix()),
            Some(cut),
            &harness.host(),
        ))
        .expect("valid nonblank compaction");
    }
    let mut completed = prefix();
    completed.assistant = "Report completed.".to_owned();
    conversation.append(HistoryTurn::Assistant(Box::new(completed.clone())), &harness);
    let resumed = conversation.resume(&harness);
    let history = resumed.state().history.turns();
    assert_eq!(history.len(), 2, "replayed history: {history:#?}");
    assert!(
        matches!(&history[0], HistoryTurn::CompactedSummary(value) if value.summary == summary && value.compaction_count == 2)
    );
    assert_eq!(history[1].user(), Some(&completed.user));
    assert_eq!(history[1].assistant_text(), Some(completed.assistant.as_str()));
    assert_tool_evidence(&history[1]);
    let archive = block_on(load_conversation_archive(resumed.store())).expect("canonical archive");
    assert_eq!(archive[0], source_turn(), "source history remains recoverable");

    let mut runtime = SessionRuntime::new(3);
    runtime
        .restore(RestoredSession::new(
            resumed.state().conversation_language.clone(),
            history.to_vec(),
        ))
        .expect("runtime restore");
    let mut first_serialized = None;
    for _ in 0..3 {
        runtime.force_compaction();
        let projected = runtime.snapshot_context_history();
        assert!(projected.len() <= 3);
        let mut messages = Vec::new();
        append_history_messages(&mut messages, &projected);
        let serialized = serde_json::to_string(&messages).expect("serialized context");
        assert!(serialized.contains(GOAL));
        assert!(serialized.contains(CORRECTION));
        assert!(
            serialized.len() < 2_000,
            "repeated projection remains bounded for this retained exchange"
        );
        if let Some(previous) = &first_serialized {
            assert_eq!(
                &serialized, previous,
                "repeated projection cannot grow by re-adding retained material"
            );
        } else {
            first_serialized = Some(serialized.clone());
        }
        let calls = messages
            .iter()
            .filter_map(|message| match message {
                Message::Assistant { tool_calls, .. } => Some(tool_calls.len()),
                _ => None,
            })
            .sum::<usize>();
        let results = messages.iter().filter(|message| matches!(message, Message::ToolResult { tool_call_id, .. } if tool_call_id.as_str() == "report-read")).count();
        assert_eq!(
            (calls, results),
            (1, 1),
            "checkpoint replay and finalization must not duplicate the retained exchange"
        );
    }
}
