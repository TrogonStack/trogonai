//! One enrolled singleton: at most one turn, then wait for the original sender
//! to acknowledge that exact managed reply. The Peer Status lookup of
//! `managed-reply-{request}` reports APPLICATION_ACKNOWLEDGED only after the
//! recipient acknowledged the singleton presentation of that reply.

#[cfg(test)]
mod tests;

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use super::acknowledgment::transient_receipt_error;
use anyhow::{Result, anyhow, ensure};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, timeout, timeout_at};
use trogon_peer::{MessageId, PeerId};
use trogon_peer_nats::{PeerRequestError, PeerRpcClient, PeerRpcClientError};
use trogonai_proto::peers::v1alpha1 as peer;

use super::{HandoffCapacityError, acknowledge, deliver_with_attempt, heartbeat, prepare, report_presence};
use crate::constants::{HEARTBEAT, POLL, ROSTER_PAGE_BOUND, TURN_TIMEOUT};
use crate::{AcpTurn, RegisteredChannelPost};

/// Sender pin for one managed reply: the original request, the reviewer who must
/// send it, and the live attachment that must be the exact recipient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedReply {
    pub original: MessageId,
    pub reviewer: PeerId,
}

/// Receiver pin for one original assignment from a trusted sender in a shared
/// collaboration. Tenant and team are checked when the enrolled run opts in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedAssignment {
    pub(crate) sender: PeerId,
    pub(crate) collaboration: String,
    pub(crate) tenant: String,
    pub(crate) team: String,
}

/// How one enrolled singleton consumes its presentation.
#[derive(Debug, Clone, Copy)]
pub(crate) enum OnceMode<'a> {
    /// A dedicated original from any authorized sender.
    Unpinned,
    CliReply(&'a ExpectedReply),
    OwnedReply(&'a ExpectedReply),
    /// Consume only an original assignment from this trusted sender.
    ExpectedAssignment {
        pin: &'a ExpectedAssignment,
    },
    /// Consume only the exact original handoff from this sender.
    ExpectedPost {
        handoff: &'a MessageId,
        sender: &'a PeerId,
    },
}

fn singleton<'a>(
    attachment: &peer::AttachmentRef,
    prepared: &'a peer::PrepareBatchResponse,
) -> Result<(&'a peer::PeerBatch, &'a peer::PreparedMessage)> {
    let batch = prepared
        .batch
        .as_option()
        .ok_or_else(|| anyhow!("missing peer batch"))?;
    let [message] = prepared.messages.as_slice() else {
        anyhow::bail!("one-shot handoff requires a dedicated inbox");
    };
    let id = message
        .metadata
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow!("missing message ID"))?;
    MessageId::new(id)?;
    ensure!(
        batch.message_ids.as_slice() == [id]
            && batch.batch_id.as_deref().is_some_and(|id| !id.is_empty())
            && !batch.acknowledged_at.is_set()
            && message.metadata.recipient_peer_id == attachment.peer_id
            && attachment.peer_id.as_deref().is_some_and(|id| !id.is_empty()),
        "invalid handoff presentation"
    );
    Ok((batch, message))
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
    pub(crate) fn accept_prepared<'a>(
        &self,
        attachment: &peer::AttachmentRef,
        prepared: &'a peer::PrepareBatchResponse,
    ) -> Result<(&'a peer::PeerBatch, &'a peer::PreparedMessage)> {
        let (batch, message) = singleton(attachment, prepared)?;
        ensure!(
            message.metadata.reply_to_message_id.as_deref() == Some(self.original.as_str())
                && message.metadata.sender_peer_id.as_deref() == Some(self.reviewer.as_str()),
            "reply does not match the expected handoff"
        );
        Ok((batch, message))
    }
}

impl ExpectedAssignment {
    /// Accept only a dedicated, unacknowledged original from the pinned sender
    /// for this attachment and collaboration. Reject a mismatched or mixed
    /// batch before any prompt, turn reservation, send, or acknowledgment.
    fn accept_prepared<'a>(
        &self,
        attachment: &peer::AttachmentRef,
        prepared: &'a peer::PrepareBatchResponse,
    ) -> Result<(&'a peer::PeerBatch, &'a peer::PreparedMessage)> {
        let (batch, message) = singleton(attachment, prepared)?;
        let original = &message.metadata;
        ensure!(
            original.reply_to_message_id.is_none()
                && original.sender_peer_id.as_deref() == Some(self.sender.as_str())
                && original.collaboration_ref.as_deref() == Some(self.collaboration.as_str()),
            "assignment does not match the expected handoff"
        );
        Ok((batch, message))
    }
}

impl OnceMode<'_> {
    fn accept_prepared<'a>(
        &self,
        attachment: &peer::AttachmentRef,
        prepared: &'a peer::PrepareBatchResponse,
    ) -> Result<(&'a peer::PeerBatch, &'a peer::PreparedMessage)> {
        match self {
            Self::Unpinned => {
                let (batch, message) = singleton(attachment, prepared)?;
                ensure!(
                    message.metadata.reply_to_message_id.is_none(),
                    "review requires an original"
                );
                Ok((batch, message))
            }
            Self::CliReply(pin) | Self::OwnedReply(pin) => pin.accept_prepared(attachment, prepared),
            Self::ExpectedAssignment { pin } => pin.accept_prepared(attachment, prepared),
            Self::ExpectedPost { handoff, sender } => {
                let (batch, message) = singleton(attachment, prepared)?;
                let original = &message.metadata;
                ensure!(
                    original.reply_to_message_id.is_none()
                        && original.message_id.as_deref() == Some(handoff.as_str())
                        && original.sender_peer_id.as_deref() == Some(sender.as_str()),
                    "post does not match the expected handoff"
                );
                Ok((batch, message))
            }
        }
    }

    /// Reply and post modes share one monotonic presentation deadline. Unpinned
    /// and expected-assignment workers keep waiting for an original.
    fn presentation_deadline(self) -> Option<Instant> {
        match self {
            Self::CliReply(_) | Self::OwnedReply(_) | Self::ExpectedPost { .. } => Some(Instant::now() + TURN_TIMEOUT),
            Self::Unpinned | Self::ExpectedAssignment { .. } => None,
        }
    }
}

// Keep the same tick cadence and absolute deadline across capacity
// deferrals. Once delivery starts it must finish under its own guards.
async fn wait_for_presentation(
    ticks: &mut Interval,
    deadline: Option<Instant>,
    mut poll: impl AsyncFnMut() -> Result<Option<peer::PrepareBatchResponse>>,
) -> Result<peer::PrepareBatchResponse> {
    let wait = async {
        loop {
            ticks.tick().await;
            if let Some(prepared) = poll().await?
                && prepared.batch.is_set()
            {
                return Ok(prepared);
            }
        }
    };
    if let Some(end) = deadline {
        ensure!(Instant::now() < end, "expected reply timed out");
        let result = timeout_at(end, wait)
            .await
            .map_err(|_| anyhow!("expected reply timed out"))?;
        ensure!(Instant::now() < end, "expected reply timed out");
        return result;
    }
    wait.await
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
    run_attached_once_confirmed(rpc, attachment, OnceMode::CliReply(&expected), prompt).await
}

/// Wait for one pinned original, reserve the turn, register the channel post
/// with that exact attempt, then prompt through the bound ACP Session. A
/// previously committed reply skips registration. Success confirms that
/// the sender acknowledged the reply, even if no post was requested.
pub async fn run_attached_post<'a, F, Fut>(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    handoff: MessageId,
    sender: PeerId,
    turn: &mut AcpTurn,
    register: F,
) -> Result<()>
where
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = Result<RegisteredChannelPost<'a>>>,
{
    ensure!(
        attachment.peer_id.as_deref().is_some_and(|id| id != sender.as_str()),
        "invalid sender"
    );
    ensure!(
        attachment.connector_id.as_deref().is_some_and(|id| !id.is_empty())
            && attachment.generation.is_some_and(|n| n > 0),
        "invalid attachment"
    );
    let mut register = Some(register);
    run_attached_once_with_attempt(
        rpc,
        attachment,
        OnceMode::ExpectedPost {
            handoff: &handoff,
            sender: &sender,
        },
        async |id, frame, attempt| {
            let register = register
                .take()
                .ok_or_else(|| anyhow!("channel post registration already consumed"))?;
            let post = register(attempt).await?;
            post.require_reservation(attachment, attempt)?;
            turn.prompt_with_registered_post(id, frame, post).await
        },
    )
    .await
}

/// Process one dedicated presentation and wait for acknowledgment if it generated a reply.
pub(crate) async fn run_attached_once_confirmed<F>(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    mode: OnceMode<'_>,
    mut prompt: F,
) -> Result<()>
where
    F: AsyncFnMut(&str, &str) -> Result<String>,
{
    run_attached_once_with_attempt(rpc, attachment, mode, async |id, frame, _attempt| {
        prompt(id, frame).await
    })
    .await
}

/// Process one dedicated presentation with the validated reserved attempt.
async fn run_attached_once_with_attempt<F>(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    mode: OnceMode<'_>,
    mut prompt: F,
) -> Result<()>
where
    F: AsyncFnMut(&str, &str, u64) -> Result<String>,
{
    let capability = peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE;
    report_presence(rpc, attachment, capability, true, None).await?;
    let deadline = mode.presentation_deadline();
    let reply_committed = AtomicBool::new(false);
    let consume = async {
        let mut ticks = interval(POLL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let prepared =
                wait_for_presentation(&mut ticks, deadline, async || prepare(rpc, attachment, None).await).await?;
            let (batch, message) = mode.accept_prepared(attachment, &prepared)?;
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
            if let OnceMode::OwnedReply(pin) = mode {
                observe_reviewer(rpc, attachment, &pin.reviewer, Visibility::Present).await?;
            }
            let mut remaining = 1;
            let committed =
                match deliver_with_attempt(rpc, attachment, batch, message, &mut remaining, &mut prompt).await {
                    Err(error) if error.is::<HandoffCapacityError>() => continue,
                    result => result?,
                };
            reply_committed.store(committed.is_some(), Ordering::Relaxed);
            acknowledge(rpc, attachment, batch).await?;
            let Some(reply_id) = committed else {
                return Ok(());
            };
            wait_for_managed_reply_ack(rpc, attachment, &request_id, reply_id.as_str(), &recipient).await?;
            return Ok(());
        }
    };
    let renew = async {
        let request = super::presence_request(attachment, capability, true, None);
        let mut ticks = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            renew_once(&reply_committed, async || rpc.heartbeat(&request).await).await?;
        }
    };
    tokio::select! {
        result = renew => result,
        result = consume => result,
    }
}

async fn renew_once(
    committed: &AtomicBool,
    mut send: impl AsyncFnMut() -> Result<peer::HeartbeatResponse, PeerRpcClientError>,
) -> Result<()> {
    // Allow two heartbeat intervals for a host restart. The host still
    // fences the original attachment against its ten-second lease.
    let deadline = Instant::now() + 2 * HEARTBEAT;
    let mut result = send().await;
    // A reply may commit while the first renewal is in flight. Only retry
    // requests known to have reached no subscriber, never an ambiguous send.
    while committed.load(Ordering::Relaxed)
        && matches!(&result, Err(PeerRpcClientError::Request(PeerRequestError::Transport(error)))
            if error.kind() == async_nats::RequestErrorKind::NoResponders)
    {
        result = timeout_at(deadline, async {
            tokio::time::sleep(POLL).await;
            send().await
        })
        .await
        .map_err(|_| anyhow!("managed lease lost"))?;
    }
    result.map(|_| ()).map_err(|_| anyhow!("managed lease lost"))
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
    Autonomous,
    Present,
    Absent,
}

pub(crate) async fn await_receiver(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    reviewer: &PeerId,
) -> Result<()> {
    let capability = peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE;
    report_presence(rpc, attachment, capability, true, None).await?;
    tokio::select! {
        result = heartbeat(rpc, attachment, capability, || true, None) => result,
        result = observe_reviewer(rpc, attachment, reviewer, Visibility::Autonomous) => result,
    }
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
        let observed = reviewer_on_roster(reviewer, &mut roster).await?;
        let matched = match visibility {
            Visibility::Autonomous => observed.is_some_and(|row| {
                row.delivery_capability.and_then(|value| value.as_known())
                    == Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE)
            }),
            Visibility::Present => observed.is_some(),
            Visibility::Absent => observed.is_none(),
        };
        if matched {
            return Ok(());
        }
    }
}

async fn reviewer_on_roster(
    reviewer: &PeerId,
    mut roster: impl AsyncFnMut(Option<String>) -> Result<peer::RosterResponse>,
) -> Result<Option<peer::PeerPresence>> {
    let mut token = None;
    for _ in 0..=ROSTER_PAGE_BOUND {
        let page = roster(token.clone()).await?;
        if let Some(row) = page
            .peers
            .into_iter()
            .find(|row| row.peer_id.as_deref() == Some(reviewer.as_str()))
        {
            return Ok(Some(row));
        }
        let Some(next) = page.next_page_token.filter(|s| !s.is_empty()) else {
            return Ok(None);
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
