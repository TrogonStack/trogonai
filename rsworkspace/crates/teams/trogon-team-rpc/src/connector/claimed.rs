//! Run one assignment whose private request ID is the claim correlation.
//! The Peer reply is durable before its ID becomes Work evidence. A completed
//! claim can be replayed to recover the final acknowledgment without a turn.
use std::num::NonZeroU64;

use anyhow::{Result, anyhow, ensure};
use trogon_peer::MessageId;
use trogon_peer_nats::PeerRpcClient;
use trogonai_proto::{
    peers::v1alpha1 as peer,
    teams::{CompleteWorkRequest, GetWorkRequest, WorkView},
};

use super::{acknowledge, deliver, heartbeat, prepare};
use crate::{WorkRpcClient, constants::POLL};

/// The exact role claim selected by the worker. Never follow a replacement lease.
pub struct ClaimedAssignment {
    pub task: GetWorkRequest,
    pub revision: NonZeroU64,
    pub fencing_token: NonZeroU64,
}

impl ClaimedAssignment {
    fn verify(&self, work: &WorkView, now: u64) -> Result<MessageId> {
        ensure!(
            self.task.task_id.is_some()
                && work.task_id == self.task.task_id
                && crate::channel_client::held_by_acting_agent(work)
                && work.fencing_token == Some(self.fencing_token.get()),
            "wrong work claim"
        );
        let id = MessageId::new(
            work.correlation_id
                .as_deref()
                .ok_or_else(|| anyhow!("missing correlation"))?,
        )?;
        match work.status.as_deref() {
            Some("claimed") => ensure!(
                work.revision == Some(self.revision.get())
                    && work.claim_expires_at_ms.is_some_and(|deadline| deadline > now),
                "work claim stale or expired"
            ),
            Some("completed") => ensure!(
                work.revision.is_some()
                    && work.revision == self.revision.get().checked_add(1)
                    && work.result_correlation_id == work.correlation_id
                    && work.result_id == work.result_evidence_ref
                    && work.result_id.as_deref().is_some_and(|id| MessageId::new(id).is_ok()),
                "work result differs from the claim"
            ),
            _ => anyhow::bail!("inactive work claim"),
        }
        Ok(id)
    }

    async fn read(&self, work: &WorkRpcClient) -> Result<(WorkView, MessageId)> {
        let view = work
            .get_work(&self.task)
            .await
            .map_err(|_| anyhow!("cannot confirm work claim"))?
            .work
            .into_option()
            .ok_or_else(|| anyhow!("missing work claim"))?;
        let now = chrono::Utc::now().timestamp_millis().try_into()?;
        let id = self.verify(&view, now)?;
        Ok((view, id))
    }

    async fn complete(&self, work: &WorkRpcClient, request: &MessageId, reply: &MessageId) -> Result<()> {
        let result = work
            .complete_work(&CompleteWorkRequest {
                project_id: self.task.project_id.clone(),
                team_id: self.task.team_id.clone(),
                task_id: self.task.task_id.clone(),
                expected_revision: Some(self.revision.get()),
                fencing_token: Some(self.fencing_token.get()),
                result_id: Some(reply.as_str().into()),
                evidence_ref: Some(reply.as_str().into()),
                correlation_id: Some(request.as_str().into()),
            })
            .await
            .map_err(|_| anyhow!("work completion unconfirmed"))?;
        ensure!(
            result.work.status.as_deref() == Some("completed")
                && self.verify(&result.work, 0)? == *request
                && result.work.result_id.as_deref() == Some(reply.as_str()),
            "unexpected work result"
        );
        Ok(())
    }
}

/// Process a dedicated inbox with one private request. Other presentations
/// remain unacknowledged. Reuse the same claim after an uncertain outcome.
pub async fn run_claimed(
    rpc: &PeerRpcClient,
    attachment: &peer::AttachmentRef,
    work: &WorkRpcClient,
    claim: &ClaimedAssignment,
    mut prompt: impl AsyncFnMut(&str, &str) -> Result<String>,
) -> Result<()> {
    // A claimed Session is occupied even while it waits for the matching
    // private request or recovers the final receipt.
    let capability = peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER;
    // Busy and recovery omit role/budget so idle willingness does not linger.
    super::report_presence(rpc, attachment, capability, true, None).await?;
    let consume = async {
        loop {
            let (view, request) = claim.read(work).await?;
            if view.status.as_deref() == Some("completed") {
                let saved = rpc
                    .status(&peer::StatusRequest {
                        attachment_ref: attachment.clone().into(),
                        idempotency_key: Some(format!("managed-reply-{}", request.as_str())),
                    })
                    .await
                    .map_err(|_| anyhow!("cannot verify completed reply"))?;
                ensure!(
                    saved.message.sender_peer_id == attachment.peer_id
                        && saved.message.message_id == view.result_id
                        && saved.message.reply_to_message_id == view.correlation_id,
                    "work evidence is not the committed reply"
                );
                let original = saved
                    .request_batch
                    .as_option()
                    .filter(|batch| batch.message_ids == [request.as_str()] && batch.batch_id.is_some())
                    .ok_or_else(|| anyhow!("missing original assignment receipt"))?;
                if !original.acknowledged_at.is_set() {
                    acknowledge(rpc, attachment, original).await?;
                }
                return Ok(());
            }
            let Some(prepared) = prepare(rpc, attachment, Some(&request)).await? else {
                tokio::time::sleep(POLL).await;
                continue;
            };
            let Some(batch) = prepared.batch.as_option() else {
                tokio::time::sleep(POLL).await;
                continue;
            };
            let [message] = prepared.messages.as_slice() else {
                anyhow::bail!("claimed assignment requires a dedicated inbox");
            };
            if message.metadata.message_id != view.correlation_id || message.metadata.reply_to_message_id.is_some() {
                anyhow::bail!("different assignment at head of inbox");
            }
            ensure!(
                message.metadata.recipient_peer_id == attachment.peer_id,
                "wrong managed recipient"
            );
            let mut guarded = async |id: &str, frame: &str| {
                let response = prompt(id, frame).await?;
                let (current, _) = claim.read(work).await?;
                ensure!(current == view, "work changed during turn");
                Ok(response)
            };
            let mut remaining = 1;
            let reply = match deliver(rpc, attachment, batch, message, &mut remaining, &mut guarded).await {
                Err(error) if error.is::<super::HandoffCapacityError>() => {
                    // Re-read the claim before retrying. It may expire or be cancelled while waiting.
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                result => result?.ok_or_else(|| anyhow!("missing reply evidence"))?,
            };
            claim.complete(work, &request, &reply).await?;
            return acknowledge(rpc, attachment, batch).await;
        }
    };
    tokio::select! {
        result = heartbeat(rpc, attachment, capability, || true, None) => result,
        result = consume => result,
    }
}

#[cfg(test)]
mod tests;
