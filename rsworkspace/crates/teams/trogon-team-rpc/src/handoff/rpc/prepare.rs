use trogon_decider_runtime::CommandError;
use trogon_peer_service::PeerApplicationError;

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
        // Only a reservation can increase usage. Serialize it across recipient
        // streams before taking preparation, through the Decider append.
        let limits = self
            .coordination
            .as_ref()
            .filter(|c| c.handoff_limits && request.reserve_turn_for.is_some());
        let _admission = match limits {
            Some(c) => Some(c.admission.lock().await),
            None => None,
        };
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
        if let Some(id) = request.reserve_turn_for.as_deref() {
            let state = member.history.state();
            trogon_peer::guard_live_attachment(state, owner, &attachment, chrono::Utc::now())
                .map_err(|_| fault(Error::Denied))?;
            let sender = state
                .inbox
                .iter()
                .find(|entry| entry.message.message_id.as_deref() == Some(id))
                .and_then(|entry| entry.message.sender_peer_id.as_deref())
                .and_then(|peer| directory.target(peer))
                .ok_or_else(|| fault(Error::Denied))?;
            if sender.binding.collaboration != binding.collaboration || state.awaiting_human() {
                return Err(fault(Error::Denied));
            }
            let control = self.active(&binding.team, id).await?;
            if let Some(coordination) = limits {
                self.admit_handoff(coordination, &binding, id).await?;
            }
            // Reservation is a distinct write on the recipient stream. A lost
            // response may consume a slot, but cannot authorize a prompt.
            let service = application.application();
            let result = if self.require_turn_retry_approval {
                // The approval is an absolute attempt number. A competing
                // append or a lost receipt must never advance it implicitly.
                service
                    .reserve_turn_for_attempt(owner, request, control.approved_turn.unwrap_or(1))
                    .await
            } else {
                service.reserve_turn(owner, request).await
            };
            return result.map_err(|error| match error {
                PeerApplicationError::Message(CommandError::Decide(trogon_peer::MessageError::TurnLimit)) => {
                    super::service_fault(super::Code::RESOURCE_EXHAUSTED, "managed turn budget exhausted")
                }
                PeerApplicationError::Input | PeerApplicationError::Value(_) => {
                    super::service_fault(super::Code::INVALID_ARGUMENT, "invalid turn reservation")
                }
                PeerApplicationError::Denied(_)
                | PeerApplicationError::Scope
                | PeerApplicationError::Message(CommandError::Unauthorized(_) | CommandError::Decide(_)) => {
                    fault(Error::Denied)
                }
                _ => fault(Error::Unavailable),
            });
        }
        // A pause after intake must not create an undisplayable prepared batch.
        // Preserve FIFO until the operator resumes or cancellation is settled.
        let state = member.history.state();
        let replay = state.batches.iter().any(|b| state.batch_pending(b));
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

impl Host {
    async fn admit_handoff(
        &self,
        coordination: &super::super::coordination::Coordination,
        binding: &super::Binding,
        id: &str,
    ) -> Result<(), ServiceFault> {
        let policy = coordination
            .limit(&binding.team)
            .await
            .map_err(fault)?
            .ok_or_else(|| fault(Error::Denied))?;
        let maximum = policy.active_handoffs_per_agent.ok_or_else(|| fault(Error::Denied))?;
        // Include offline and route-hidden Sessions. Only this exact recipient
        // and message can reuse a slot, never another Session of the Agent.
        let directory = self.directory(Some(&binding.team)).await.map_err(fault)?;
        let member = directory
            .target(binding.identity.peer_id().as_str())
            .filter(|m| &m.binding == binding)
            .ok_or_else(|| fault(Error::Denied))?;
        let state = member.history.state();
        let retry = state.turn_attempts(id) > 0
            && state
                .batches
                .iter()
                .any(|b| state.batch_pending(b) && b.message_ids.as_slice() == [id]);
        let active = directory
            .active_handoffs(&binding.team, &binding.agent)
            .map_err(fault)?;
        if maximum == 0 || (!retry && active >= maximum) {
            return Err(super::service_fault(
                super::Code::RESOURCE_EXHAUSTED,
                "active handoff capacity reached",
            ));
        }
        if coordination.limit(&binding.team).await.map_err(fault)? != Some(policy) {
            return Err(fault(Error::Denied));
        }
        Ok(())
    }
}
