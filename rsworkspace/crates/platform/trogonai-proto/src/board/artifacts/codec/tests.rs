use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;
use crate::board::artifacts::ArtifactOutcomeCase;

fn artifact(revision: u64) -> v1::Artifact {
    v1::Artifact {
        media: vec![v1::ArtifactMedia {
            id: "media-1".to_owned(),
            name: "diagram.png".to_owned(),
            content_type: "image/png".to_owned(),
            size: 42,
            uploaded_revision: revision,
        }],
        id: "art-1".to_owned(),
        number: 1,
        issue_id: "issue-1".to_owned(),
        revision,
        creator: "actor".to_owned(),
        updated_by: "actor".to_owned(),
        created_at_ms: 10,
        updated_at_ms: 20,
        content: v1::NewArtifact {
            kind: v1::ArtifactKind::Generic,
            name: "Plan".to_owned(),
            body: "Body".to_owned(),
        }
        .into(),
    }
}

fn receipt() -> v1::ArtifactReceipt {
    v1::ArtifactReceipt {
        key: "key-1".to_owned(),
        fingerprint: vec![7; 32],
    }
}

fn event(outcome: ArtifactOutcomeCase) -> v1::ArtifactEvent {
    v1::ArtifactEvent {
        uploads: vec![v1::Upload {
            name: "diagram.png".to_owned(),
            content: vec![1, 2, 3],
        }],
        issue_id: "issue-1".to_owned(),
        actor: "actor".to_owned(),
        receipt: receipt().into(),
        task_outputs: v1::TaskOutputReceipt {
            task_id: "task".into(),
            epoch: 1,
            numbers: vec![1, 2],
        }
        .into(),
        outcome: v1::ArtifactOutcome { outcome: Some(outcome) }.into(),
    }
}

fn decode(event_type: &str, payload: &[u8]) -> v1::ArtifactEvent {
    <v1::ArtifactEvent as EventDecode>::decode(EventData::new(event_type, payload))
        .unwrap()
        .into_decoded()
        .unwrap()
}

fn assert_case(outcome: ArtifactOutcomeCase, public_kind: &str) {
    let event = event(outcome);

    assert_eq!(event.kind().unwrap(), public_kind);
    assert_eq!(
        event.event_type().unwrap(),
        <v1::ArtifactEvent as buffa::MessageName>::FULL_NAME
    );

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = decode(event.event_type().unwrap(), &encoded);

    assert_eq!(decoded, event);
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/board/artifacts/codec/fixtures")
        .join(format!("{public_kind}.json"));
    let mut expected = event;
    expected.task_outputs = Default::default();
    assert_eq!(decode(public_kind, &std::fs::read(fixture).unwrap()), expected);
}

#[test]
fn every_artifact_outcome_round_trips_with_its_public_kind() {
    assert_case(v1::Artifact { ..artifact(1) }.into(), "issue.artifact_created");
    assert_case(v1::Artifact { ..artifact(2) }.into(), "issue.artifact_updated");
    assert_case(
        v1::DeletedArtifact { number: 1, revision: 3 }.into(),
        "issue.artifact_deleted",
    );
    assert_case(
        v1::MovedArtifact {
            number: 1,
            revision: 3,
            before: Some(2),
            order_token: "token".to_owned(),
        }
        .into(),
        "issue.artifact_moved",
    );
}

#[test]
fn artifact_outcome_version_tracks_the_accepted_revision() {
    let saved = event(v1::Artifact { ..artifact(2) }.into());
    let deleted = event(v1::DeletedArtifact { number: 4, revision: 5 }.into());

    assert_eq!(saved.outcome.version().unwrap(), (1, 2));
    assert_eq!(deleted.outcome.version().unwrap(), (4, 5));
}

#[test]
fn event_codec_rejects_missing_outcome() {
    let event = v1::ArtifactEvent::default();

    assert!(matches!(
        EventEncode::encode(&event),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_codec_rejects_outcome_without_transition() {
    let event = v1::ArtifactEvent {
        outcome: v1::ArtifactOutcome::default().into(),
        ..Default::default()
    };

    assert!(matches!(
        EventEncode::encode(&event),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        <v1::ArtifactEvent as EventDecode>::decode(EventData::new(
            <v1::ArtifactEvent as buffa::MessageName>::FULL_NAME,
            &event.encode_to_vec()
        )),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_codec_rejects_missing_inner_outcome() {
    let event = v1::ArtifactEvent {
        outcome: v1::ArtifactOutcome { outcome: None }.into(),
        ..Default::default()
    };

    assert!(matches!(
        EventEncode::encode(&event),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
    assert!(matches!(event.kind(), Err(ArtifactEventPayloadError::MissingEvent)));
    assert!(matches!(
        event.outcome.as_option().unwrap().kind(),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.outcome.version(),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));

    let payload = event.encode_to_vec();
    assert!(matches!(
        <v1::ArtifactEvent as EventDecode>::decode(EventData::new(
            <v1::ArtifactEvent as buffa::MessageName>::FULL_NAME,
            &payload
        )),
        Err(ArtifactEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::ArtifactEvent as EventDecode>::decode(EventData::new("trogonai.board.artifacts.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::ArtifactEvent as EventDecode>::decode(EventData::new(
            <v1::ArtifactEvent as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(ArtifactEventPayloadError::Decode(_))
    ));
}

fn state() -> state_v1::ArtifactsStateSnapshot {
    state_v1::ArtifactsStateSnapshot {
        transfer_fence: Some("transfer".into()),
        released_transfers: vec!["prior-transfer".into()],
        last_number: 2,
        task_outputs: vec![v1::TaskOutputReceipt {
            task_id: "task".into(),
            epoch: 1,
            numbers: vec![1, 2],
        }],
        order: state_v1::ArtifactOrder { numbers: vec![2, 1] }.into(),
        active: vec![artifact(1), artifact(2)],
        applied: vec![state_v1::AppliedActor {
            actor: "actor".to_owned(),
            receipts: vec![state_v1::AppliedReceipt {
                key: "key-1".to_owned(),
                fingerprint: vec![7; 32],
                number: 1,
                revision: 2,
            }],
        }],
    }
}

#[test]
fn state_snapshot_round_trips_all_artifact_values() {
    let state = state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::ArtifactsStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_preserves_absent_order() {
    let mut state = state();
    state.order = Default::default();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::ArtifactsStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert!(decoded.order.is_unset());
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::ArtifactsStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::ArtifactsStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(
        <state_v1::ArtifactsStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err()
    );
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let state = state();
    let encoded = EncodedSnapshot::new(
        "trogonai.board.artifacts.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state.encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::ArtifactsStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}

fn legacy_decoded(event_type: &str, payload: &[u8]) -> Option<v1::ArtifactEvent> {
    <v1::ArtifactEvent as EventDecode>::decode(EventData::new(event_type, payload))
        .ok()
        .and_then(EventDecodeOutcome::into_decoded)
}

fn legacy_artifact(revision: u64, kind: v1::ArtifactKind, name: &str, media: Vec<v1::ArtifactMedia>) -> v1::Artifact {
    v1::Artifact {
        media,
        id: "art-1".to_owned(),
        number: 1,
        issue_id: "issue-1".to_owned(),
        revision,
        creator: "actor".to_owned(),
        updated_by: "editor".to_owned(),
        created_at_ms: 10,
        updated_at_ms: 20,
        content: v1::NewArtifact {
            kind,
            name: name.to_owned(),
            body: "Body".to_owned(),
        }
        .into(),
    }
}

fn legacy_event(
    uploads: Vec<v1::Upload>,
    receipt: Option<v1::ArtifactReceipt>,
    outcome: ArtifactOutcomeCase,
) -> v1::ArtifactEvent {
    v1::ArtifactEvent {
        uploads,
        issue_id: "issue-1".to_owned(),
        actor: "actor".to_owned(),
        receipt: receipt.into(),
        outcome: v1::ArtifactOutcome { outcome: Some(outcome) }.into(),
        task_outputs: Default::default(),
    }
}

#[test]
fn event_decode_reads_legacy_json_created_generic_artifact() {
    let payload = br#"{"uploads":[{"name":"diagram.png","content":"AQID"}],"issue_id":"issue-1","actor":"actor","receipt":{"key":"key-1","fingerprint":[7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7]},"outcome":{"Saved":{"media":[{"id":"media-1","name":"diagram.png","content_type":"image/png","size":42,"uploaded_revision":1}],"id":"art-1","number":1,"issue_id":"issue-1","revision":1,"creator":"actor","updated_by":"editor","created_at_ms":10,"updated_at_ms":20,"kind":"generic","name":"Notes","body":"Body"}}}"#;
    let expected = legacy_event(
        vec![v1::Upload {
            name: "diagram.png".to_owned(),
            content: vec![1, 2, 3],
        }],
        Some(receipt()),
        legacy_artifact(
            1,
            v1::ArtifactKind::Generic,
            "Notes",
            vec![v1::ArtifactMedia {
                id: "media-1".to_owned(),
                name: "diagram.png".to_owned(),
                content_type: "image/png".to_owned(),
                size: 42,
                uploaded_revision: 1,
            }],
        )
        .into(),
    );

    assert_eq!(legacy_decoded("issue.artifact_created", payload), Some(expected));
}

#[test]
fn event_decode_reads_legacy_json_updated_link_artifact() {
    let payload = br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Saved":{"id":"art-1","number":1,"issue_id":"issue-1","revision":2,"creator":"actor","updated_by":"editor","created_at_ms":10,"updated_at_ms":20,"kind":"link","name":"Docs","body":"Body"}}}"#;
    let expected = legacy_event(
        Vec::new(),
        None,
        legacy_artifact(2, v1::ArtifactKind::Link, "Docs", Vec::new()).into(),
    );

    assert_eq!(legacy_decoded("issue.artifact_updated", payload), Some(expected));
}

#[test]
fn event_decode_reads_legacy_json_created_plan_artifact() {
    let payload = br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Saved":{"id":"art-1","number":1,"issue_id":"issue-1","revision":1,"creator":"actor","updated_by":"editor","created_at_ms":10,"updated_at_ms":20,"kind":"plan","name":"Plan","body":"Body"}}}"#;
    let expected = legacy_event(
        Vec::new(),
        None,
        legacy_artifact(1, v1::ArtifactKind::Plan, "Plan", Vec::new()).into(),
    );

    assert_eq!(legacy_decoded("issue.artifact_created", payload), Some(expected));
}

#[test]
fn event_decode_reads_legacy_json_updated_embedded_html_artifact() {
    let payload = br#"{"issue_id":"issue-1","actor":"actor","receipt":{"key":"key-1","fingerprint":[7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7]},"outcome":{"Saved":{"id":"art-1","number":1,"issue_id":"issue-1","revision":3,"creator":"actor","updated_by":"editor","created_at_ms":10,"updated_at_ms":20,"kind":"embedded_html","name":"Page","body":"Body"}}}"#;
    let expected = legacy_event(
        Vec::new(),
        Some(receipt()),
        legacy_artifact(3, v1::ArtifactKind::EmbeddedHtml, "Page", Vec::new()).into(),
    );

    assert_eq!(legacy_decoded("issue.artifact_updated", payload), Some(expected));
}

#[test]
fn event_decode_reads_legacy_json_deleted_artifact() {
    let payload =
        br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Deleted":{"number":1,"revision":4}}}"#;
    let expected = legacy_event(Vec::new(), None, v1::DeletedArtifact { number: 1, revision: 4 }.into());

    assert_eq!(legacy_decoded("issue.artifact_deleted", payload), Some(expected));
}

#[test]
fn event_decode_reads_legacy_json_moved_artifact() {
    let anchored = br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Moved":{"number":2,"revision":1,"before":1,"order_token":"token"}}}"#;
    let last = br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Moved":{"number":2,"revision":1,"before":null,"order_token":"token"}}}"#;
    let moved = |before| {
        legacy_event(
            Vec::new(),
            None,
            v1::MovedArtifact {
                number: 2,
                revision: 1,
                before,
                order_token: "token".to_owned(),
            }
            .into(),
        )
    };

    assert_eq!(legacy_decoded("issue.artifact_moved", anchored), Some(moved(Some(1))));
    assert_eq!(legacy_decoded("issue.artifact_moved", last), Some(moved(None)));
}

#[test]
fn event_decode_rejects_legacy_json_under_the_wrong_event_type() {
    let payload =
        br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Deleted":{"number":1,"revision":4}}}"#;

    assert!(matches!(
        <v1::ArtifactEvent as EventDecode>::decode(EventData::new("issue.artifact_moved", payload)),
        Err(ArtifactEventPayloadError::Decode(ArtifactEventDecodeError::LegacyJson(
            LegacyArtifactEventError::KindMismatch { .. }
        )))
    ));
}

#[test]
fn event_decode_rejects_malformed_legacy_json() {
    assert!(matches!(
        <v1::ArtifactEvent as EventDecode>::decode(EventData::new("issue.artifact_created", b"{")),
        Err(ArtifactEventPayloadError::Decode(ArtifactEventDecodeError::LegacyJson(
            LegacyArtifactEventError::Json(_)
        )))
    ));
}

#[test]
fn state_snapshot_ignores_legacy_json_snapshot_type() {
    let legacy = br#"{"last_number":1,"order":null,"active":{},"applied":{}}"#;
    let encoded = EncodedSnapshot::new(
        "board.issue_artifacts.v1",
        StreamPosition::try_new(7).unwrap(),
        legacy.to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::ArtifactsStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
