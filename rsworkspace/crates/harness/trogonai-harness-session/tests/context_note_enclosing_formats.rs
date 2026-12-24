//! An older reader must refuse new context authority before considering recovery rollback.
#![allow(clippy::unwrap_used)]

use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_host::Environment as _;
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint;
use trogonai_harness_session::projection::decode_checkpoint;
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
use trogonai_harness_types::execution::{ExecutionMemory, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{ModelId, ModelRecoveryAction, ModelRecoveryCause, ProviderId, SessionId, UnixMillis};

fn number(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}
fn named(value: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([value; EventIdentifier::BYTES])
}
fn execution(captured: bool, external: bool, _turn: u64) -> ExecutionMemory {
    let mut execution = ExecutionMemory::default();
    if captured {
        execution
            .context_notes
            .push(trogonai_harness_types::context_note::PersistedContextNote {
                note: trogonai_harness_types::context_note::ContextNote {
                    kind: trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles,
                    sources: Vec::new(),
                    text: "Old shell handles are unavailable.".into(),
                },
                after_tool_steps: 0,
            });
        execution.initial_runtime_context = Some(trogonai_harness_types::context_note::CapturedRuntimeContext {
            fixed: vec!["initial instructions".into()],
            current: vec!["initial runtime".into()],
        });
    }
    if external {
        execution.external_observations.push(
            trogonai_harness_types::external_observation::PersistedExternalObservation {
                observation: trogonai_harness_types::external_observation::ExternalObservation {
                    producer: "admitted-producer".into(),
                    subscription: "watch".into(),
                    generation: 1,
                    delivery: "delivery".into(),
                    position: 1,
                    text: "external-enclosing-format-data".into(),
                },
                after_tool_steps: 0,
            },
        );
    }
    execution
}

fn fixture(captured: bool) -> serde_json::Value {
    fixture_flags(captured, false)
}

fn fixture_flags(captured: bool, external: bool) -> serde_json::Value {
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
    turn.execution = execution(captured, external, 1);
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
        execution: execution(captured, external, 2),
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
fn enclosing_formats_advertise_captured_context_requirements() {
    let cases = vec![fixture(false), fixture(true)];
    if let Some(path) = ProcessEnvironment.var("TROGONAI_AGENT_CONTEXT_COMPAT_FIXTURE") {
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

#[test]
fn enclosing_formats_version_external_data_and_refuse_stripped_nested_requirements() {
    for external in [false, true] {
        let case = fixture_flags(false, external);
        for (field, base, prior_extended) in [
            ("frame", 1, 2),
            ("metadata", 4, 5),
            ("projection", 1, 2),
            ("recovery", 2, 3),
        ] {
            let value: serde_json::Value = serde_json::from_str(case[field].as_str().unwrap()).unwrap();
            let key = if field == "recovery" {
                "version"
            } else {
                "schema_version"
            };
            assert_eq!(
                value[key],
                if external { prior_extended + 1 } else { base },
                "{field} external={external}"
            );
        }
        let mut recovery: serde_json::Value = serde_json::from_str(case["recovery"].as_str().unwrap()).unwrap();
        assert!(parse_recovery_checkpoint(&recovery).is_ok());
        let mut projection: serde_json::Value = serde_json::from_str(case["projection"].as_str().unwrap()).unwrap();
        assert!(decode_checkpoint(case["projection"].as_str().unwrap()).is_ok());
        if external {
            recovery["version"] = 3.into();
            assert!(parse_recovery_checkpoint(&recovery).is_err());
            projection["schema_version"] = 2.into();
            assert!(decode_checkpoint(&serde_json::to_string(&projection).unwrap()).is_err());
            let mut frame: serde_json::Value = serde_json::from_str(case["frame"].as_str().unwrap()).unwrap();
            frame["schema_version"] = 2.into();
            let first = case["log"].as_str().unwrap().lines().next().unwrap();
            let stripped = format!("{}\n{}\n", first, serde_json::to_string(&frame).unwrap());
            assert!(reduce_jsonl(&stripped, None).is_err());
        }
    }
}
