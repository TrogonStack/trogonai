use trogon_decider_runtime::CommandId;
use trogon_peer::{AttachmentRef, ConnectorId, PeerId, TrustedPeerOwner, guard_live_attachment};
use trogon_team::input::{
    AgentId, AttachmentId, CallerId, InputScope, InputStreamId, ManagedSessionId, PeerMessageId, RequestId,
};
use trogon_team_service::TeamServiceError as Error;

use super::super::Host;
use trogonai_proto::peers::v1alpha1::AttachmentStatus;

pub(in crate::handoff) struct Proof(AttachmentRef);

pub(in crate::handoff) struct Reservation {
    pub(in crate::handoff) stream: InputStreamId,
    pub(in crate::handoff) attachment: AttachmentRef,
    pub(in crate::handoff) attempt: u64,
}

impl Proof {
    pub(in crate::handoff) fn new(
        peer: Option<String>,
        connector: Option<String>,
        generation: Option<u64>,
    ) -> Result<Self, Error> {
        let peer = PeerId::parse(peer.as_deref().ok_or(Error::InvalidInput)?).map_err(|_| Error::InvalidInput)?;
        let connector = ConnectorId::new(connector.ok_or(Error::InvalidInput)?).map_err(|_| Error::InvalidInput)?;
        AttachmentRef::new(peer, connector, generation.ok_or(Error::InvalidInput)?)
            .map(Self)
            .map_err(|_| Error::InvalidInput)
    }
}

#[derive(Clone, Copy)]
enum AttachmentGate<'a> {
    Live(&'a Proof),
    Lost(&'a Proof),
}

impl Host {
    // Both actor paths require the same current, prepared operation. A heartbeat
    // condition, an old reservation or a delivery approval cannot establish it.
    pub(super) async fn live_input(
        &self,
        team: &str,
        id: &str,
        worker: Option<(&TrustedPeerOwner, &Proof)>,
    ) -> Result<InputStreamId, Error> {
        Ok(self.live_reservation(team, id, worker).await?.stream)
    }

    pub(in crate::handoff) async fn live_reservation(
        &self,
        team: &str,
        id: &str,
        worker: Option<(&TrustedPeerOwner, &Proof)>,
    ) -> Result<Reservation, Error> {
        self.open_review_stream(
            team,
            id,
            worker.map(|(owner, proof)| (owner, AttachmentGate::Live(proof))),
        )
        .await
    }

    /// Resolve a signed-review stream after the exact attachment has detached.
    ///
    /// Generic denial of live access is not authority. Callers must already have
    /// an authenticated Detach success for `lost` and hold the preparation write
    /// lock through withdrawal.
    pub(super) async fn detached_input(
        &self,
        team: &str,
        id: &str,
        owner: &TrustedPeerOwner,
        lost: &Proof,
    ) -> Result<InputStreamId, Error> {
        self.open_review_stream(team, id, Some((owner, AttachmentGate::Lost(lost))))
            .await
            .map(|reservation| reservation.stream)
    }

    async fn open_review_stream(
        &self,
        team: &str,
        id: &str,
        worker: Option<(&TrustedPeerOwner, AttachmentGate<'_>)>,
    ) -> Result<Reservation, Error> {
        let directory = self.directory(Some(team)).await?;
        let (sender, recipient) = directory.participants(id)?;
        let owner = recipient.binding.identity.owner();
        if worker.is_some_and(|(caller, _)| caller != owner)
            || !self.direct_allowed(&sender.binding, &recipient.binding).await?
        {
            return Err(Error::Denied);
        }
        let state = recipient.history.state();
        let original = sender
            .history
            .state()
            .outbox
            .iter()
            .find(|entry| entry.message.message_id.as_deref() == Some(id))
            .ok_or(Error::Denied)?;
        if state.awaiting_human()
            || original.private_role.is_set()
            || original.message.reply_to_message_id.is_some()
            || !state.inbox.iter().any(|entry| entry.message == original.message)
        {
            return Err(Error::Denied);
        }
        let pending = state
            .batches
            .iter()
            .find(|b| state.batch_pending(b) && b.message_ids == [id])
            .ok_or(Error::Denied)?;
        let turn = state
            .turn_reservations
            .iter()
            .rev()
            .find(|r| r.message_id.as_deref() == Some(id))
            .ok_or(Error::Denied)?;
        if turn.batch_id != pending.batch_id
            || turn.attachment_ref != state.attachment.attachment_ref
            || state
                .outbox
                .iter()
                .any(|entry| entry.message.reply_to_message_id.as_deref() == Some(id))
        {
            return Err(Error::Denied);
        }
        let reference = turn.attachment_ref.as_option().ok_or(Error::Denied)?;
        let proof = Proof::new(
            reference.peer_id.clone(),
            reference.connector_id.clone(),
            reference.generation,
        )?;
        if let Some((_, AttachmentGate::Live(provided) | AttachmentGate::Lost(provided))) = worker
            && provided.0 != proof.0
        {
            return Err(Error::Denied);
        }
        let session = self.access.resolve(owner.caller().as_str()).await?;
        if session.agent_id != recipient.binding.agent
            || session.team_id != team
            || session.agent_revision != recipient.binding.revision
        {
            return Err(Error::Denied);
        }
        let control = self
            .controls
            .read(&self.project.value, team, id)
            .await
            .map_err(|_| Error::Unavailable)?;
        if control.status != "active" {
            return Err(Error::Denied);
        }
        if matches!(worker, Some((_, AttachmentGate::Lost(_)))) {
            // The current attachment must match both the reservation and the
            // authenticated Detach request. Lease expiry is insufficient.
            if state.attachment.status.and_then(|s| s.as_known()) != Some(AttachmentStatus::ATTACHMENT_STATUS_DETACHED)
            {
                return Err(Error::Denied);
            }
        } else {
            guard_live_attachment(state, owner, &proof.0, chrono::Utc::now()).map_err(|_| Error::Denied)?;
        }
        let attempt = turn.attempt.ok_or(Error::InvalidHistory)?;
        let pin = format!(
            "{}.{}.{}",
            hex::encode(proof.0.connector_id().as_str()),
            proof.0.generation(),
            attempt
        );
        let request_id = CommandId::derive(
            &uuid::Uuid::NAMESPACE_OID,
            format!("team-review-focus/{id}/{pin}").as_bytes(),
        )
        .as_uuid()
        .simple()
        .to_string();
        // Keep one subject per reservation. If either participant changes
        // Agent revision, the retained scope must no longer match on replay.
        let pin = format!(
            "{pin}.{}.{}.{}",
            hex::encode(&sender.binding.agent),
            sender.binding.revision,
            session.agent_revision
        );
        let invalid = |_| Error::InvalidHistory;
        let stream = InputStreamId::try_from(InputScope {
            tenant_id: session.tenant_id,
            project_id: session.project_id,
            team_id: session.team_id,
            agent_id: AgentId::new(session.agent_id).map_err(invalid)?,
            managed_session_id: ManagedSessionId::new(session.session_id).map_err(invalid)?,
            caller_id: CallerId::new(session.caller_id).map_err(invalid)?,
            attachment_id: AttachmentId::new(pin).map_err(invalid)?,
            peer_message_id: PeerMessageId::new(id).map_err(invalid)?,
            request_id: RequestId::new(request_id).map_err(invalid)?,
        })
        .map_err(invalid)?;
        Ok(Reservation {
            stream,
            attachment: proof.0,
            attempt: u64::from(attempt),
        })
    }
}
