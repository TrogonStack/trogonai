use super::{
    Binding, Code, Error, Host, PeerRpcOperation, ServiceFault, TrustedPeerOwner, deferred, fault, peer, service_fault,
};
use trogon_peer_service::PeerApplicationError;
use trogon_team_nats::PendingRoleStatus;
use trogonai_proto::convert::timestamp_from_datetime;

impl Host {
    async fn queued_status(&self, sender: &Binding, id: &str) -> Result<peer::StatusResponse, ServiceFault> {
        let missing = || service_fault(Code::FAILED_PRECONDITION, "peer precondition failed");
        let coordination = self.coordination.as_ref().ok_or_else(missing)?;
        let view = coordination
            .pending
            .get(&deferred::queue_key(self, sender, id))
            .await
            .map_err(|_| fault(Error::Unavailable))?
            .ok_or_else(missing)?;
        if !deferred::matches_sender(&view.request, sender) {
            return Err(fault(Error::Denied));
        }
        // A deadline alone cannot rule out an in-flight send. Only a
        // persisted expiry proves that this request closed unassigned.
        let status = match view.status {
            PendingRoleStatus::Pending => peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED,
            PendingRoleStatus::Expired => peer::MessageStatus::MESSAGE_STATUS_EXPIRED,
            PendingRoleStatus::Accepted(_) => return Err(fault(Error::InvalidHistory)),
        };
        Ok(peer::StatusResponse {
            status: Some(status.into()),
            queued_until_ms: Some(view.request.expires_at_ms),
            observed_at: timestamp_from_datetime(&chrono::Utc::now()).into(),
            ..Default::default()
        })
    }
}

impl PeerRpcOperation<peer::StatusRequest> for Host {
    type Response = peer::StatusResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::StatusRequest,
    ) -> Result<Self::Response, ServiceFault> {
        let _gate = self.preparation.read().await;
        let (binding, directory, application) = self.permit(owner).await?;
        let Some(parent) = request
            .idempotency_key
            .as_deref()
            .and_then(|k| k.strip_prefix("managed-reply-"))
        else {
            let id = request.idempotency_key.clone().unwrap_or_default();
            return match application.status_if_accepted(owner, request).await? {
                Some(receipt) => Ok(receipt),
                None => self.queued_status(&binding, &id).await,
            };
        };
        // A missing reply is permission to start work only while the original
        // sender is still a member and its assignment has been prepared.
        let member = directory
            .target(binding.identity.peer_id().as_str())
            .filter(|member| member.binding == binding)
            .ok_or_else(|| fault(Error::Denied))?;
        let state = member.history.state();
        let entry = state
            .inbox
            .iter()
            .find(|entry| {
                entry.message.message_id.as_deref() == Some(parent)
                    && entry.message.reply_to_message_id.is_none()
                    && entry.disposition.batch_id.is_some()
            })
            .ok_or_else(|| fault(Error::Denied))?;
        let sender = entry
            .message
            .sender_peer_id
            .as_deref()
            .and_then(|id| directory.target(id))
            .ok_or_else(|| fault(Error::Denied))?;
        if sender.binding.collaboration != binding.collaboration {
            return Err(fault(Error::Denied));
        }
        self.active(&binding.team, parent).await?;
        let original = state
            .batches
            .iter()
            .find(|batch| batch.batch_id == entry.disposition.batch_id && batch.message_ids == [parent]);
        // Only a verified absence permits starting a turn. Keep the standard
        // Peer fault contract for ordinary status lookups.
        let mut response = application
            .application()
            .status(owner, request)
            .await
            .map_err(|e| match e {
                PeerApplicationError::Evidence(trogon_peer::MessageError::MessageNotFound) => {
                    service_fault(Code::NOT_FOUND, "managed reply has not been accepted")
                }
                PeerApplicationError::Denied(_) | PeerApplicationError::Scope => fault(Error::Denied),
                _ => fault(Error::Unavailable),
            })?;
        if let Some(batch) = original {
            response.request_batch = batch.clone().into();
        }
        Ok(response)
    }
}
