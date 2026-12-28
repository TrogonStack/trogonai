use super::{Code, Error, Host, ServiceFault, TrustedPeerOwner, fault, peer, service_fault};
use trogon_peer::{AttachmentRef, ConnectorId, IdempotencyKey, PeerId, PrivateRoleTarget, guard_live_attachment};

impl Host {
    pub(super) async fn send_by_role(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::SendRequest,
    ) -> Result<peer::SendResponse, ServiceFault> {
        let invalid = || service_fault(Code::INVALID_ARGUMENT, "invalid private assignment");
        if request
            .queue_for_seconds
            .is_some_and(|seconds| !(1..=300).contains(&seconds))
            || request.recipient_peer_id.is_some()
            || request.reply_to_message_id.is_some()
        {
            return Err(invalid());
        }
        let target = PrivateRoleTarget::try_from(request.private_role.as_option().ok_or_else(invalid)?.clone())
            .map_err(|_| invalid())?;
        let key =
            IdempotencyKey::new(request.idempotency_key.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?;
        if key.as_str().starts_with("managed-reply-")
            || (key.as_str().starts_with(super::super::constants::REVIEW_PREFIX) && request.queue_for_seconds.is_some())
        {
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
        let author = directory.review_author(&sender, key.as_str())?;
        let queue_key = super::deferred::queue_key(self, &sender, key.as_str());
        let queued = coordination
            .pending
            .get(&queue_key)
            .await
            .map_err(|_| fault(Error::Unavailable))?;
        if let Some(view) = &queued
            && (view.request.expires_at_ms.checked_sub(view.request.created_at_ms)
                != request.queue_for_seconds.map(|s| u64::from(s) * 1000)
                || !super::deferred::matches_sender(&view.request, &sender))
        {
            return Err(service_fault(Code::ABORTED, "assignment key conflict"));
        }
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
            let (current, fresh, application) = self.permit(owner).await?;
            if current != sender {
                return Err(fault(Error::Denied));
            }
            fresh.check_reviewer(&sender, key.as_str(), author, recipient.as_str())?;
            return application.send_to_role(owner, request, recipient).await;
        }

        // Existing pending and accepted keys already occupy their own slot.
        let policy = if queued.is_none() {
            coordination.limit(&sender.team).await.map_err(fault)?
        } else {
            None
        };
        if let Some(limit) = &policy {
            self.check_delegations(&sender, limit.delegations_per_agent).await?;
        }
        let selected = if queued.is_some() {
            None
        } else {
            match self
                .select_private_recipient(&sender, &directory, &target, author)
                .await
            {
                Ok(selection) => Some(selection),
                Err(Error::NotFound) if request.queue_for_seconds.is_some() => None,
                Err(Error::NotFound) => return Err(service_fault(Code::NOT_FOUND, "no eligible worker")),
                Err(other) => return Err(fault(other)),
            }
        };
        let _gate = self.preparation.write().await;
        let (current, fresh, application) = self.permit(owner).await?;
        if current != sender {
            return Err(fault(Error::Denied));
        }
        if policy.is_some() && coordination.limit(&sender.team).await.map_err(fault)? != policy {
            return Err(fault(Error::Denied));
        }
        let Some(selected) = selected else {
            let member = fresh
                .target(&queue_key.sender_peer_id)
                .ok_or_else(|| fault(Error::Denied))?;
            let state = member.history.state();
            guard_live_attachment(state, owner, &attachment, chrono::Utc::now()).map_err(|_| fault(Error::Denied))?;
            if state
                .outbox
                .iter()
                .any(|entry| entry.idempotency_key.as_deref() == Some(key.as_str()))
            {
                return Err(service_fault(Code::ABORTED, "assignment key conflict"));
            }
            return self
                .defer_role(&sender, &application, &queue_key, &request, &target, queued)
                .await;
        };
        fresh.check_reviewer(&sender, key.as_str(), author, selected.id.as_str())?;
        selected.recheck(coordination, &fresh, &target).await.map_err(fault)?;
        application.send_to_role(owner, request, selected.id).await
    }
}
