use serde_json::json;

use super::{assert_json_codec, fixtures};
use crate::peers::{state_v1alpha1 as state, v1alpha1 as proto};

#[test]
fn identity_and_presence_views_keep_owner_attachment_and_activity_distinct() {
    assert_json_codec::<proto::AttachmentRef>(fixtures::attachment_ref());
    assert_json_codec::<proto::PeerEnrollment>(fixtures::enrollment());
    assert_json_codec::<proto::PeerAttachment>(fixtures::attachment());
    assert_json_codec::<proto::PeerPresence>(fixtures::presence());
}

#[test]
fn message_views_keep_durable_metadata_separate_from_erasable_text() {
    assert_json_codec::<proto::MessageMetadata>(fixtures::metadata());
    assert_json_codec::<proto::MessageContent>(json!({"text": "hello peer"}));
    assert_json_codec::<proto::PreparedMessage>(fixtures::prepared_message("message_incoming_one"));
}

#[test]
fn inbox_outbox_receipts_and_batches_preserve_retry_and_settlement_identity() {
    assert_json_codec::<proto::RecipientReceipt>(fixtures::receipt());
    assert_json_codec::<proto::OutboxEntry>(fixtures::outbox());
    assert_json_codec::<proto::InboxEntry>(fixtures::inbox("message_incoming_one", 7));
    assert_json_codec::<proto::PeerBatch>(fixtures::acknowledged_batch());
    assert_json_codec::<proto::PeerTurnReserved>(fixtures::turn_reservation());
    assert_json_codec::<proto::PeerBatchRetired>(fixtures::retirement());
}

#[test]
fn peer_state_retention_keeps_mailbox_order_and_attachment_fence_together() {
    assert_json_codec::<state::PeerState>(fixtures::state());
}

#[test]
fn wire_presence_preserves_zero_empty_values_and_empty_nested_messages() {
    let absent = assert_json_codec::<proto::AttachmentRef>(json!({}));
    let present =
        assert_json_codec::<proto::AttachmentRef>(json!({"peerId": "", "connectorId": "", "generation": "0"}));
    assert_eq!(absent.generation, None);
    assert_eq!(present.generation, Some(0));
    assert_eq!(present.peer_id.as_deref(), Some(""));
    assert_ne!(absent, present);
    assert_json_codec::<proto::PeerAttachment>(json!({"attachmentRef": {}, "status": "ATTACHMENT_STATUS_UNSPECIFIED"}));
    assert_json_codec::<proto::MessageMetadata>(
        json!({"contentSizeBytes": 0, "contentRef": {"digest": {"value": ""}}}),
    );
    assert_json_codec::<proto::InboxEntry>(json!({"message": {}, "intakeOrdinal": "0", "disposition": {}}));
    assert_json_codec::<proto::OutboxEntry>(
        json!({"idempotencyKey": "", "semanticDigest": "", "message": {}, "settlement": {}}),
    );
    assert_json_codec::<proto::PeerBatch>(json!({"batchId": ""}));
    assert_json_codec::<state::PeerState>(json!({"enrollment": {}, "attachment": {}, "nextIntakeOrdinal": "0"}));
    for empty in [json!({"messageIds": []}), json!({"messageIds": null})] {
        let batch: proto::PeerBatch = serde_json::from_value(empty).unwrap();
        assert!(batch.message_ids.is_empty());
        assert_eq!(serde_json::to_value(batch).unwrap(), json!({}));
    }
    for empty in [
        json!({"inbox": [], "outbox": [], "batches": [], "dispositions": [], "turnReservations": [], "retirements": []}),
        json!({"inbox": null, "outbox": null, "batches": null, "dispositions": null, "turnReservations": null, "retirements": null}),
    ] {
        let state: state::PeerState = serde_json::from_value(empty).unwrap();
        assert!(
            state.inbox.is_empty()
                && state.outbox.is_empty()
                && state.batches.is_empty()
                && state.dispositions.is_empty()
                && state.turn_reservations.is_empty()
                && state.retirements.is_empty()
        );
    }
}

#[test]
fn stored_content_reference_views_preserve_locator_and_digest_as_one_value() {
    assert_json_codec::<proto::ContentSemanticFingerprint>(fixtures::semantic_fingerprint());
    assert_json_codec::<proto::StorageLocator>(json!({"value": "content_outgoing"}));
    assert_json_codec::<proto::Digest>(json!({"algorithm": "sha256", "value": fixtures::DIGEST}));
    assert_json_codec::<proto::ClaimCheck>(fixtures::content_ref());
}
