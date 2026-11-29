use std::num::NonZeroU64;

use trogonai_harness_host::journal::JournalSequence;
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn};
use trogonai_harness_types::id::{ToolCallId, ToolName};
use trogonai_harness_types::{ContentHash, HistoryTurn, ToolCall, UserTurn};

use super::*;
use crate::external_work::{DispatchState, ExternalOperation, ExternalOperationId, ProducerId, RegisteredOperation};

fn closed_external() -> ExternalOperation {
    ExternalOperation {
        producer: ProducerId::new("producer").expect("producer"),
        registration: RegisteredOperation {
            id: ExternalOperationId::new("operation").expect("operation"),
            call: ToolCall::local(
                ToolCallId::new("call").expect("call"),
                ToolName::new("shell").expect("tool"),
                "{}".into(),
            ),
            request_digest: ContentHash::of(b"request"),
        },
        turn: NonZeroU64::new(1).expect("turn"),
        closed: true,
        result: None,
        applied: false,
        dispatch: DispatchState::Prepared,
    }
}

fn external_only() -> JournalState {
    let mut state = JournalState {
        sequence: JournalSequence::new(1),
        ..JournalState::default()
    };
    state.external.push(closed_external());
    state
}

fn projection_only() -> JournalState {
    let mut state = JournalState::default();
    let replacement = state
        .prepare_history_replacement(CompactedSummaryHistoryTurn::new("kept", 0, 1), None, None, None)
        .expect("replacement");
    state.replace_history(&replacement).expect("applied");
    state.sequence = JournalSequence::new(1);
    state
}

fn observed_turn() -> HistoryTurn {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect"), "answer");
    turn.execution.external_observations.push(PersistedExternalObservation {
        observation: ExternalObservation {
            producer: "producer".into(),
            subscription: "watch".into(),
            generation: 1,
            delivery: "delivery".into(),
            position: 1,
            text: "seen".into(),
        },
        after_tool_steps: 0,
    });
    HistoryTurn::Assistant(Box::new(turn))
}

fn rewrite(bytes: &[u8], edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
    let mut value: serde_json::Value = serde_json::from_slice(bytes).expect("json");
    edit(&mut value);
    serde_json::to_vec(&value).expect("bytes")
}

#[test]
fn writer_epoch_preserves_legacy_shape_validation() {
    let external = external_only();
    let external_bytes = encode_snapshot(&external).expect("origin external v4");
    let external_json: serde_json::Value = serde_json::from_slice(&external_bytes).unwrap();
    assert_eq!(external_json["v"], writer_version(EXTERNAL_VERSION));
    assert!(external_json.get("projections").is_none());
    assert!(external_json.get("context_start").is_none());
    assert!(external_json.get("subscriptions").is_none());
    assert_eq!(external_json["external"].as_array().unwrap().len(), 1);
    assert_eq!(decode_snapshot(&external_bytes).unwrap(), external);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&encode_snapshot(&external).unwrap()).unwrap()["v"],
        writer_version(EXTERNAL_VERSION)
    );

    let projected = projection_only();
    let projected_bytes = encode_snapshot(&projected).expect("primary projection v4");
    let projected_json: serde_json::Value = serde_json::from_slice(&projected_bytes).unwrap();
    assert_eq!(projected_json["v"], writer_version(EXTERNAL_VERSION));
    assert_eq!(projected_json["projections"].as_array().unwrap().len(), 1);
    assert!(projected_json.get("external").is_none());
    assert_eq!(decode_snapshot(&projected_bytes).unwrap(), projected);

    let mut mixed = projected.clone();
    mixed.external = external.external.clone();
    let mixed_bytes = encode_snapshot(&mixed).expect("mixed v6");
    let mixed_json: serde_json::Value = serde_json::from_slice(&mixed_bytes).unwrap();
    assert_eq!(mixed_json["v"], writer_version(PROJECTION_COMBINED_VERSION));
    assert_eq!(decode_snapshot(&mixed_bytes).unwrap(), mixed);
    assert_eq!(
        decode_snapshot(&rewrite(&mixed_bytes, |value| value["v"] = 4.into())),
        Err(JournalError::Invalid)
    );
    assert_eq!(
        decode_snapshot(&rewrite(&mixed_bytes, |value| {
            value["legacy_note"] = serde_json::json!(true);
        })),
        Err(JournalError::Invalid)
    );
    assert_eq!(
        decode_snapshot(&rewrite(&mixed_bytes, |value| {
            value["projections"] = serde_json::json!([]);
        })),
        Err(JournalError::Invalid)
    );
    let v5_ceiling = mixed_json["v"].as_u64().unwrap() > SUBSCRIPTION_VERSION;
    assert!(v5_ceiling);
    assert_eq!(
        if v5_ceiling {
            Err(JournalError::UnsupportedVersion)
        } else {
            decode_snapshot(&mixed_bytes).map(|_| ())
        },
        Err(JournalError::UnsupportedVersion)
    );

    let compacted = projected
        .prepare_history_replacement(CompactedSummaryHistoryTurn::new("again", 0, 1), None, None, None)
        .expect("second compaction");
    let object = encode_event(
        JournalSequence::new(2),
        NonZeroU64::new(1).unwrap(),
        &JournalEvent::ContextCompacted(Box::new(compacted)),
    )
    .unwrap();
    let object_json: serde_json::Value = serde_json::from_slice(&object).unwrap();
    assert_eq!(object_json["v"], writer_version(EXTERNAL_VERSION));
    assert!(object_json["data"].is_object());
    assert!(matches!(
        decode_event(&object).unwrap().2,
        JournalEvent::ContextCompacted(_)
    ));
    assert_eq!(
        decode_event(&rewrite(&object, |value| {
            value["data"] = serde_json::json!([]);
        })),
        Err(JournalError::Invalid)
    );

    let replaced = encode_event(
        JournalSequence::new(2),
        NonZeroU64::new(1).unwrap(),
        &JournalEvent::HistoryReplaced(vec![observed_turn()]),
    )
    .unwrap();
    let replaced_json: serde_json::Value = serde_json::from_slice(&replaced).unwrap();
    assert_eq!(replaced_json["v"], writer_version(SUBSCRIPTION_VERSION));
    assert!(replaced_json["data"].is_array());
    assert!(matches!(
        decode_event(&replaced).unwrap().2,
        JournalEvent::HistoryReplaced(_)
    ));
    assert_eq!(
        decode_event(&rewrite(&replaced, |value| value["v"] = 4.into())),
        Err(JournalError::Invalid)
    );
}

#[test]
fn authentic_frozen_writer_snapshots_and_events_remain_readable() {
    let snapshots: &[(&[u8], u64, bool, bool)] = &[
        (
            include_bytes!("../../tests/fixtures/portable_journal/epoch-legacy/external-only-v4.json"),
            4,
            true,
            false,
        ),
        (
            include_bytes!("../../tests/fixtures/portable_journal/epoch-legacy/projection-only-v4.json"),
            4,
            false,
            true,
        ),
        (
            include_bytes!("../../tests/fixtures/portable_journal/epoch-legacy/mixed-projection-external-v6.json"),
            6,
            true,
            true,
        ),
        (
            include_bytes!("../../tests/fixtures/portable_journal/epoch-legacy/observed-history-v5.json"),
            5,
            false,
            false,
        ),
    ];
    for &(bytes, version, external, projected) in snapshots {
        let original: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(original["v"], version);
        let state = decode_snapshot(bytes).expect("authentic frozen-writer snapshot");
        assert_eq!(!state.external.is_empty(), external);
        assert_eq!(!state.projections.is_empty(), projected);
        let current = encode_snapshot(&state).unwrap();
        let encoded: serde_json::Value = serde_json::from_slice(&current).unwrap();
        assert_eq!(encoded["v"], writer_version(version));
        assert_eq!(decode_snapshot(&current).unwrap(), state);
    }
    let compacted = include_bytes!("../../tests/fixtures/portable_journal/epoch-legacy/context-compacted-v4.json");
    assert!(matches!(
        decode_event(compacted).unwrap().2,
        JournalEvent::ContextCompacted(_)
    ));
    let replaced = include_bytes!("../../tests/fixtures/portable_journal/epoch-legacy/history-replaced-v5.json");
    assert!(matches!(
        decode_event(replaced).unwrap().2,
        JournalEvent::HistoryReplaced(_)
    ));
}

#[test]
fn writer_epoch_rejects_gaps_and_unknown_raw_versions() {
    let event = encode_event(
        JournalSequence::new(1),
        NonZeroU64::new(1).unwrap(),
        &JournalEvent::TurnProgressCleared,
    )
    .unwrap();
    for version in [0, 19, u64::MAX] {
        assert_eq!(
            decode_event(&rewrite(&event, |value| value["v"] = version.into())),
            Err(JournalError::UnsupportedVersion)
        );
    }
    // 6, 12 and 18 spell the code-mode replay version (plain, legacy and
    // current writer), which belongs to script events alone.
    for version in [6, 12, 18] {
        assert_eq!(
            decode_event(&rewrite(&event, |value| value["v"] = version.into())),
            Err(JournalError::Invalid)
        );
    }
    let snapshot = encode_snapshot(&JournalState::default()).unwrap();
    for version in [0, 19, u64::MAX] {
        assert_eq!(
            decode_snapshot(&rewrite(&snapshot, |value| value["v"] = version.into())),
            Err(JournalError::UnsupportedVersion)
        );
    }
}

/// Blobs a by-reference fixture names, by digest.
fn fixture_blobs() -> Value {
    serde_json::from_slice(include_bytes!(
        "../../tests/fixtures/portable_journal/by-reference/blobs.json"
    ))
    .expect("blobs")
}

#[test]
fn by_reference_records_from_the_first_writer_still_decode() {
    let blobs = fixture_blobs();
    let blob = |digest: &ContentHash| blobs.get(digest.to_string()).and_then(Value::as_str).map(str::as_bytes);
    let ParsedSnapshot::Reference(manifest) = parse_snapshot(include_bytes!(
        "../../tests/fixtures/portable_journal/by-reference/snapshot-v19.json"
    ))
    .expect("snapshot") else {
        panic!("a version 19 snapshot is by reference");
    };
    let state = manifest.decode(blob).expect("decode snapshot");
    let texts: Vec<_> = state
        .history
        .iter()
        .map(|turn| turn.assistant_text().expect("assistant"))
        .collect();
    assert_eq!(
        texts,
        ["answer to remember plums", "first by reference", "second by reference"]
    );

    let event = ParsedEvent::parse(include_bytes!(
        "../../tests/fixtures/portable_journal/by-reference/history-replaced-v19.json"
    ))
    .expect("event");
    assert_eq!(event.digests().len(), 3);
    let (_, _, JournalEvent::HistoryReplaced(replaced), _) = event.decode(blob).expect("decode event") else {
        panic!("a version 19 event is a history replacement");
    };
    let mut reversed = state.history.clone();
    reversed.reverse();
    assert_eq!(replaced, reversed);
    // Without its blobs the same event is refused rather than replayed short.
    assert_eq!(
        decode_event(include_bytes!(
            "../../tests/fixtures/portable_journal/by-reference/history-replaced-v19.json"
        )),
        Err(JournalError::Invalid)
    );
}
