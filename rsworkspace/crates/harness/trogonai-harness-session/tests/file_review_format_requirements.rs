//! An older reader must refuse new review authority before considering recovery rollback.
#![allow(clippy::unwrap_used)]

use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_host::Environment as _;
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_session::{
    conversation_storage::metadata_from_state,
    durable::DurableBytes,
    durable_state::{
        DurableSessionPreferences, ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition,
        RecoveryToolState,
    },
    durable_state_codec::encode_recovery_checkpoint,
    event_log::{
        Envelope, Event, EventIdentifier, HistoryTurnCommitted, IdentifierSequence, ReplacementReason,
        ReplacementWriteOptions, SessionStarted, encode_frame, reduce_jsonl, write_state_replacement,
    },
    layout::WorkspaceRoot,
    projection::{Checkpoint, encode_checkpoint},
    session_metadata::encode_session_metadata,
    turn_authority::TurnAuthority,
};
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{
    CommittedFileKind, CommittedFileLine, CommittedFilePresentation, CommittedFileReview, DiffStat, ModelId,
    ModelRecoveryAction, ModelRecoveryCause, PersistedToolResult, PersistedToolStatus, ProviderId, SessionId, ToolCall,
    ToolCallId, ToolLifecycleId, ToolName, TurnId, UnixMillis,
};

fn number(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}
fn named(value: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([value; EventIdentifier::BYTES])
}
fn execution(captured: bool, turn: u64) -> ExecutionMemory {
    let call = ToolCallId::new("edit").unwrap();
    let mut presentation = CommittedFilePresentation::new(
        "file.txt",
        CommittedFileKind::Edited,
        vec![CommittedFileLine::addition(1, "new")],
        DiffStat {
            additions: 1,
            deletions: 0,
        },
    )
    .from_call(ToolLifecycleId::new(TurnId::new(turn), call.clone()));
    if captured {
        presentation.review_lines = Some(CommittedFileReview::Inline(vec![CommittedFileLine::addition(1, "new")]));
    }
    let mut result = PersistedToolResult::new(
        call.clone(),
        ToolName::new("edit_file").unwrap(),
        PersistedToolStatus::Success,
        "edited",
    );
    result.memory = result.memory.committing(presentation);
    ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            tool_calls: vec![ToolCall::local(
                call,
                ToolName::new("edit_file").unwrap(),
                r#"{"path":"file.txt","old_string":"old","new_string":"new"}"#.into(),
            )],
            tool_results: vec![result],
            ..ToolExecutionStep::default()
        }],
        ..ExecutionMemory::default()
    }
}
fn fixture(captured: bool) -> serde_json::Value {
    let root = WorkspaceRoot::new("/workspace").unwrap();
    let first = encode_frame(&Envelope {
        log_generation: named(1),
        seq: number(1),
        event_id: named(2),
        timestamp: UnixMillis::new(10),
        event: Event::SessionStarted(SessionStarted {
            id: SessionId::new("review-format").unwrap(),
            created_at: UnixMillis::new(10),
            origin_workspace_root: root.clone(),
            workspace_root: root,
            conversation_language: Default::default(),
            preferences: DurableSessionPreferences::new(ModelId::new("model").unwrap()),
            subagent_child: false,
        }),
    })
    .unwrap();
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("edit"), "done");
    turn.execution = execution(captured, 1);
    let frame = encode_frame(&Envelope {
        log_generation: named(1),
        seq: number(2),
        event_id: named(3),
        timestamp: UnixMillis::new(20),
        event: Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: Default::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(turn)),
        }),
    })
    .unwrap();
    let log = first + &frame;
    let state = reduce_jsonl(&log, None).unwrap().state;
    let projection = encode_checkpoint(&Checkpoint {
        session_id: state.id.clone(),
        log_generation: named(1),
        through_seq: number(2),
        through_event_id: named(3),
        through_event_log_bytes: number(log.len() as u64),
        state: state.clone(),
    })
    .unwrap();
    let metadata = encode_session_metadata(&metadata_from_state(&state, None)).unwrap();
    let checkpoint = RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: number(2),
        user: UserTurn::new("continue"),
        assistant_source: DurableBytes::new("partial"),
        execution: execution(captured, 2),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("model").unwrap()),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).unwrap(), 0, false).unwrap(),
    };
    let recovery = encode_recovery_checkpoint(&checkpoint).unwrap();
    let mut replacement = String::new();
    write_state_replacement(
        &mut replacement,
        &state,
        ReplacementWriteOptions {
            log_generation: named(1),
            first_seq: number(3),
            replacement_id: named(4),
            event_ids: &mut IdentifierSequence::from_seed(10),
            timestamp: UnixMillis::new(20),
            reason: ReplacementReason::LogCompaction,
        },
    )
    .unwrap();
    serde_json::json!({"captured":captured,"frame":frame,"log":log,"metadata":metadata,"projection":projection,"recovery":recovery,"replacement":replacement,"generation":named(1).to_string(),"event_id":named(3).to_string()})
}
#[test]
fn enclosing_formats_advertise_captured_review_requirements() {
    let cases = vec![fixture(false), fixture(true)];
    if let Some(path) = ProcessEnvironment.var("TROGONAI_AGENT_REVIEW_COMPAT_FIXTURE") {
        std::fs::write(path, serde_json::to_vec(&cases).unwrap()).unwrap();
    }
    for case in cases {
        let captured = case["captured"].as_bool().unwrap();
        for (field, legacy, current) in [
            ("frame", 1, 2),
            ("metadata", 4, 5),
            ("projection", 1, 2),
            ("recovery", 2, 3),
        ] {
            let value: serde_json::Value = serde_json::from_str(case[field].as_str().unwrap()).unwrap();
            let version = if field == "recovery" {
                "version"
            } else {
                "schema_version"
            };
            assert_eq!(
                value[version],
                if captured { current } else { legacy },
                "{field} captured={captured}"
            );
        }
        for line in case["replacement"].as_str().unwrap().lines() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(value["schema_version"], if captured { 2 } else { 1 });
        }
    }
}
