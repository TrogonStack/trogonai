use buffa::Message;
use serde_json::{Value, json};

use super::{assert_json_codec, assert_wire_codec, fixtures};
use crate::peers::{PeerEventCase, v1alpha1 as proto};

fn payload(name: &str) -> Value {
    fixtures::events()
        .into_iter()
        .find_map(|event| event.get(name).cloned())
        .expect("named peer event fixture")
}

#[test]
fn enrollment_attachment_and_heartbeat_facts_keep_their_own_payloads() {
    assert_json_codec::<proto::PeerEnrolled>(payload("peerEnrolled"));
    assert_json_codec::<proto::PeerAttached>(payload("peerAttached"));
    assert_json_codec::<proto::PeerHeartbeatRecorded>(payload("peerHeartbeatRecorded"));
    assert_json_codec::<proto::PeerDetached>(payload("peerDetached"));
}

#[test]
fn acceptance_intake_and_settlement_facts_preserve_distinct_ownership_evidence() {
    assert_json_codec::<proto::PeerMessageAccepted>(payload("peerMessageAccepted"));
    assert_json_codec::<proto::PeerMessageIntakeRecorded>(payload("peerMessageIntakeRecorded"));
    assert_json_codec::<proto::PeerMessageDisposed>(payload("peerMessageDisposed"));
    assert_json_codec::<proto::PeerMessageSettled>(payload("peerMessageSettled"));
}

#[test]
fn batch_preparation_fact_commits_ordered_receipts_without_fabricating_acknowledgment() {
    assert_json_codec::<proto::PeerBatchPrepared>(payload("peerBatchPrepared"));
    assert_json_codec::<proto::PeerBatchAcknowledged>(payload("peerBatchAcknowledged"));
}

#[test]
fn turn_reservation_fact_keeps_attachment_batch_message_and_attempt_together() {
    assert_json_codec::<proto::PeerTurnReserved>(payload("peerTurnReserved"));
}

#[test]
fn batch_retirement_fact_keeps_audit_coordinates_together() {
    assert_json_codec::<proto::PeerBatchRetired>(payload("peerBatchRetired"));
}

#[test]
fn peer_event_oneof_dispatch_covers_each_registered_fact() {
    for fixture in fixtures::events() {
        assert_json_codec::<proto::PeerEvent>(fixture);
    }
}

fn promoted_payload<Payload>(name: &str)
where
    Payload: Message + serde::de::DeserializeOwned + serde::Serialize + std::fmt::Debug + PartialEq,
    PeerEventCase: From<Payload>,
    Option<PeerEventCase>: From<Payload>,
{
    let fixture = payload(name);
    let inner = assert_json_codec::<Payload>(fixture.clone());
    let direct = PeerEventCase::from(inner.clone());
    let optional: Option<PeerEventCase> = inner.into();
    assert_eq!(optional.as_ref(), Some(&direct));
    let promoted = proto::PeerEvent { event: optional };
    let mut expected = serde_json::Map::new();
    expected.insert(name.to_owned(), fixture);
    assert_eq!(serde_json::to_value(&promoted).unwrap(), Value::Object(expected));
    assert_wire_codec(&promoted.encode_to_vec(), &promoted);
}

#[test]
fn public_payload_promotions_select_the_corresponding_wire_oneof_case() {
    promoted_payload::<proto::PeerEnrolled>("peerEnrolled");
    promoted_payload::<proto::PeerAttached>("peerAttached");
    promoted_payload::<proto::PeerHeartbeatRecorded>("peerHeartbeatRecorded");
    promoted_payload::<proto::PeerDetached>("peerDetached");
    promoted_payload::<proto::PeerMessageAccepted>("peerMessageAccepted");
    promoted_payload::<proto::PeerMessageIntakeRecorded>("peerMessageIntakeRecorded");
    promoted_payload::<proto::PeerBatchPrepared>("peerBatchPrepared");
    promoted_payload::<proto::PeerBatchAcknowledged>("peerBatchAcknowledged");
    promoted_payload::<proto::PeerMessageDisposed>("peerMessageDisposed");
    promoted_payload::<proto::PeerMessageSettled>("peerMessageSettled");
    promoted_payload::<proto::PeerTurnReserved>("peerTurnReserved");
    promoted_payload::<proto::PeerBatchRetired>("peerBatchRetired");
}

#[test]
fn same_event_case_fragments_merge_nested_batch_fields_and_append_receipts() {
    let first = assert_json_codec::<proto::PeerEvent>(json!({"peerBatchPrepared": {
        "batch": {"batchId": "batch_local", "messageIds": ["message_incoming_one"]},
        "receipts": [fixtures::incoming_receipt("message_incoming_one", 11)]
    }}));
    let second = assert_json_codec::<proto::PeerEvent>(json!({"peerBatchPrepared": {
        "batch": {"messageIds": ["message_incoming_two"], "preparedAt": fixtures::PREPARED},
        "receipts": [fixtures::incoming_receipt("message_incoming_two", 12)]
    }}));
    let expected = assert_json_codec::<proto::PeerEvent>(json!({"peerBatchPrepared": {
        "batch": fixtures::batch(), "receipts": [fixtures::incoming_receipt("message_incoming_one", 11), fixtures::incoming_receipt("message_incoming_two", 12)]
    }}));
    let wire = [first.encode_to_vec(), second.encode_to_vec()].concat();
    assert_wire_codec(&wire, &expected);
    let merged = proto::PeerEvent::decode_from_slice(&wire).unwrap();
    assert!(matches!(merged.event, Some(PeerEventCase::PeerBatchPrepared(ref fact)) if fact.receipts.len() == 2));
}

#[test]
fn a_different_oneof_case_replaces_the_previous_case_without_mixing_facts() {
    let enrolled =
        assert_json_codec::<proto::PeerEvent>(json!({"peerEnrolled": {"enrollment": fixtures::enrollment()}}));
    let detached = assert_json_codec::<proto::PeerEvent>(
        json!({"peerDetached": {"attachmentRef": fixtures::attachment_ref(), "detachedAt": fixtures::LEASE_END}}),
    );
    let wire = [enrolled.encode_to_vec(), detached.encode_to_vec()].concat();
    assert_wire_codec(&wire, &detached);
    let duplicate_oneof = json!({"peerEnrolled": {}, "peerDetached": {}});
    assert!(serde_json::from_value::<proto::PeerEvent>(duplicate_oneof).is_err());
}

#[test]
fn unknown_wire_fields_leave_the_event_oneof_absent() {
    let unknown = proto::PeerEvent::decode_from_slice(b"\xf8\x07\x01").unwrap();
    assert!(unknown.event.is_none());
    assert!(unknown.encode_to_vec().is_empty());
}
