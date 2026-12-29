//! Recover acknowledgment of a previously prepared managed reply.
//!
//! Reattach using the status of an existing send or the original owner's
//! receipt. Never send a message, reserve a turn or invoke ACP during recovery.

#[cfg(test)]
mod tests;

use std::num::NonZeroU32;

use trogon_peer::MessageId;
use trogon_peer_context::PeerContext;
use trogon_peer_nats::PeerRpcClient;
use trogonai_proto::peers::v1alpha1 as peer;

use super::direct::Sender;
use super::{TrustedPeerRun, TrustedPeerRunError, enroll_and_run};
use crate::acp_turn::frame_prompt;
use crate::connector::{ExpectedReply, acknowledge, heartbeat, hold_sender_binding, prepare, report_presence};

/// Confirm-only reattachment after a sender worker exits between sealed
/// completion and reply acknowledgment.
///
/// Resolve the original direct assignment by its stable key using Status.
/// Require its pending reply ID and confirm the sealed Session frame before
/// acknowledgment. Missing history cannot create a new assignment.
pub async fn recover_enrolled_sender_once(
    rpc: &PeerRpcClient,
    mut run: TrustedPeerRun,
    confirm: impl AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
) -> Result<(), TrustedPeerRunError> {
    let request = take_sender_for_recovery(&mut run)?;
    enroll_and_run(rpc, &run, async |attachment| {
        let (expected, reply) = request.recovery_pin(rpc, &attachment).await?;
        require_plain_recovery(&run, &expected)?;
        recover_attached(rpc, &run, &attachment, &expected, Some(&reply), confirm).await
    })
    .await
}

/// Enroll and acknowledge the exact prepared reply pinned by `expected`.
///
/// `confirm` receives the framed PeerContext once. Acknowledgment runs only
/// after that callback succeeds. When the reviewer is still on the roster,
/// the sender binding is held until they leave so they can observe the ACK.
pub(super) async fn recover_enrolled_reply(
    rpc: &PeerRpcClient,
    run: TrustedPeerRun,
    expected: ExpectedReply,
    confirm: impl AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
) -> Result<(), TrustedPeerRunError> {
    require_plain_recovery(&run, &expected)?;
    enroll_and_run(rpc, &run, async |attachment| {
        recover_attached(rpc, &run, &attachment, &expected, None, confirm).await
    })
    .await
}

fn take_sender_for_recovery(run: &mut TrustedPeerRun) -> Result<super::DirectAssignment, TrustedPeerRunError> {
    run.check_one_shot()?;
    if run.review.is_some() || run.assignment.is_some() {
        return Err(TrustedPeerRunError::Assignment);
    }
    let sender = run.sender.take().ok_or(TrustedPeerRunError::Assignment)?;
    if sender.reviewer() == run.identity.peer_id() {
        return Err(TrustedPeerRunError::Assignment);
    }
    let Sender::Direct(request) = sender else {
        return Err(TrustedPeerRunError::Assignment);
    };
    Ok(request)
}

fn require_plain_recovery(run: &TrustedPeerRun, expected: &ExpectedReply) -> Result<(), TrustedPeerRunError> {
    if run.max_turns != NonZeroU32::MIN || run.review.is_some() || run.sender.is_some() || run.assignment.is_some() {
        return Err(TrustedPeerRunError::Assignment);
    }
    if &expected.reviewer == run.identity.peer_id() {
        return Err(TrustedPeerRunError::Assignment);
    }
    Ok(())
}

async fn recover_attached(
    rpc: &PeerRpcClient,
    run: &TrustedPeerRun,
    attachment: &peer::AttachmentRef,
    expected: &ExpectedReply,
    reply: Option<&MessageId>,
    confirm: impl AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
) -> Result<(), TrustedPeerRunError> {
    let capability = peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE;
    report_presence(rpc, attachment, capability, true, None)
        .await
        .map_err(|_| TrustedPeerRunError::Run)?;
    let recover = async {
        let prepared = prepare(rpc, attachment, None)
            .await
            .map_err(|_| TrustedPeerRunError::Run)?
            .ok_or(TrustedPeerRunError::Run)?;
        let (batch, frame) = recovery_frame(run, expected, attachment, &prepared, reply)?;
        confirm_then_ack(frame, confirm, async || {
            acknowledge(rpc, attachment, batch)
                .await
                .map_err(|_| TrustedPeerRunError::Run)
        })
        .await
    };
    tokio::select! {
        result = heartbeat(rpc, attachment, capability, || true, None) => {
            result.map_err(|_| TrustedPeerRunError::Run)
        }
        result = recover => result,
    }?;
    // The reviewer may already be gone. Hold only while they still need the ACK.
    hold_sender_binding(rpc, attachment, &expected.reviewer)
        .await
        .map_err(|_| TrustedPeerRunError::ReviewerShutdown)
}

/// Accept the current prepared singleton and build the exact confirmation frame.
/// Returns the batch that may be acknowledged only after confirmation succeeds.
fn recovery_frame<'a>(
    run: &TrustedPeerRun,
    expected: &ExpectedReply,
    attachment: &peer::AttachmentRef,
    prepared: &'a peer::PrepareBatchResponse,
    reply: Option<&MessageId>,
) -> Result<(&'a peer::PeerBatch, String), TrustedPeerRunError> {
    let (batch, message) = expected
        .accept_prepared(attachment, prepared)
        .map_err(|_| TrustedPeerRunError::Run)?;
    if message.metadata.collaboration_ref.as_deref() != Some(run.collaboration.as_str()) {
        return Err(TrustedPeerRunError::Run);
    }
    let id = message.metadata.message_id.as_deref().ok_or(TrustedPeerRunError::Run)?;
    if reply.is_some_and(|pin| pin.as_str() != id) {
        return Err(TrustedPeerRunError::Run);
    }
    let single = peer::PeerBatch {
        message_ids: vec![id.to_owned()],
        ..batch.clone()
    };
    let rendered = PeerContext::render(&single, std::slice::from_ref(message)).map_err(|_| TrustedPeerRunError::Run)?;
    Ok((batch, frame_prompt(rendered.as_str())))
}

async fn confirm_then_ack(
    frame: String,
    confirm: impl AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
    ack: impl AsyncFnOnce() -> Result<(), TrustedPeerRunError>,
) -> Result<(), TrustedPeerRunError> {
    confirm(frame).await?;
    ack().await
}
