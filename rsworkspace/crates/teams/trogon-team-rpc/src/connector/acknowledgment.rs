//! Exact application acknowledgment of a prepared Peer batch.
//!
//! `AcknowledgeBatch` is idempotent for the same live attachment: a lost
//! success response may be retried with the identical request, and the service
//! returns the original acknowledged batch via `AlreadyAcknowledged`. A turn
//! reservation is a different receipt and never satisfies acknowledgment.

#[cfg(test)]
mod tests;

use anyhow::{Result, anyhow, ensure};
use tokio::time::{MissedTickBehavior, interval, timeout};
use trogon_peer_nats::{PeerRequestError, PeerRpcClient, PeerRpcClientError};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::peers::v1alpha1 as peer;

use crate::constants::{POLL, TURN_TIMEOUT};

/// Record application acknowledgment for the exact prepared batch. Retries only
/// transient transport loss with the same request; never re-prompts or reserves.
pub async fn acknowledge(rpc: &PeerRpcClient, attachment: &peer::AttachmentRef, batch: &peer::PeerBatch) -> Result<()> {
    let request = peer::AcknowledgeBatchRequest {
        attachment_ref: attachment.clone().into(),
        batch_id: batch.batch_id.clone(),
    };
    confirm_acknowledgment(batch, async || rpc.acknowledge_batch(&request).await).await
}

async fn confirm_acknowledgment(
    expected: &peer::PeerBatch,
    mut send: impl AsyncFnMut() -> Result<peer::AcknowledgeBatchResponse, PeerRpcClientError>,
) -> Result<()> {
    let wait = async {
        let mut ticks = interval(POLL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            // Retry only this exact request. Denial and invalid receipts end the
            // wait; a lost heartbeat still cancels the outer worker.
            match send().await {
                Ok(response) => {
                    acknowledgment_receipt(expected, &response)?;
                    return Ok(());
                }
                Err(error) if transient_receipt_error(&error) => continue,
                Err(_) => return Err(anyhow!("peer acknowledgment unconfirmed")),
            }
        }
    };
    timeout(TURN_TIMEOUT, wait)
        .await
        .map_err(|_| anyhow!("peer acknowledgment timed out"))?
}

/// `Ok(())` only for the exact acknowledged batch. Fail closed on a missing
/// batch, substituted ids, or an unset acknowledgment timestamp.
fn acknowledgment_receipt(expected: &peer::PeerBatch, response: &peer::AcknowledgeBatchResponse) -> Result<()> {
    let batch_id = expected
        .batch_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("missing batch ID"))?;
    let batch = response
        .batch
        .as_option()
        .ok_or_else(|| anyhow!("missing acknowledgment receipt"))?;
    ensure!(
        batch.batch_id.as_deref() == Some(batch_id)
            && !expected.message_ids.is_empty()
            && batch.message_ids == expected.message_ids
            && expected.prepared_at.is_set()
            && batch.prepared_at.as_option() == expected.prepared_at.as_option()
            && batch.acknowledged_at.is_set(),
        "invalid acknowledgment receipt"
    );
    Ok(())
}

// Only use this classification for reads or idempotent acknowledgments.
pub(super) fn transient_receipt_error(error: &PeerRpcClientError) -> bool {
    match error {
        PeerRpcClientError::Request(PeerRequestError::Transport(error)) => matches!(
            error.kind(),
            async_nats::RequestErrorKind::TimedOut | async_nats::RequestErrorKind::NoResponders
        ),
        PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(error)) => {
            matches!(error.code().code(), Code::UNAVAILABLE | Code::DEADLINE_EXCEEDED)
        }
        _ => false,
    }
}
