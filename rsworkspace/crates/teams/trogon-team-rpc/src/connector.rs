//! A single consumer for one attached Session. The Peer histories, including
//! the sender's idempotency index, are the recovery point on reconnect.

mod acknowledgment;
mod claimed;
mod once;
pub use acknowledgment::acknowledge;
pub use claimed::{ClaimedAssignment, run_claimed};
pub use once::{ExpectedAssignment, ExpectedReply, run_attached_post, run_attached_reply};
pub(crate) use once::{OnceMode, await_receiver, hold_sender_binding, run_attached_once_confirmed};

use std::{
    num::{NonZeroU32, NonZeroU64},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, anyhow, ensure};
use buffa::Enumeration as _;
use tokio::time::{MissedTickBehavior, interval, timeout};
use trogon_peer_context::{MAX_MESSAGE_BYTES, PeerContext};
use trogon_peer_nats::{PeerRpcClient, PeerRpcClientError};
use trogonai_proto::{google::rpc::Code, peers::v1alpha1 as peer};

use crate::constants::{HEARTBEAT, POLL, TURN_TIMEOUT};

/// Poll an idle Session without waiting for a user prompt. Stop on loss of the
/// lease, authority or an ambiguous turn result. An unacknowledged presentation
/// remains available to the next authenticated attachment.
pub async fn run_attached(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    budget: NonZeroU32,
    mut prompt: impl AsyncFnMut(&str, &str) -> Result<String>,
) -> Result<()> {
    let mut ticks = interval(POLL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let capability = peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE;
    report_presence(rpc, attachment, capability, false, None).await?;
    let busy = AtomicBool::new(false);
    let consume = async {
        let mut remaining = budget.get();
        'poll: loop {
            ticks.tick().await;
            let Some(reply) = prepare(rpc, attachment, None).await? else {
                continue;
            };
            let Some(batch) = reply.batch.as_option() else {
                continue;
            };
            for message in &reply.messages {
                busy.store(true, Ordering::Relaxed);
                if let Err(error) = deliver(rpc, attachment, batch, message, &mut remaining, &mut prompt).await {
                    // Recheck the presentation and reply index without replaying earlier messages.
                    if error.is::<HandoffCapacityError>() && reply.messages.len() == 1 {
                        continue 'poll;
                    }
                    return Err(error);
                }
                busy.store(false, Ordering::Relaxed);
            }
            acknowledge(rpc, attachment, batch).await?;
            if remaining == 0 {
                return Ok(());
            }
        }
    };
    tokio::select! {
        result = heartbeat(rpc, attachment, capability, || busy.load(Ordering::Relaxed), None) => result,
        result = consume => result,
    }
}

// None means a temporary hold. An empty response is an available, idle inbox.
pub(crate) async fn prepare(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    expected: Option<&trogon_peer::MessageId>,
) -> Result<Option<peer::PrepareBatchResponse>> {
    let reply = rpc
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: attachment.clone().into(),
            prompt_id: None,
            expected_request_id: expected.map(|id| id.as_str().to_owned()),
            reserve_turn_for: None,
        })
        .await
        .map_err(|_| anyhow!("managed preparation failed"))?;
    if reply.content_availability.and_then(|a| a.as_known())
        == Some(peer::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE)
    {
        return Ok(None);
    }
    if let Some(batch) = reply.batch.as_option() {
        PeerContext::render(batch, &reply.messages)?;
    } else {
        ensure!(reply.messages.is_empty(), "missing peer batch");
    }
    Ok(Some(reply))
}

pub(crate) async fn heartbeat(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    capability: peer::DeliveryCapability,
    busy: impl Fn() -> bool,
    private_role: Option<(&str, NonZeroU64)>,
) -> Result<()> {
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        heartbeat.tick().await;
        report_presence(rpc, attachment, capability, busy(), private_role).await?;
    }
}

/// Renew the connector lease. Ready private-role workers advertise their
/// configured role and max budget; busy, ordinary and recovery heartbeats omit
/// both so prior willingness clears.
pub(crate) async fn report_presence(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    capability: peer::DeliveryCapability,
    busy: bool,
    private_role: Option<(&str, NonZeroU64)>,
) -> Result<()> {
    rpc.heartbeat(&presence_request(attachment, capability, busy, private_role))
        .await
        .map_err(|_| anyhow!("managed lease lost"))
        .map(|_| ())
}

fn presence_request(
    attachment: &peer::AttachmentRef,
    capability: peer::DeliveryCapability,
    busy: bool,
    private_role: Option<(&str, NonZeroU64)>,
) -> peer::HeartbeatRequest {
    let (private_role_id, private_max_budget) = match private_role {
        Some((role, budget)) if !busy => (Some(role.to_owned()), Some(budget.get())),
        _ => (None, None),
    };
    peer::HeartbeatRequest {
        attachment_ref: attachment.clone().into(),
        delivery_capability: Some(capability.into()),
        availability: Some(
            if busy {
                peer::PeerAvailability::PEER_AVAILABILITY_BUSY
            } else {
                peer::PeerAvailability::PEER_AVAILABILITY_READY
            }
            .into(),
        ),
        private_role_id,
        private_max_budget,
        ..Default::default()
    }
}

fn reply_id(message: &peer::MessageMetadata) -> Result<Option<trogon_peer::MessageId>> {
    let id = message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow!("missing committed reply ID"))?;
    Ok(Some(trogon_peer::MessageId::new(id)?))
}

#[derive(Debug, thiserror::Error)]
#[error("active handoff capacity reached")]
struct HandoffCapacityError;

/// Consume a durable attempt before an automatic ACP turn. A normal
/// preparation response from an older host never authorizes execution.
pub async fn reserve_managed_turn(rpc: &PeerRpcClient, attachment: &peer::AttachmentRef, id: &str) -> Result<()> {
    reserve_managed_turn_attempt(rpc, attachment, id).await.map(|_| ())
}

/// Reserve one durable attempt and return the validated attempt number.
async fn reserve_managed_turn_attempt(rpc: &PeerRpcClient, attachment: &peer::AttachmentRef, id: &str) -> Result<u64> {
    let response = rpc
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: attachment.clone().into(),
            reserve_turn_for: Some(id.to_owned()),
            ..Default::default()
        })
        .await
        .map_err(|error| match error {
            PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
                if fault.status().code == Code::RESOURCE_EXHAUSTED.to_i32()
                    && fault.message() == "managed turn budget exhausted" =>
            {
                anyhow!("managed turn budget exhausted")
            }
            PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
                if fault.status().code == Code::RESOURCE_EXHAUSTED.to_i32()
                    && fault.message() == "active handoff capacity reached" =>
            {
                anyhow!(HandoffCapacityError)
            }
            _ => anyhow!("managed turn reservation unconfirmed"),
        })?;
    let attempt = response
        .reserved_turn_attempt
        .filter(|attempt| (1..=trogon_peer::MANAGED_TURN_LIMIT).contains(attempt))
        .ok_or_else(|| anyhow!("invalid managed turn receipt"))?;
    ensure!(
        !response.batch.is_set() && response.messages.is_empty() && response.content_availability.is_none(),
        "invalid managed turn receipt"
    );
    Ok(u64::from(attempt))
}

async fn deliver(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    batch: &peer::PeerBatch,
    message: &peer::PreparedMessage,
    remaining: &mut u32,
    mut prompt: impl AsyncFnMut(&str, &str) -> Result<String>,
) -> Result<Option<trogon_peer::MessageId>> {
    deliver_with_attempt(
        rpc,
        attachment,
        batch,
        message,
        remaining,
        async |id, frame, _attempt| prompt(id, frame).await,
    )
    .await
}

/// Consume one reserved attempt and invoke the private callback only after a
/// validated reservation. A replayed reply never reaches the callback.
async fn deliver_with_attempt(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    batch: &peer::PeerBatch,
    message: &peer::PreparedMessage,
    remaining: &mut u32,
    mut prompt: impl AsyncFnMut(&str, &str, u64) -> Result<String>,
) -> Result<Option<trogon_peer::MessageId>> {
    let metadata = &message.metadata;
    let id = metadata
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow!("missing message ID"))?;
    ensure!(
        metadata.recipient_peer_id == attachment.peer_id,
        "wrong managed recipient"
    );
    let key = format!("managed-reply-{id}");
    if metadata.reply_to_message_id.is_none() {
        // Losing the acknowledgment must not run a second turn after the reply was committed.
        let status = rpc
            .status(&peer::StatusRequest {
                attachment_ref: attachment.clone().into(),
                idempotency_key: Some(key.clone()),
            })
            .await;
        match status {
            Ok(saved) => {
                ensure!(
                    saved.message.reply_to_message_id == metadata.message_id
                        && saved.message.recipient_peer_id == metadata.sender_peer_id
                        && saved.message.sender_peer_id == attachment.peer_id,
                    "reply key conflict"
                );
                return reply_id(&saved.message);
            }
            Err(PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)))
                if fault.status().code == Code::NOT_FOUND.to_i32() => {}
            Err(_) => return Err(anyhow!("cannot establish managed reply status")),
        }
    }
    // Isolate each sender. A response must never quote another sender's private assignment.
    let single = peer::PeerBatch {
        message_ids: vec![id.to_owned()],
        ..batch.clone()
    };
    let frame = PeerContext::render(&single, std::slice::from_ref(message))?;
    let next_remaining = remaining
        .checked_sub(1)
        .ok_or_else(|| anyhow!("managed turn budget exhausted"))?;
    let attempt = reserve_managed_turn_attempt(rpc, attachment, id).await?;
    *remaining = next_remaining;
    let output = timeout(TURN_TIMEOUT, prompt(id, frame.as_str(), attempt))
        .await
        .map_err(|_| anyhow!("managed turn timed out"))?
        .map_err(|_| anyhow!("managed turn did not complete"))?;
    // Deliver responses to the originating Session without starting a reply loop.
    if metadata.reply_to_message_id.is_some() {
        return Ok(None);
    }
    ensure!(
        !output.trim().is_empty() && output.len() <= MAX_MESSAGE_BYTES,
        "invalid managed reply size"
    );
    let confirmed = rpc
        .send(&peer::SendRequest {
            attachment_ref: attachment.clone().into(),
            recipient_peer_id: metadata.sender_peer_id.clone(),
            idempotency_key: Some(key),
            text: Some(output),
            reply_to_message_id: Some(id.to_owned()),
            ..Default::default()
        })
        .await
        .map_err(|_| anyhow!("managed reply unconfirmed"))?;
    ensure!(
        confirmed.message.reply_to_message_id == metadata.message_id
            && confirmed.message.recipient_peer_id == metadata.sender_peer_id
            && confirmed.message.sender_peer_id == attachment.peer_id,
        "unexpected managed reply"
    );
    reply_id(&confirmed.message)
}
