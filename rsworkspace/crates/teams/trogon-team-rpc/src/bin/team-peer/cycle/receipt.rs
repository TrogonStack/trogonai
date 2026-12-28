use super::{PeerContext, PeerId, Result, anyhow, ensure, peer, unconfirmed};
use peer::{MessageStatus as Delivery, PrivateWorkStatus as Work};
use trogon_peer::MessageId;

pub(super) struct Step<'a> {
    pub key: &'a str,
    pub expected_id: Option<&'a str>,
    pub implementer: &'a str,
    pub review: bool,
}

pub(super) struct Reply {
    pub request: String,
    pub id: String,
    pub acknowledged: bool,
    pub presentation: Option<(peer::PeerBatch, peer::PreparedMessage)>,
}

impl Step<'_> {
    /// The sender may advance only on a managed reply for its own original
    /// message. For the review the host also verifies the exact Work result.
    pub fn progress(&self, attachment: &peer::AttachmentRef, receipt: &peer::StatusResponse) -> Result<Option<Reply>> {
        let message = receipt.message.as_option().ok_or_else(unconfirmed)?;
        let request = MessageId::new(message.message_id.as_deref().ok_or_else(unconfirmed)?)?;
        let recipient = PeerId::parse(message.recipient_peer_id.as_deref().ok_or_else(unconfirmed)?)?;
        ensure!(
            message.sender_peer_id == attachment.peer_id
                && message.recipient_peer_id != attachment.peer_id
                && message.reply_to_message_id.is_none()
                && receipt.queued_until_ms.is_none()
                && !receipt.request_batch.is_set()
                && self.expected_id.is_none_or(|id| id == request.as_str())
                && (recipient.as_str() != self.implementer) == self.review,
            "unexpected review route"
        );
        let delivered = match receipt.status.and_then(|s| s.as_known()) {
            Some(Delivery::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED) => true,
            Some(
                Delivery::MESSAGE_STATUS_ACCEPTED
                | Delivery::MESSAGE_STATUS_INTAKE_RECORDED
                | Delivery::MESSAGE_STATUS_BATCH_PREPARED,
            ) => false,
            _ => return Err(anyhow!("review delivery unavailable")),
        };
        if self.review {
            match receipt.work_status.map(|s| s.as_known()) {
                Some(Some(Work::PRIVATE_WORK_STATUS_COMPLETED)) => {}
                None
                | Some(Some(
                    Work::PRIVATE_WORK_STATUS_OFFERED
                    | Work::PRIVATE_WORK_STATUS_CLAIMED
                    | Work::PRIVATE_WORK_STATUS_LEASE_EXPIRED,
                )) => return Ok(None),
                _ => return Err(anyhow!("private review work unavailable")),
            }
        } else {
            ensure!(receipt.work_status.is_none(), "unexpected role work");
        }
        if !delivered {
            return Ok(None);
        }
        let Some(id) = receipt.managed_reply_id.as_deref() else {
            ensure!(receipt.managed_reply_acknowledged.is_none(), "incomplete reply receipt");
            return Ok(None);
        };
        let id = MessageId::new(id)?;
        Ok(Some(Reply {
            request: request.as_str().to_owned(),
            id: id.as_str().to_owned(),
            acknowledged: receipt.managed_reply_acknowledged.ok_or_else(unconfirmed)?,
            presentation: None,
        }))
    }
}

impl Reply {
    pub fn prepare(
        mut self,
        request: &peer::MessageMetadata,
        response: peer::PrepareBatchResponse,
    ) -> Result<Option<Self>> {
        if response.content_availability.and_then(|a| a.as_known())
            == Some(peer::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE)
        {
            return Ok(None);
        }
        let batch = response.batch.into_option().ok_or_else(unconfirmed)?;
        let [message] = response.messages.as_slice() else {
            return Err(anyhow!("review requires a dedicated inbox"));
        };
        let reply = &message.metadata;
        ensure!(
            batch.message_ids == [self.id.as_str()]
                && batch.batch_id.is_some()
                && !batch.acknowledged_at.is_set()
                && reply.message_id.as_deref() == Some(self.id.as_str())
                && reply.reply_to_message_id.as_deref() == Some(self.request.as_str())
                && reply.sender_peer_id == request.recipient_peer_id
                && reply.recipient_peer_id == request.sender_peer_id
                && reply.collaboration_ref == request.collaboration_ref,
            "unexpected review reply"
        );
        PeerContext::render(&batch, &response.messages)?;
        self.presentation = Some((batch, message.clone()));
        Ok(Some(self))
    }
}

#[cfg(test)]
mod tests;
