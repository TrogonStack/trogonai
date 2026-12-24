//! Durable codec round trips must retain every tool-memory value a caller supplies.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_session::conversation_storage::metadata_from_state;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState,
};
use trogonai_harness_session::durable_state::{
    ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::durable_state_codec::{encode_recovery_checkpoint, parse_recovery_checkpoint};
use trogonai_harness_session::durable_turn::{durable_execution_json, parse_durable_execution};
use trogonai_harness_session::event_log::{
    Envelope, Event, EventIdentifier, HistoryTurnCommitted, decode_frame, encode_frame,
};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::projection::{Checkpoint, decode_checkpoint, encode_checkpoint};
use trogonai_harness_session::session_metadata::{decode_session_metadata, encode_session_metadata};
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
use trogonai_harness_session::turn_authority::TurnAuthority;
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::memory::{ImageUnavailableCause, ToolResultMemory};
use trogonai_harness_types::reads::ReadCoverage;
use trogonai_harness_types::tool_output::ToolResultObservations;
use trogonai_harness_types::{
    AssistantHistoryTurn, ContentHash, HistoryTurn, ModelId, PersistedToolResult, PersistedToolStatus, SessionId,
    ToolCall, ToolCallId, ToolImage, ToolName, UnixMillis, UserTurn,
};
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};

const OUTPUT: &str = "bounded tool result";
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn plain_memory() -> ToolResultMemory {
    ToolResultMemory::inline(OUTPUT.len(), OUTPUT.len(), false)
}

fn image() -> ToolImage {
    ToolImage {
        data: PNG.to_owned(),
        mime_type: "image/png".to_owned(),
    }
}

fn state(memory: ToolResultMemory) -> DurableSessionState {
    let call = ToolCall::local(
        ToolCallId::new("codec-read").unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"example.png"}"#.to_owned(),
    );
    let mut result = PersistedToolResult::new(call.id.clone(), call.name.clone(), PersistedToolStatus::Success, OUTPUT);
    result.memory = memory;
    result.created_at = Some(UnixMillis::new(11));
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("Read example.png"), "Read complete.");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    let mut state = DurableSessionState::new(
        SessionId::new("durable-tool-memory").unwrap(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(10),
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
    );
    state.updated_at = UnixMillis::new(20);
    state.history = DurableHistory::new(vec![HistoryTurn::from(turn)]);
    state
}

fn limits() -> DecodeLimits {
    DecodeLimits {
        max_history_turns: MAX_SESSION_BYTES,
        max_value_bytes: MAX_SESSION_BYTES,
    }
}

fn assert_positive_control() {
    assert_eq!(
        MAX_SESSION_BYTES,
        512 * 1024,
        "retain the existing whole-state boundary"
    );
    let memory = plain_memory()
        .covering(ReadCoverage::FileShown)
        .observing(ToolResultObservations {
            coverage: Some(ReadCoverage::FileShown),
            ..ToolResultObservations::default()
        });
    let expected = state(memory);
    let mut encoded = String::new();
    let summary = encode_state(&mut encoded, &expected).expect("the ordinary control encodes");
    assert!(encoded.len() < MAX_SESSION_BYTES);
    assert_eq!(summary.encoded_bytes, encoded.len());
    assert_eq!(summary.digest, ContentHash::of(encoded.as_bytes()));
    assert_eq!(
        decode_state(&encoded, limits()).expect("the ordinary control decodes"),
        expected
    );
    let execution = expected.history.turns()[0].execution().unwrap();
    let wire = durable_execution_json(execution);
    assert_eq!(wire["schema_version"], 13);
    assert_eq!(parse_durable_execution(&wire).unwrap(), *execution);
}

fn assert_exact_memory_roundtrip(memory: ToolResultMemory) {
    assert_positive_control();
    let expected = state(memory);
    let mut encoded = String::new();
    let summary = encode_state(&mut encoded, &expected).expect("the bounded typed result encodes");
    assert!(encoded.len() < MAX_SESSION_BYTES);
    assert_eq!(summary.encoded_bytes, encoded.len());
    assert_eq!(summary.digest, ContentHash::of(encoded.as_bytes()));
    let restored = decode_state(&encoded, limits()).expect("the emitted typed record decodes");
    assert_eq!(
        restored, expected,
        "successful durable round trip must preserve the exact typed state, not strip memory"
    );
    let execution = expected.history.turns()[0].execution().unwrap();
    let wire = durable_execution_json(execution);
    assert_eq!(parse_durable_execution(&wire).unwrap(), *execution);
    assert_eq!(
        wire["schema_version"], 16,
        "new memory requires an explicit execution reader version"
    );
}

#[test]
fn durable_codec_preserves_inline_tool_images() {
    assert_exact_memory_roundtrip(plain_memory().carrying(vec![image()]));
}

#[test]
fn durable_codec_preserves_inline_images_alongside_an_existing_saved_handle() {
    assert_exact_memory_roundtrip(
        plain_memory()
            .carrying(vec![image()])
            .saving_images("image-result-read_file-12345678-1234567890abcdef.txt"),
    );
}

#[test]
fn durable_codec_preserves_coverage_without_an_observations_record() {
    for coverage in [ReadCoverage::Partial, ReadCoverage::FileHashed, ReadCoverage::FileShown] {
        assert_exact_memory_roundtrip(plain_memory().covering(coverage));
    }
}

#[test]
fn durable_codec_preserves_unknown_image_unavailability() {
    assert_exact_memory_roundtrip(plain_memory().marking_images_unavailable());
}

#[test]
fn durable_codec_preserves_a_missing_image_cause() {
    assert_exact_memory_roundtrip(
        plain_memory().marking_images_unavailable_because(Some(ImageUnavailableCause::Missing)),
    );
}

#[test]
fn durable_codec_preserves_a_corrupt_image_cause() {
    assert_exact_memory_roundtrip(
        plain_memory().marking_images_unavailable_because(Some(ImageUnavailableCause::Corrupt)),
    );
}

#[test]
fn durable_codec_positive_control_keeps_existing_byte_limit() {
    assert_positive_control();
    let expected = state(plain_memory());
    let mut oversized = String::new();
    encode_state(&mut oversized, &expected).unwrap();
    oversized.push_str(&" ".repeat(MAX_SESSION_BYTES));
    assert!(oversized.len() > MAX_SESSION_BYTES);
    assert!(decode_state(&oversized, limits()).is_err());
}

#[test]
fn execution16_refuses_missing_unknown_or_contradictory_tool_memory_fields() {
    let expected = state(plain_memory().carrying(vec![image()]));
    let original = durable_execution_json(expected.history.turns()[0].execution().unwrap());
    assert_eq!(original["schema_version"], 16);
    assert!(parse_durable_execution(&original).is_ok());
    for field in [
        "tool_images",
        "coverage",
        "images_unavailable",
        "image_unavailable_cause",
    ] {
        let mut invalid = original.clone();
        invalid["tool_steps"][0]["tool_results"][0]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(parse_durable_execution(&invalid).is_err(), "missing {field}");
    }
    for (path, value) in [
        (
            "/tool_steps/0/tool_results/0/tool_images/0",
            serde_json::json!({"data":PNG,"mime_type":"image/png","extra":true}),
        ),
        ("/tool_steps/0/tool_results/0/tool_images", serde_json::json!({})),
        ("/tool_steps/0/tool_results/0/coverage", serde_json::json!("unknown")),
        (
            "/tool_steps/0/tool_results/0/images_unavailable",
            serde_json::json!(true),
        ),
        (
            "/tool_steps/0/tool_results/0/image_unavailable_cause",
            serde_json::json!("missing"),
        ),
    ] {
        let mut invalid = original.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(parse_durable_execution(&invalid).is_err(), "invalid {path}");
    }
    let mut downgraded = original;
    downgraded["schema_version"] = 15.into();
    assert!(parse_durable_execution(&downgraded).is_err());
}

#[test]
fn raw_state_cannot_normalize_duplicate_image_memory_into_support() {
    let expected = state(plain_memory().carrying(vec![image()]));
    let mut wire = String::new();
    encode_state(&mut wire, &expected).unwrap();
    assert_eq!(decode_state(&wire, limits()).unwrap(), expected);
    for fields in [
        "\"tool_images\":[],\"tool_images\":[",
        "\"tool_images\":[{\"data\":\"ignored\",\"mime_type\":\"image/png\"}],\"tool_images\":[",
    ] {
        let duplicate = wire.replacen("\"tool_images\":[", fields, 1);
        assert_ne!(duplicate, wire);
        assert!(decode_state(&duplicate, limits()).is_err());
    }
}

#[test]
fn execution16_preserves_context_external_data_and_independent_absent_coverage() {
    let memory = plain_memory().observing(ToolResultObservations {
        coverage: Some(ReadCoverage::FileShown),
        ..ToolResultObservations::default()
    });
    let mut expected = state(memory);
    let execution = expected.history.turns_mut()[0].execution_mut().unwrap();
    execution
        .context_notes
        .push(trogonai_harness_types::context_note::PersistedContextNote {
            note: trogonai_harness_types::context_note::ContextNote {
                kind: trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles,
                sources: Vec::new(),
                text: "Saved context".to_owned(),
            },
            after_tool_steps: 0,
        });
    execution.external_observations.push(
        trogonai_harness_types::external_observation::PersistedExternalObservation {
            observation: trogonai_harness_types::external_observation::ExternalObservation {
                producer: "fixture".to_owned(),
                subscription: "watch".to_owned(),
                generation: 1,
                delivery: "one".to_owned(),
                position: 1,
                text: "External data".to_owned(),
            },
            after_tool_steps: 0,
        },
    );
    let wire = durable_execution_json(execution);
    assert_eq!(wire["schema_version"], 16);
    assert_eq!(parse_durable_execution(&wire).unwrap(), *execution);
    let mut encoded = String::new();
    encode_state(&mut encoded, &expected).unwrap();
    assert_eq!(decode_state(&encoded, limits()).unwrap(), expected);
}

#[test]
fn tool_memory_enclosing_readers_refuse_downgraded_requirements() {
    let expected = state(plain_memory().carrying(vec![image()]));
    let number = |value| NonZeroU64::new(value).unwrap();
    let generation = EventIdentifier::from_bytes([1; EventIdentifier::BYTES]);
    let event_id = EventIdentifier::from_bytes([2; EventIdentifier::BYTES]);
    let frame = encode_frame(&Envelope {
        log_generation: generation,
        seq: number(2),
        event_id,
        timestamp: UnixMillis::new(20),
        event: Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: Default::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: expected.history.turns()[0].clone(),
        }),
    })
    .unwrap();
    assert!(decode_frame(&frame).is_ok());
    let mut value: serde_json::Value = serde_json::from_str(&frame).unwrap();
    assert_eq!(value["schema_version"], 4);
    value["schema_version"] = 3.into();
    assert!(decode_frame(&format!("{value}\n")).is_err());
    let projection = encode_checkpoint(&Checkpoint {
        session_id: expected.id.clone(),
        log_generation: generation,
        through_seq: number(2),
        through_event_id: event_id,
        through_event_log_bytes: number(frame.len() as u64),
        state: expected.clone(),
    })
    .unwrap();
    assert_eq!(decode_checkpoint(&projection).unwrap().state, expected);
    let mut value: serde_json::Value = serde_json::from_str(&projection).unwrap();
    assert_eq!(value["schema_version"], 4);
    value["schema_version"] = 3.into();
    assert!(decode_checkpoint(&value.to_string()).is_err());
    let checkpoint = RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: number(2),
        user: UserTurn::new("Continue"),
        assistant_source: DurableBytes::new("partial"),
        execution: expected.history.turns()[0].execution().unwrap().clone(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("rust/fixture1").unwrap()),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
    };
    let recovery = encode_recovery_checkpoint(&checkpoint).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&recovery).unwrap();
    assert_eq!(value["version"], 5);
    assert_eq!(parse_recovery_checkpoint(&value).unwrap(), checkpoint);
    value["version"] = 4.into();
    assert!(parse_recovery_checkpoint(&value).is_err());
    let metadata = metadata_from_state(&expected, None);
    assert_eq!(metadata.schema_version, 9);
    assert!(metadata.read_projection.is_none());
    assert!(metadata.tool_memory.is_some());
    let wire = encode_session_metadata(&metadata).unwrap();
    assert_eq!(decode_session_metadata(&wire).unwrap(), metadata);
    let mut value: serde_json::Value = serde_json::from_str(&wire).unwrap();
    value.as_object_mut().unwrap().remove("tool_memory");
    assert!(
        decode_session_metadata(&value.to_string()).is_err(),
        "number9 alone is not support"
    );
    let mut forged = metadata;
    forged.tool_memory = None;
    assert!(encode_session_metadata(&forged).is_err());
}
