//! One enrolled singleton: at most one turn, then wait for the original sender
//! to acknowledge that exact managed reply. The Peer Status lookup of
//! `managed-reply-{request}` reports APPLICATION_ACKNOWLEDGED only after the
//! recipient acknowledged the singleton presentation of that reply.

#[cfg(test)]
mod tests;

use anyhow::{Result, anyhow, ensure};
use tokio::time::{MissedTickBehavior, interval, timeout};
use trogon_peer_nats::{PeerRequestError, PeerRpcClient, PeerRpcClientError};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::peers::v1alpha1 as peer;

use super::{HandoffCapacityError, acknowledge, deliver, heartbeat, prepare, report_presence};
use crate::constants::{POLL, TURN_TIMEOUT};

/// Prepare exactly one singleton, consume at most one turn (including recovery
/// of an already-committed reply), acknowledge the original, then wait bounded
/// for the other side to acknowledge that managed reply. Incoming replies have
/// no outbound response to wait for. Heartbeat stays busy for the whole run.
pub(crate) async fn run_attached_once_confirmed<F>(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    mut prompt: F,
) -> Result<()>
where
    F: AsyncFnMut(&str, &str) -> Result<String>,
{
    let capability = peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE;
    report_presence(rpc, attachment, capability, true, None).await?;
    let consume = async {
        let mut ticks = interval(POLL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            let Some(prepared) = prepare(rpc, attachment, None).await? else {
                continue;
            };
            let Some(batch) = prepared.batch.as_option() else {
                continue;
            };
            let [message] = prepared.messages.as_slice() else {
                anyhow::bail!("one-shot review requires a dedicated inbox");
            };
            let request_id = message
                .metadata
                .message_id
                .as_deref()
                .ok_or_else(|| anyhow!("missing message ID"))?
                .to_owned();
            let recipient = message
                .metadata
                .sender_peer_id
                .as_deref()
                .ok_or_else(|| anyhow!("missing managed sender"))?
                .to_owned();
            let mut remaining = 1;
            let committed = match deliver(rpc, attachment, batch, message, &mut remaining, &mut prompt).await {
                Err(error) if error.is::<HandoffCapacityError>() => continue,
                result => result?,
            };
            acknowledge(rpc, attachment, batch).await?;
            let Some(reply_id) = committed else {
                return Ok(());
            };
            wait_for_managed_reply_ack(rpc, attachment, &request_id, reply_id.as_str(), &recipient).await?;
            return Ok(());
        }
    };
    tokio::select! {
        result = heartbeat(rpc, attachment, capability, || true, None) => result,
        result = consume => result,
    }
}

async fn wait_for_managed_reply_ack(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    request_id: &str,
    reply_id: &str,
    recipient: &str,
) -> Result<()> {
    let request = peer::StatusRequest {
        attachment_ref: attachment.clone().into(),
        idempotency_key: Some(format!("managed-reply-{request_id}")),
    };
    await_receipt(attachment, request_id, reply_id, recipient, async || {
        rpc.status(&request).await
    })
    .await
}

async fn await_receipt(
    attachment: &peer::AttachmentRef,
    request_id: &str,
    reply_id: &str,
    recipient: &str,
    mut read: impl AsyncFnMut() -> Result<peer::StatusResponse, PeerRpcClientError>,
) -> Result<()> {
    let wait = async {
        let mut ticks = interval(POLL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            // Retry only this read. Neither the send nor the model turn can
            // run again, and a lost heartbeat still ends the outer worker.
            let saved = match read().await {
                Ok(saved) => saved,
                Err(PeerRpcClientError::Request(PeerRequestError::Transport(error)))
                    if matches!(
                        error.kind(),
                        async_nats::RequestErrorKind::TimedOut | async_nats::RequestErrorKind::NoResponders
                    ) =>
                {
                    continue;
                }
                Err(PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(error)))
                    if matches!(error.code().code(), Code::UNAVAILABLE | Code::DEADLINE_EXCEEDED) =>
                {
                    continue;
                }
                Err(_) => return Err(anyhow!("managed reply acknowledgment lost")),
            };
            if managed_reply_acknowledged(&saved, attachment, request_id, reply_id, recipient)? {
                return Ok(());
            }
        }
    };
    timeout(TURN_TIMEOUT, wait)
        .await
        .map_err(|_| anyhow!("managed reply acknowledgment timed out"))?
}

/// `Ok(true)` once the recipient acknowledged this exact reply. `Ok(false)`
/// while delivery is still in flight. Fail closed on terminal loss or any
/// ambiguous substitution of id, direction or request.
fn managed_reply_acknowledged(
    saved: &peer::StatusResponse,
    attachment: &peer::AttachmentRef,
    request_id: &str,
    reply_id: &str,
    recipient: &str,
) -> Result<bool> {
    let message = saved
        .message
        .as_option()
        .ok_or_else(|| anyhow!("missing managed reply"))?;
    ensure!(
        message.message_id.as_deref() == Some(reply_id)
            && message.reply_to_message_id.as_deref() == Some(request_id)
            && message.sender_peer_id == attachment.peer_id
            && message.recipient_peer_id.as_deref() == Some(recipient)
            && saved.queued_until_ms.is_none()
            && saved.managed_reply_id.is_none()
            && saved.managed_reply_acknowledged.is_none(),
        "managed reply substituted or misrouted"
    );
    match saved.status.and_then(|status| status.as_known()) {
        Some(peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED) => Ok(true),
        Some(
            peer::MessageStatus::MESSAGE_STATUS_ACCEPTED
            | peer::MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED
            | peer::MessageStatus::MESSAGE_STATUS_BATCH_PREPARED,
        ) => Ok(false),
        Some(
            peer::MessageStatus::MESSAGE_STATUS_EXPIRED
            | peer::MessageStatus::MESSAGE_STATUS_UNAVAILABLE
            | peer::MessageStatus::MESSAGE_STATUS_CANCELLED
            | peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED,
        ) => Err(anyhow!("managed reply terminated without acknowledgment")),
        _ => Err(anyhow!("managed reply status unavailable")),
    }
}
