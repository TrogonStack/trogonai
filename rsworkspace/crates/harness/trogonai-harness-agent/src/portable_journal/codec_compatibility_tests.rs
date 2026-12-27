use std::num::NonZeroU64;

use trogonai_harness_host::journal::JournalSequence;
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn};
use trogonai_harness_types::id::{ToolCallId, ToolName};
use trogonai_harness_types::{ContentHash, HistoryTurn, ToolCall, UserTurn};

use super::*;
use crate::external_work::{DispatchState, ExternalOperation, ExternalOperationId, ProducerId, RegisteredOperation};
use crate::portable_journal::constants::{SCRIPT_CHANGE_REFERENCE_OFFSET, SCRIPT_COMMAND_REFERENCE_OFFSET};
use crate::portable_journal::{ChangeEnding, RecordedAnswer, ScriptChangeEnd, ScriptChangeStart};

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

/// Written by the last writer that recorded no changes a code-mode program
/// made, while its script was running and after it was interrupted.
#[test]
fn script_records_from_before_changes_were_recorded_still_decode_and_encode_the_same() {
    let call = ToolCallId::new("script").expect("call");
    let running: &[u8] = include_bytes!("../../tests/fixtures/portable_journal/scripts/running-v13.json");
    let interrupted: &[u8] = include_bytes!("../../tests/fixtures/portable_journal/scripts/interrupted-v13.json");
    for bytes in [running, interrupted] {
        let state = decode_snapshot(bytes).expect("a snapshot from before changes");
        let again: Value = serde_json::from_slice(&encode_snapshot(&state).expect("encoded")).expect("json");
        let original: Value = serde_json::from_slice(bytes).expect("json");
        assert_eq!(
            again, original,
            "a session without a change is written as it always was"
        );
    }
    let state = decode_snapshot(running).expect("running");
    let record = state.open_turn().and_then(|open| open.script(&call)).expect("a record");
    assert_eq!((record.answers.len(), record.changes.len()), (2, 0));
    let state = decode_snapshot(interrupted).expect("interrupted");
    let open = state.open_turn().expect("an open turn");
    assert_eq!(
        open.interrupted_script(&call).map(|start| start.started_at_ms),
        Some(1_795_000_000_000)
    );
    assert!(open.interrupted_script_changes(&call).is_empty());
}

#[test]
fn a_scripts_changes_and_the_band_they_are_written_in_belong_together() {
    let bytes: &[u8] = include_bytes!("../../tests/fixtures/portable_journal/scripts/running-v13.json");
    let mut state = decode_snapshot(bytes).expect("running");
    let change = crate::portable_journal::ScriptChangeStart {
        call: ToolCallId::new("script").expect("call"),
        ordinal: 2,
        request: ContentHash::of(b"request"),
        tool: ToolName::new("edit_file").expect("tool"),
        change: crate::file_change::FileChange::Edited {
            path: crate::file_change::ChangedPath::new("a.txt"),
        }
        .into(),
    };
    let event = JournalEvent::ScriptChangeStarted(change);
    state.apply(&event).expect("a change");
    state.sequence = state.sequence.successor().expect("successor");

    let inline = encode_snapshot(&state).expect("inline");
    let version = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).expect("json")["v"].as_u64();
    assert_eq!(version(&inline), Some(SCRIPT_CHANGE_OFFSET + PLAIN_VERSION));
    assert_eq!(decode_snapshot(&inline).expect("decoded"), state);
    let reference = encode_snapshot_by_reference(&state, &[]).expect("by reference");
    assert_eq!(
        version(&reference.bytes),
        Some(SCRIPT_CHANGE_REFERENCE_OFFSET + PLAIN_VERSION)
    );
    let ParsedSnapshot::Reference(manifest) = parse_snapshot(&reference.bytes).expect("parsed") else {
        panic!("a snapshot in the reference band is by reference");
    };
    assert_eq!(manifest.decode(|_| None).expect("decoded"), state);

    // Changes under a version that has none, and a version that has them without any.
    for (bytes, version) in [
        (inline.as_slice(), writer_version(PLAIN_VERSION)),
        (bytes, SCRIPT_CHANGE_OFFSET + PLAIN_VERSION),
    ] {
        assert_eq!(
            decode_snapshot(&rewrite(bytes, |value| value["v"] = version.into())),
            Err(JournalError::Invalid)
        );
    }
    let event = encode_event(state.sequence, NonZeroU64::MIN, &event).expect("event");
    assert_eq!(version(&event), Some(SCRIPT_CHANGE_OFFSET + SCRIPT_VERSION));
    for (version, refused) in [
        (writer_version(SCRIPT_VERSION), JournalError::Invalid),
        (SCRIPT_CHANGE_OFFSET + PLAIN_VERSION, JournalError::UnsupportedVersion),
        (
            SCRIPT_CHANGE_REFERENCE_OFFSET + SCRIPT_VERSION,
            JournalError::UnsupportedVersion,
        ),
    ] {
        assert_eq!(
            decode_event(&rewrite(&event, |value| value["v"] = version.into())),
            Err(refused),
            "{version}"
        );
    }
}

/// Written by the last writer that knew file changes and no commands.
#[test]
fn a_record_of_file_changes_from_before_commands_still_decodes_and_encodes_the_same() {
    let bytes: &[u8] = include_bytes!("../../tests/fixtures/portable_journal/scripts/changed-v25.json");
    let state = decode_snapshot(bytes).expect("a snapshot from before commands");
    let again: Value = serde_json::from_slice(&encode_snapshot(&state).expect("encoded")).expect("json");
    assert_eq!(again, serde_json::from_slice::<Value>(bytes).expect("json"));
    let call = ToolCallId::new("script").expect("call");
    let record = state.open_turn().and_then(|open| open.script(&call)).expect("a record");
    assert_eq!((record.answers.len(), record.changes.len()), (3, 3));
}

#[test]
fn a_scripts_commands_and_the_band_they_are_written_in_belong_together() {
    let bytes: &[u8] = include_bytes!("../../tests/fixtures/portable_journal/scripts/running-v13.json");
    let mut state = decode_snapshot(bytes).expect("running");
    let call = ToolCallId::new("script").expect("call");
    let started = JournalEvent::ScriptChangeStarted(ScriptChangeStart {
        call: call.clone(),
        ordinal: 2,
        request: ContentHash::of(b"request"),
        tool: ToolName::new("shell").expect("tool"),
        change: crate::script_change::ScriptChange::ran(crate::script_change::CommandLine::of("make")),
    });
    state.apply(&started).expect("a command");
    state.sequence = state.sequence.successor().expect("successor");

    let version = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).expect("json")["v"].as_u64();
    let inline = encode_snapshot(&state).expect("inline");
    assert_eq!(version(&inline), Some(SCRIPT_COMMAND_OFFSET + PLAIN_VERSION));
    assert_eq!(decode_snapshot(&inline).expect("decoded"), state);
    let reference = encode_snapshot_by_reference(&state, &[]).expect("by reference");
    assert_eq!(
        version(&reference.bytes),
        Some(SCRIPT_COMMAND_REFERENCE_OFFSET + PLAIN_VERSION)
    );
    let ParsedSnapshot::Reference(manifest) = parse_snapshot(&reference.bytes).expect("parsed") else {
        panic!("a snapshot in the reference band is by reference");
    };
    assert_eq!(manifest.decode(|_| None).expect("decoded"), state);
    // A reader of file changes alone would find a command where a file belongs.
    assert_eq!(
        decode_snapshot(&rewrite(&inline, |value| value["v"] =
            (SCRIPT_CHANGE_OFFSET + PLAIN_VERSION).into())),
        Err(JournalError::Invalid)
    );

    let end = |ending| {
        JournalEvent::ScriptChangeEnded(ScriptChangeEnd {
            call: call.clone(),
            ordinal: 2,
            ending,
            answer: RecordedAnswer::Value("{}".to_owned()),
        })
    };
    let encoded = |event: &JournalEvent| encode_event(state.sequence, NonZeroU64::MIN, event).expect("event");
    for (event, offset) in [
        (started, SCRIPT_COMMAND_OFFSET),
        (end(ChangeEnding::Exited(1)), SCRIPT_COMMAND_OFFSET),
        (end(ChangeEnding::TimedOut), SCRIPT_COMMAND_OFFSET),
        (end(ChangeEnding::Failed), SCRIPT_CHANGE_OFFSET),
    ] {
        let bytes = encoded(&event);
        assert_eq!(version(&bytes), Some(offset + SCRIPT_VERSION), "{event:?}");
        let other = SCRIPT_COMMAND_OFFSET + SCRIPT_CHANGE_OFFSET - offset;
        assert_eq!(
            decode_event(&rewrite(&bytes, |value| value["v"] = (other + SCRIPT_VERSION).into())),
            Err(JournalError::Invalid),
            "{event:?}"
        );
    }
}
