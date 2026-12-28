use super::{Error, Host, PeerRpcOperation, ServiceFault, TrustedPeerOwner, fault, peer};

fn withheld() -> peer::PrepareBatchResponse {
    peer::PrepareBatchResponse {
        content_availability: Some(peer::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE.into()),
        ..Default::default()
    }
}

impl PeerRpcOperation<peer::PrepareBatchRequest> for Host {
    type Response = peer::PrepareBatchResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::PrepareBatchRequest,
    ) -> Result<Self::Response, ServiceFault> {
        let _gate = self.preparation.read().await;
        let (binding, directory, application) = self.permit(owner).await?;
        let member = directory
            .target(binding.identity.peer_id().as_str())
            .filter(|m| m.binding == binding)
            .ok_or_else(|| fault(Error::Denied))?;
        let reference = request.attachment_ref.as_option().ok_or_else(|| fault(Error::Denied))?;
        let attachment = trogon_peer::AttachmentRef::new(
            trogon_peer::PeerId::parse(reference.peer_id.as_deref().unwrap_or_default())
                .map_err(|_| fault(Error::Denied))?,
            trogon_peer::ConnectorId::new(reference.connector_id.as_deref().unwrap_or_default())
                .map_err(|_| fault(Error::Denied))?,
            reference.generation.unwrap_or_default(),
        )
        .map_err(|_| fault(Error::Denied))?;
        // A pause after intake must not create an undisplayable prepared batch.
        // Preserve FIFO until the operator resumes or cancellation is settled.
        let replay = member
            .history
            .state()
            .batches
            .iter()
            .any(|b| !b.acknowledged_at.is_set());
        if !replay {
            let now = chrono::Utc::now();
            for record in member
                .history
                .inbox()
                .filter(|r| !r.entry().disposition.is_set() && r.expires_at() > now)
                .take(1)
            {
                let sender = record
                    .metadata()
                    .sender_peer_id
                    .as_deref()
                    .and_then(|id| directory.target(id))
                    .ok_or_else(|| fault(Error::Denied))?;
                if sender.binding.collaboration != binding.collaboration {
                    return Err(fault(Error::Denied));
                }
                let control = self
                    .controls
                    .read(&self.project.value, &binding.team, record.message_id().as_str())
                    .await
                    .map_err(|_| fault(Error::Unavailable))?;
                if control.status != "active" {
                    trogon_peer::guard_live_attachment(member.history.state(), owner, &attachment, chrono::Utc::now())
                        .map_err(|_| fault(Error::Denied))?;
                    return Ok(withheld());
                }
            }
        }
        let reply = application.execute(owner, request).await?;
        if !reply.messages.is_empty() {
            // A cached presentation may have been prepared before revocation or a pause.
            let current = self.direct_directory(&binding).await.map_err(fault)?;
            let recipient = current
                .target(binding.identity.peer_id().as_str())
                .filter(|m| m.binding == binding)
                .ok_or_else(|| fault(Error::Denied))?;
            let state = recipient.history.state();
            trogon_peer::guard_live_attachment(state, owner, &attachment, chrono::Utc::now())
                .map_err(|_| fault(Error::Denied))?;
            if state.awaiting_human() {
                return Ok(withheld());
            }
            for message in &reply.messages {
                let sender = message
                    .metadata
                    .sender_peer_id
                    .as_deref()
                    .ok_or_else(|| fault(Error::InvalidHistory))?;
                let id = message
                    .metadata
                    .message_id
                    .as_deref()
                    .ok_or_else(|| fault(Error::InvalidHistory))?;
                if !current
                    .target(sender)
                    .is_some_and(|m| m.binding.collaboration == binding.collaboration)
                {
                    return Err(fault(Error::Denied));
                }
                self.active(&binding.team, id).await?;
            }
        }
        Ok(reply)
    }
}
