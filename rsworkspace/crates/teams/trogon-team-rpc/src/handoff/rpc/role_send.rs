use super::{Code, Error, Host, ServiceFault, TrustedPeerOwner, fault, peer, service_fault};
use trogon_peer::{AttachmentRef, ConnectorId, IdempotencyKey, PeerId, PrivateRoleTarget, guard_live_attachment};

impl Host {
    pub(super) async fn send_by_role(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::SendRequest,
    ) -> Result<peer::SendResponse, ServiceFault> {
        let invalid = || service_fault(Code::INVALID_ARGUMENT, "invalid private assignment");
        if request.recipient_peer_id.is_some() || request.reply_to_message_id.is_some() {
            return Err(invalid());
        }
        let target = PrivateRoleTarget::try_from(request.private_role.as_option().ok_or_else(invalid)?.clone())
            .map_err(|_| invalid())?;
        let key =
            IdempotencyKey::new(request.idempotency_key.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?;
        if key.as_str().starts_with("managed-reply-") {
            return Err(invalid());
        }
        let reference = &request.attachment_ref;
        let attachment = AttachmentRef::new(
            PeerId::parse(reference.peer_id.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?,
            ConnectorId::new(reference.connector_id.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?,
            reference.generation.unwrap_or_default(),
        )
        .map_err(|_| invalid())?;

        // Serialize new selections with each other and with claims. Normal
        // sends, heartbeats and acknowledgments can proceed during the scan.
        let coordination = self.coordination.as_ref().ok_or_else(|| fault(Error::Denied))?;
        let _admission = coordination.admission.lock().await;
        let (sender, directory, _) = {
            let _gate = self.preparation.read().await;
            self.permit(owner).await?
        };
        let member = directory
            .target(sender.identity.peer_id().as_str())
            .ok_or_else(|| fault(Error::Denied))?;
        let state = member.history.state();
        guard_live_attachment(state, owner, &attachment, chrono::Utc::now()).map_err(|_| fault(Error::Denied))?;
        if let Some(accepted) = state
            .outbox
            .iter()
            .find(|entry| entry.idempotency_key.as_deref() == Some(key.as_str()))
        {
            // Never reselect on retry, even across a host restart or lease
            // replacement. Reauthorize the original route and delegate semantic
            // equality (including the private body) to the sender Decider.
            if accepted.private_role != request.private_role {
                return Err(service_fault(Code::ABORTED, "assignment key conflict"));
            }
            let recipient = PeerId::parse(accepted.message.recipient_peer_id.as_deref().unwrap_or_default())
                .map_err(|_| fault(Error::InvalidHistory))?;
            let _gate = self.preparation.read().await;
            let (current, _, application) = self.permit(owner).await?;
            if current != sender {
                return Err(fault(Error::Denied));
            }
            return application.send_to_role(owner, request, recipient).await;
        }

        let selected = self
            .select_private_recipient(&sender, &directory, &target)
            .await
            .map_err(|error| match error {
                // Only a fresh, authorized selection with no match may
                // invite another attempt. Do not disclose candidate details.
                Error::NotFound => service_fault(Code::NOT_FOUND, "no eligible worker"),
                other => fault(other),
            })?;
        let _gate = self.preparation.write().await;
        let (current, fresh, application) = self.permit(owner).await?;
        if current != sender {
            return Err(fault(Error::Denied));
        }
        selected.recheck(coordination, &fresh, &target).await.map_err(fault)?;
        application.send_to_role(owner, request, selected.id).await
    }
}
