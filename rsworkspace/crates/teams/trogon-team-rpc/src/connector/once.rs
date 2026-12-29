//! One enrolled singleton: at most one turn, then wait for the original sender
//! to acknowledge that exact managed reply. The Peer Status lookup of
//! `managed-reply-{request}` reports APPLICATION_ACKNOWLEDGED only after the
//! recipient acknowledged the singleton presentation of that reply.

#[cfg(test)]
mod tests;

use super::acknowledgment::transient_receipt_error;
use anyhow::{Result, anyhow, ensure};
use tokio::time::{MissedTickBehavior, interval, timeout};
use trogon_peer::{MessageId, PeerId};
use trogon_peer_nats::{PeerRpcClient, PeerRpcClientError};
use trogonai_proto::peers::v1alpha1 as peer;

use super::{HandoffCapacityError, acknowledge, deliver, heartbeat, prepare, report_presence};
use crate::constants::{POLL, ROSTER_PAGE_BOUND, TURN_TIMEOUT};

/// Sender pin for one managed reply: the original request, the reviewer who must
/// send it, and the live attachment that must be the exact recipient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedReply {
    pub original: MessageId,
    pub reviewer: PeerId,
}

impl ExpectedReply {
    /// Parse the accepted message ID and the Peer ID selected by the sender.
    pub fn parse(original: &str, reviewer: &str) -> Result<Self, trogon_peer::PeerValueError> {
        Ok(Self {
            original: MessageId::new(original)?,
            reviewer: PeerId::parse(reviewer)?,
        })
    }

    /// Accept only a dedicated, unacknowledged presentation of that reply for
    /// this attachment. Reject a mismatched or mixed batch before any prompt,
    /// turn reservation, send, or acknowledgment.
    fn accept_prepared<'a>(
        &self,
        attachment: &peer::AttachmentRef,
        prepared: &'a peer::PrepareBatchResponse,
    ) -> Result<(&'a peer::PeerBatch, &'a peer::PreparedMessage)> {
        let batch = prepared
            .batch
            .as_option()
            .ok_or_else(|| anyhow!("missing peer batch"))?;
        let [message] = prepared.messages.as_slice() else {
            anyhow::bail!("expected reply requires a dedicated inbox");
        };
        let reply = &message.metadata;
        let reply_id = reply
            .message_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("missing reply ID"))?;
        ensure!(
            batch.message_ids.as_slice() == [reply_id]
                && batch.batch_id.as_deref().is_some_and(|id| !id.is_empty())
                && !batch.acknowledged_at.is_set()
                && reply.reply_to_message_id.as_deref() == Some(self.original.as_str())
                && reply.sender_peer_id.as_deref() == Some(self.reviewer.as_str())
                && reply.recipient_peer_id == attachment.peer_id
                && attachment.peer_id.as_deref().is_some_and(|id| !id.is_empty()),
            "reply does not match the expected handoff"
        );
        Ok((batch, message))
    }
}

/// Wait for a single reply to the sender's original request. A different
/// sender, request or mixed batch fails before reserving or acknowledging
/// anything. This consumes one turn and never sends a reply of its own.
pub async fn run_attached_reply(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    original: MessageId,
    reviewer: PeerId,
    prompt: impl AsyncFnMut(&str, &str) -> Result<String>,
) -> Result<()> {
    ensure!(
        attachment.peer_id.as_deref().is_some_and(|id| id != reviewer.as_str()),
        "invalid reviewer"
    );
    let expected = ExpectedReply { original, reviewer };
    run_attached_once_confirmed(rpc, attachment, Some(&expected), false, prompt).await
}

/// Process one dedicated presentation and wait for acknowledgment if it generated a reply.
pub(crate) async fn run_attached_once_confirmed<F>(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    expected: Option<&ExpectedReply>,
    owned_sender: bool,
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
            let (batch, message) = match expected {
                Some(pin) => pin.accept_prepared(attachment, &prepared)?,
                None => {
                    let [message] = prepared.messages.as_slice() else {
                        anyhow::bail!("one-shot review requires a dedicated inbox");
                    };
                    (batch, message)
                }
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
            // The reviewer may leave immediately after reading the ACK.
            // Establish presence before spending this Session's only turn.
            if owned_sender && let Some(pin) = expected {
                observe_reviewer(rpc, attachment, &pin.reviewer, Visibility::Present).await?;
            }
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
                Err(error) if transient_receipt_error(&error) => continue,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Present,
    Absent,
}

// The reviewer needs both live bindings to read the receipt. A roster change
// controls only the sender lifetime. It cannot confirm delivery.
pub(crate) async fn hold_sender_binding(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    reviewer: &PeerId,
) -> Result<()> {
    let capability = peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE;
    tokio::select! {
        result = heartbeat(rpc, attachment, capability, || true, None) => result,
        result = observe_reviewer(rpc, attachment, reviewer, Visibility::Absent) => result,
    }
}

async fn observe_reviewer(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    reviewer: &PeerId,
    visibility: Visibility,
) -> Result<()> {
    let wait = wait_for_reviewer(reviewer, visibility, async |page_token| {
        rpc.roster(&peer::RosterRequest {
            attachment_ref: attachment.clone().into(),
            page_token,
            page_size: None,
        })
        .await
        .map_err(|_| anyhow!("reviewer presence unavailable"))
    });
    timeout(TURN_TIMEOUT, wait).await?
}

async fn wait_for_reviewer(
    reviewer: &PeerId,
    visibility: Visibility,
    mut roster: impl AsyncFnMut(Option<String>) -> Result<peer::RosterResponse>,
) -> Result<()> {
    let mut ticks = interval(POLL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let present = reviewer_on_roster(reviewer, &mut roster).await?;
        if present != (visibility == Visibility::Present) {
            continue;
        }
        return Ok(());
    }
}

async fn reviewer_on_roster(
    reviewer: &PeerId,
    mut roster: impl AsyncFnMut(Option<String>) -> Result<peer::RosterResponse>,
) -> Result<bool> {
    let mut token = None;
    for _ in 0..=ROSTER_PAGE_BOUND {
        let page = roster(token.clone()).await?;
        if page
            .peers
            .iter()
            .any(|peer| peer.peer_id.as_deref() == Some(reviewer.as_str()))
        {
            return Ok(true);
        }
        let Some(next) = page.next_page_token.filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        let next = PeerId::parse(next)?;
        ensure!(
            token.as_deref().is_none_or(|prev| prev < next.as_str()),
            "roster did not advance"
        );
        token = Some(next.to_string());
    }
    Err(anyhow!("roster exceeded page bound"))
}
