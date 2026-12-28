//! A single consumer for one attached Session. The Peer histories, including
//! the sender's idempotency index, are the recovery point on reconnect.

use std::{
    num::NonZeroU32,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Result, anyhow, ensure};
use buffa::Enumeration as _;
use tokio::time::{MissedTickBehavior, interval, timeout};
use trogon_peer_context::{MAX_MESSAGE_BYTES, PeerContext};
use trogon_peer_nats::{PeerRpcClient, PeerRpcClientError};
use trogonai_proto::{google::rpc::Code, peers::v1alpha1 as peer};

const HEARTBEAT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_secs(1);
const TURN_TIMEOUT: Duration = Duration::from_secs(120);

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
    let busy = AtomicBool::new(false);
    let heartbeat = async {
        let mut heartbeat = interval(HEARTBEAT);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            heartbeat.tick().await;
            rpc.heartbeat(&peer::HeartbeatRequest {
                attachment_ref: attachment.clone().into(),
                availability: Some(
                    if busy.load(Ordering::Relaxed) {
                        peer::PeerAvailability::PEER_AVAILABILITY_BUSY
                    } else {
                        peer::PeerAvailability::PEER_AVAILABILITY_READY
                    }
                    .into(),
                ),
                ..Default::default()
            })
            .await
            .map_err(|_| anyhow!("managed lease lost"))?;
        }
    };
    let consume = async {
        let mut remaining = budget.get();
        loop {
            ticks.tick().await;
            let reply = rpc
                .prepare_batch(&peer::PrepareBatchRequest {
                    attachment_ref: attachment.clone().into(),
                    prompt_id: None,
                })
                .await
                .map_err(|_| anyhow!("managed preparation failed"))?;
            if reply.content_availability.and_then(|a| a.as_known())
                == Some(peer::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE)
            {
                continue;
            }
            let Some(batch) = reply.batch.as_option() else {
                ensure!(reply.messages.is_empty(), "missing peer batch");
                continue;
            };
            PeerContext::render(batch, &reply.messages)?;
            for message in &reply.messages {
                busy.store(true, Ordering::Relaxed);
                deliver(rpc, attachment, batch, message, &mut remaining, &mut prompt).await?;
                busy.store(false, Ordering::Relaxed);
            }
            rpc.acknowledge_batch(&peer::AcknowledgeBatchRequest {
                attachment_ref: attachment.clone().into(),
                batch_id: batch.batch_id.clone(),
            })
            .await
            .map_err(|_| anyhow!("peer acknowledgment unconfirmed"))?;
            if remaining == 0 {
                return Ok(());
            }
        }
    };
    tokio::select! {
        result = heartbeat => result,
        result = consume => result,
    }
}

async fn deliver(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    batch: &peer::PeerBatch,
    message: &peer::PreparedMessage,
    remaining: &mut u32,
    prompt: &mut impl AsyncFnMut(&str, &str) -> Result<String>,
) -> Result<()> {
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
                return Ok(());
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
    *remaining = remaining
        .checked_sub(1)
        .ok_or_else(|| anyhow!("managed turn budget exhausted"))?;
    let output = timeout(TURN_TIMEOUT, prompt(id, frame.as_str()))
        .await
        .map_err(|_| anyhow!("managed turn timed out"))?
        .map_err(|_| anyhow!("managed turn did not complete"))?;
    // Deliver responses to the originating Session without starting a reply loop.
    if metadata.reply_to_message_id.is_some() {
        return Ok(());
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
        })
        .await
        .map_err(|_| anyhow!("managed reply unconfirmed"))?;
    ensure!(
        confirmed.message.reply_to_message_id == metadata.message_id
            && confirmed.message.recipient_peer_id == metadata.sender_peer_id
            && confirmed.message.sender_peer_id == attachment.peer_id,
        "unexpected managed reply"
    );
    Ok(())
}
