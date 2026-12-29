use super::private_claim_events;
use trogon_peer::PeerState;
use trogonai_proto::peers::v1alpha1::{MessageMetadata, OutboxEntry, PeerBatch};

#[test]
fn private_recovery_reuses_only_the_matching_committed_reply() {
    let mut state = PeerState::default();
    assert_eq!(private_claim_events(&state), 5);
    state.batches.push(PeerBatch {
        message_ids: vec!["request".into()],
        ..Default::default()
    });
    assert_eq!(private_claim_events(&state), 4);
    state.outbox.push(OutboxEntry {
        idempotency_key: Some("managed-reply-other".into()),
        message: MessageMetadata {
            reply_to_message_id: Some("request".into()),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    });
    assert_eq!(private_claim_events(&state), 4);
    state.outbox[0].idempotency_key = Some("managed-reply-request".into());
    assert_eq!(private_claim_events(&state), 2);
    state.outbox[0].message = MessageMetadata {
        reply_to_message_id: Some("other".into()),
        ..Default::default()
    }
    .into();
    assert_eq!(private_claim_events(&state), 4);
}
