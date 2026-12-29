use buffa::Enumeration as _;
use grpc_nats_micro::{
    ContentType, ServiceFault,
    status_codec::{Outcome, decode_reply, encode_reply},
};

use super::*;

const BATCH: &str = "batch_1";
const MESSAGE: &str = "mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm";
const OTHER: &str = "nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";

fn expected_batch() -> peer::PeerBatch {
    let mut batch = peer::PeerBatch {
        batch_id: Some(BATCH.into()),
        message_ids: vec![MESSAGE.into()],
        ..Default::default()
    };
    batch.prepared_at.get_or_insert_default();
    batch
}

fn acknowledged_response() -> peer::AcknowledgeBatchResponse {
    let mut batch = expected_batch();
    batch.acknowledged_at.get_or_insert_default();
    peer::AcknowledgeBatchResponse { batch: batch.into() }
}

fn ack_error(code: Code) -> Result<PeerRpcClientError> {
    let fault = ServiceFault::new(trogonai_proto::google::rpc::Status {
        code: code.to_i32(),
        ..Default::default()
    })?;
    let wire = encode_reply(Outcome::Error(fault), ContentType::Protobuf)?;
    let error = decode_reply::<peer::AcknowledgeBatchResponse>(Some(&wire.headers), &wire.body, ContentType::Protobuf)
        .err()
        .ok_or_else(|| anyhow!("expected service error"))?;
    Ok(error.into())
}

#[test]
fn exact_acknowledged_batch_is_terminal_success() -> Result<()> {
    acknowledgment_receipt(&expected_batch(), &acknowledged_response())
}

#[test]
fn invalid_receipts_never_confirm_acknowledgment() {
    assert!(acknowledgment_receipt(&expected_batch(), &peer::AcknowledgeBatchResponse::default()).is_err());

    let mut missing_ack = acknowledged_response();
    missing_ack.batch.get_or_insert_default().acknowledged_at = Default::default();
    assert!(acknowledgment_receipt(&expected_batch(), &missing_ack).is_err());

    let mut wrong_batch = acknowledged_response();
    wrong_batch.batch.get_or_insert_default().batch_id = Some("other".into());
    assert!(acknowledgment_receipt(&expected_batch(), &wrong_batch).is_err());

    let mut wrong_preparation = acknowledged_response();
    wrong_preparation.batch.get_or_insert_default().prepared_at = Default::default();
    assert!(acknowledgment_receipt(&expected_batch(), &wrong_preparation).is_err());

    let mut wrong_messages = acknowledged_response();
    wrong_messages.batch.get_or_insert_default().message_ids = vec![OTHER.into()];
    assert!(acknowledgment_receipt(&expected_batch(), &wrong_messages).is_err());

    let mut mixed = acknowledged_response();
    mixed.batch.get_or_insert_default().message_ids = vec![MESSAGE.into(), OTHER.into()];
    assert!(acknowledgment_receipt(&expected_batch(), &mixed).is_err());

    let mut empty_id = expected_batch();
    empty_id.batch_id = Some(String::new());
    assert!(acknowledgment_receipt(&empty_id, &acknowledged_response()).is_err());
}

#[tokio::test]
async fn acknowledgment_retries_transient_loss_but_never_denial() -> Result<()> {
    for (code, success, expected) in [(Code::UNAVAILABLE, true, 2), (Code::PERMISSION_DENIED, false, 1)] {
        let mut attempts = 0;
        let mut fault = Some(ack_error(code)?);
        let result = confirm_acknowledgment(&expected_batch(), async || {
            attempts += 1;
            match fault.take() {
                Some(error) => Err(error),
                None => Ok(acknowledged_response()),
            }
        })
        .await;
        assert_eq!(result.is_ok(), success);
        assert_eq!(attempts, expected);
    }
    Ok(())
}

#[tokio::test]
async fn invalid_receipt_is_permanent_and_does_not_retry() -> Result<()> {
    let mut attempts = 0;
    let result = confirm_acknowledgment(&expected_batch(), async || {
        attempts += 1;
        Ok(peer::AcknowledgeBatchResponse::default())
    })
    .await;
    assert!(result.is_err());
    assert_eq!(attempts, 1);
    Ok(())
}
