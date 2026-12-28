use serde_json::json;

use super::{assert_json_codec, fixtures};
use crate::peers::v1alpha1 as proto;

#[test]
fn enrollment_requests_keep_native_correlation_separate_from_service_identity() {
    let request = json!({
        "installationId": "installation_alpha", "nativeSessionId": "native_alpha",
        "connectorId": "connector_alpha", "collaborationRef": "collaboration_alpha", "displayName": "Review"
    });
    assert_json_codec::<proto::EnrollRequest>(request);
    assert_json_codec::<proto::EnrollResponse>(json!({"peerId": "peer_alpha", "attachment": fixtures::attachment()}));
}

#[test]
fn heartbeat_and_detach_request_pairs_preserve_attachment_fencing() {
    assert_json_codec::<proto::HeartbeatRequest>(
        json!({"attachmentRef": fixtures::attachment_ref(), "availability": "PEER_AVAILABILITY_BLOCKED", "condition": "PEER_CONDITION_INPUT", "activeAt": fixtures::OBSERVED}),
    );
    assert_json_codec::<proto::HeartbeatResponse>(json!({"attachment": fixtures::attachment()}));
    assert_json_codec::<proto::DetachRequest>(json!({"attachmentRef": fixtures::attachment_ref()}));
    assert_json_codec::<proto::DetachResponse>(json!({}));
}

#[test]
fn roster_wire_keeps_page_cursor_and_each_rows_liveness_observation() {
    assert_json_codec::<proto::RosterRequest>(
        json!({"attachmentRef": fixtures::attachment_ref(), "pageSize": 16, "pageToken": "cursor_current"}),
    );
    let mut second = fixtures::presence();
    second["peerId"] = json!("peer_beta");
    second["displayName"] = json!("Implement");
    assert_json_codec::<proto::RosterResponse>(
        json!({"peers": [fixtures::presence(), second], "nextPageToken": "cursor_next"}),
    );
}

#[test]
fn send_and_status_pairs_preserve_original_message_and_retry_key() {
    assert_json_codec::<proto::SendRequest>(
        json!({"attachmentRef": fixtures::attachment_ref(), "recipientPeerId": "peer_beta", "idempotencyKey": "send_outgoing", "text": "hello peer", "replyToMessageId": "message_previous"}),
    );
    assert_json_codec::<proto::SendResponse>(json!({"message": fixtures::metadata()}));
    assert_json_codec::<proto::StatusRequest>(
        json!({"attachmentRef": fixtures::attachment_ref(), "idempotencyKey": "send_outgoing"}),
    );
    assert_json_codec::<proto::StatusResponse>(
        json!({"message": fixtures::metadata(), "status": "MESSAGE_STATUS_BATCH_PREPARED", "observedAt": fixtures::PREPARED, "requestBatch": fixtures::batch()}),
    );
    assert_json_codec::<proto::StatusResponse>(
        json!({"message": fixtures::metadata(), "status": "MESSAGE_STATUS_BATCH_PREPARED", "observedAt": fixtures::PREPARED, "reservedTurns": 1, "turnLimit": 3}),
    );
}

#[test]
fn delivery_pairs_keep_preparation_and_application_acknowledgment_distinct() {
    assert_json_codec::<proto::PrepareBatchRequest>(
        json!({"attachmentRef": fixtures::attachment_ref(), "promptId": "prompt_alpha", "expectedRequestId": "message_incoming_one"}),
    );
    assert_json_codec::<proto::PrepareBatchRequest>(
        json!({"attachmentRef": fixtures::attachment_ref(), "reserveTurnFor": "message_incoming_one"}),
    );
    assert_json_codec::<proto::PrepareBatchResponse>(
        json!({"batch": fixtures::batch(), "messages": [fixtures::prepared_message("message_incoming_one"), fixtures::prepared_message("message_incoming_two")], "contentAvailability": "CONTENT_AVAILABILITY_AVAILABLE"}),
    );
    assert_json_codec::<proto::PrepareBatchResponse>(json!({"reservedTurnAttempt": 1}));
    assert_json_codec::<proto::AcknowledgeBatchRequest>(
        json!({"attachmentRef": fixtures::attachment_ref(), "batchId": "batch_local"}),
    );
    assert_json_codec::<proto::AcknowledgeBatchResponse>(json!({"batch": fixtures::acknowledged_batch()}));
    let unavailable = assert_json_codec::<proto::PrepareBatchResponse>(json!({
        "batch": fixtures::batch(), "contentAvailability": "CONTENT_AVAILABILITY_RETRY_UNAVAILABLE"
    }));
    assert!(unavailable.messages.is_empty());
    assert_eq!(unavailable.batch.batch_id.as_deref(), Some("batch_local"));
}
