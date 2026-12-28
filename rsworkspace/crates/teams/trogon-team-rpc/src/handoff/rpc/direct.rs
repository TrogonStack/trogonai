//! Per-sender-Agent outstanding ordinary direct-message accounting.
//!
//! When `coordination.direct_limits` is enabled, brand-new named-recipient
//! sends take claim admission before shared preparation and refuse at the
//! Team policy ceiling. The count covers unsettled non-role outbox rows across
//! currently authorized Team Sessions (including offline and route-hidden
//! peers). Exact `managed-reply-{parent}` keys paired to that parent do not
//! consume the ceiling; noncanonical reply keys do. Exact sender outbox key
//! retries skip policy and go to the Decider.
use trogon_peer::{AttachmentRef, ConnectorId, PeerId, guard_live_attachment};

use super::super::{
    coordination::Coordination,
    directory::{Binding, Directory},
};
use super::{Code, Error, Host, ServiceFault, TrustedPeerOwner, fault, peer, service_fault};

impl Host {
    // The caller holds admission and shared preparation. Parent checks
    // have already run, so only an exact managed reply may skip the cap.
    pub(super) async fn admit_direct(
        &self,
        coordination: &Coordination,
        owner: &TrustedPeerOwner,
        request: &peer::SendRequest,
        binding: &Binding,
        directory: &Directory,
    ) -> Result<(), ServiceFault> {
        let member = directory
            .target(binding.identity.peer_id().as_str())
            .filter(|member| &member.binding == binding)
            .ok_or_else(|| fault(Error::Denied))?;
        let key = request.idempotency_key.as_deref();
        let retry = key.is_some_and(|key| {
            member
                .history
                .state()
                .outbox
                .iter()
                .any(|entry| entry.idempotency_key.as_deref() == Some(key))
        });
        let safe_reply = key.is_some_and(|key| key.starts_with("managed-reply-"));
        if retry || safe_reply {
            return Ok(());
        }
        let reference = request.attachment_ref.as_option().ok_or_else(|| fault(Error::Denied))?;
        let attachment = AttachmentRef::new(
            PeerId::parse(reference.peer_id.as_deref().unwrap_or_default()).map_err(|_| fault(Error::Denied))?,
            ConnectorId::new(reference.connector_id.as_deref().unwrap_or_default())
                .map_err(|_| fault(Error::Denied))?,
            reference.generation.unwrap_or_default(),
        )
        .map_err(|_| fault(Error::Denied))?;
        // Live attachment before any quota disclosure.
        guard_live_attachment(member.history.state(), owner, &attachment, chrono::Utc::now())
            .map_err(|_| fault(Error::Denied))?;
        let policy = coordination
            .limit(&binding.team)
            .await
            .map_err(fault)?
            .ok_or_else(|| fault(Error::Denied))?;
        let maximum = policy.direct_messages_per_agent.ok_or_else(|| fault(Error::Denied))?;
        self.check_direct_messages(binding, maximum).await?;
        if coordination.limit(&binding.team).await.map_err(fault)? != Some(policy) {
            return Err(fault(Error::Denied));
        }
        Ok(())
    }

    /// Reject a brand-new ordinary direct send when this Agent already holds
    /// `maximum` unsettled non-role outbox rows across authorized Team Sessions.
    ///
    /// The caller must hold `coordination.admission`. Canonical managed replies
    /// are excluded; noncanonical reply keys count.
    async fn check_direct_messages(&self, sender: &Binding, maximum: u64) -> Result<(), ServiceFault> {
        let directory = self.directory(Some(&sender.team)).await.map_err(fault)?;
        let current = directory
            .target(sender.identity.peer_id().as_str())
            .ok_or_else(|| fault(Error::Denied))?;
        if &current.binding != sender {
            return Err(fault(Error::Denied));
        }

        let unsettled = directory
            .outstanding_direct_messages(&sender.team, &sender.agent)
            .map_err(fault)?;
        if unsettled >= maximum {
            return Err(service_fault(
                Code::RESOURCE_EXHAUSTED,
                "direct message capacity reached",
            ));
        }
        Ok(())
    }
}
