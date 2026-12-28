//! Standing authority applies only to new, role-addressed private requests.
//! The sender outbox drives recovery. Complete this step before settling
//! delivery so a crash cannot lose an authorized offer.
mod closure;

use super::super::directory::Member;
use super::{Host, now_ms, work};
use trogon_decider_runtime::{CommandId, Headers, PrincipalKind};
use trogon_peer::PrivateRoleTarget;
use trogon_team::{
    Budget, CallerId, CapabilityId, CorrelationId, EvidenceRef, OfferId, OfferWork, PrivateRecipient,
    PrivateWorkFailure, RoleId, WorkPhase,
};
use trogon_team_nats::{PrivateOfferPolicies, PrivateOfferPolicy, PrivateOfferScope};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::{
    convert::datetime_from_timestamp,
    peers::v1alpha1::{OutboxEntry, PrivateWorkStatus},
};

pub(crate) fn automatic_task_id(id: &str) -> String {
    let key = format!("team-private-offer/{id}");
    CommandId::derive(&uuid::Uuid::NAMESPACE_OID, key.as_bytes())
        .as_uuid()
        .simple()
        .to_string()
}

pub(in crate::handoff) struct AutomaticTask {
    pub(in crate::handoff) id: String,
    pub(in crate::handoff) status: PrivateWorkStatus,
    pub(in crate::handoff) reply_evidence: Option<String>,
}

impl Host {
    pub(crate) async fn with_private_offers(mut self, js: &async_nats::jetstream::Context) -> anyhow::Result<Self> {
        let owner = self.coordination.as_mut().ok_or(Error::InvalidInput)?;
        owner.private_offers = Some(PrivateOfferPolicies::open(js).await?);
        Ok(self)
    }

    async fn verified_work(&self, recipient: &Member, id: &str) -> Result<Option<trogon_team_nats::WorkView>, Error> {
        let Some(owner) = &self.coordination else {
            return Ok(None);
        };
        let task = automatic_task_id(id);
        let stream = work::stream(
            self.tenant.as_str(),
            &self.project.value,
            &recipient.binding.team,
            &task,
        )?;
        let view = owner.tasks.automatic_work(&stream, id).await.map_err(work::rejected)?;
        Ok(view.filter(|view| {
            view.snapshot.private_recipient.as_ref().is_some_and(|pin| {
                pin.caller().as_str() == recipient.binding.agent
                    && pin.peer_id() == recipient.id().as_str()
                    && pin.agent_revision() == recipient.binding.revision
            })
        }))
    }

    pub(in crate::handoff) async fn automatic_task(
        &self,
        recipient: &Member,
        id: &str,
    ) -> Result<Option<AutomaticTask>, Error> {
        let Some(view) = self.verified_work(recipient, id).await? else {
            return Ok(None);
        };
        let task = view.stream.scope().task_id.as_str().to_owned();
        let status = match view.phase() {
            WorkPhase::Offered { .. } => PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED,
            WorkPhase::Claimed { expires_at, .. } if expires_at.get() <= now_ms()? => {
                PrivateWorkStatus::PRIVATE_WORK_STATUS_LEASE_EXPIRED
            }
            WorkPhase::Claimed { .. } => PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED,
            WorkPhase::Completed { correlation, .. } if correlation.as_str() == id => {
                PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED
            }
            WorkPhase::Cancelled { failure, .. } => match failure {
                Some(PrivateWorkFailure::RetriesExhausted) => PrivateWorkStatus::PRIVATE_WORK_STATUS_RETRIES_EXHAUSTED,
                Some(PrivateWorkFailure::DeliveryFailed) => PrivateWorkStatus::PRIVATE_WORK_STATUS_DELIVERY_FAILED,
                None => PrivateWorkStatus::PRIVATE_WORK_STATUS_CANCELLED,
            },
            WorkPhase::Missing | WorkPhase::Completed { .. } => return Err(Error::InvalidHistory),
        };
        let reply_evidence = match view.phase() {
            WorkPhase::Completed {
                result_id, evidence, ..
            } if result_id.as_str() == evidence.as_str() => Some(result_id.as_str().to_owned()),
            _ => None,
        };
        Ok(Some(AutomaticTask {
            id: task,
            status,
            reply_evidence,
        }))
    }

    pub(in crate::handoff) fn automatic_offers(&self) -> bool {
        self.coordination.as_ref().is_some_and(|c| c.private_offers.is_some())
    }

    // The scheduler holds admission and preparation and checked controls.
    pub(in crate::handoff) async fn offer_by_policy(
        &self,
        sender: &Member,
        recipient: &Member,
        entry: &OutboxEntry,
    ) -> Result<(), Error> {
        let Some(terms) = entry.private_role.as_option() else {
            return Ok(());
        };
        let Some(owner) = &self.coordination else { return Ok(()) };
        let Some(policies) = &owner.private_offers else {
            return Ok(());
        };
        let message = entry.message.as_option().ok_or(Error::InvalidHistory)?;
        let id = message.message_id.as_deref().ok_or(Error::InvalidHistory)?;
        if message.reply_to_message_id.is_some()
            || message.sender_peer_id.as_deref() != Some(sender.id().as_str())
            || message.recipient_peer_id.as_deref() != Some(recipient.id().as_str())
            || sender.binding.agent == recipient.binding.agent
        {
            return Err(Error::InvalidHistory);
        }
        let terms = PrivateRoleTarget::try_from(terms.clone()).map_err(|_| Error::InvalidHistory)?;
        let scope = PrivateOfferScope {
            tenant_id: self.tenant.as_str().to_owned(),
            project_id: self.project.value.clone(),
            team_id: sender.binding.team.clone(),
            sender_agent_id: sender.binding.agent.clone(),
            recipient_agent_id: recipient.binding.agent.clone(),
            role_id: terms.role_id().to_owned(),
        };
        let accepted = datetime_from_timestamp(message.accepted_at.as_option().ok_or(Error::InvalidHistory)?)
            .map_err(|_| Error::InvalidHistory)?;
        let accepted_ms = u64::try_from(accepted.timestamp_millis()).map_err(|_| Error::InvalidHistory)?;
        let Some((revision, policy)) = policies.for_request(&scope, accepted.into()).await? else {
            return Ok(());
        };
        if !covers(
            &policy,
            &terms,
            sender.binding.revision,
            recipient.binding.revision,
            accepted_ms,
            now_ms()?,
        ) {
            return Ok(());
        }
        if work::has_offer(&owner.tasks, &scope.project_id, &scope.team_id, id).await? {
            return Ok(());
        }
        let grant = match owner
            .roles
            .authorize(
                &scope.team_id,
                &scope.recipient_agent_id,
                terms.role_id(),
                terms.budget(),
                now_ms()?,
            )
            .await
        {
            Ok(grant) => grant,
            Err(Error::Denied | Error::NotFound | Error::AgentUnavailable) => return Ok(()),
            Err(error) => return Err(error),
        };
        if grant.agent_revision != policy.recipient_revision
            || !terms
                .required_capabilities()
                .iter()
                .all(|cap| grant.capabilities.contains(cap))
        {
            return Ok(());
        }
        let expiry = datetime_from_timestamp(message.expires_at.as_option().ok_or(Error::InvalidHistory)?)
            .map_err(|_| Error::InvalidHistory)?;
        if self.binding(sender.binding.identity.owner()).await? != sender.binding
            || self.binding(recipient.binding.identity.owner()).await? != recipient.binding
            || !self.direct_allowed(&sender.binding, &recipient.binding).await?
            || policies.get(&scope).await? != Some((revision, policy.clone()))
            || now_ms()? >= policy.expires_at_ms.min(grant.expires_at)
            || chrono::Utc::now() >= expiry
        {
            return Ok(());
        }
        let pin = PrivateRecipient::new(
            CallerId::new(&recipient.binding.agent).map_err(|_| Error::InvalidHistory)?,
            recipient.id().as_str().to_owned(),
            recipient.binding.revision,
        )
        .map_err(|_| Error::InvalidHistory)?;
        let task = automatic_task_id(id);
        let command = OfferWork::new(
            work::stream(&scope.tenant_id, &scope.project_id, &scope.team_id, &task)?,
            OfferId::new(&task).map_err(|_| Error::InvalidHistory)?,
            RoleId::new(terms.role_id()).map_err(|_| Error::InvalidHistory)?,
            CorrelationId::new(id).map_err(|_| Error::InvalidHistory)?,
            EvidenceRef::new(&task).map_err(|_| Error::InvalidHistory)?,
            terms
                .required_capabilities()
                .iter()
                .map(CapabilityId::new)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| Error::InvalidHistory)?,
            Budget::new(terms.budget()),
        )
        .with_private_recipient(pin);
        let version = revision.to_string();
        let headers = Headers::from_entries([
            ("actor-kind", PrincipalKind::Service.as_str()),
            ("actor-id", "team-private-offers"),
            ("policy-revision", version.as_str()),
        ])
        .map_err(|_| Error::InvalidHistory)?;
        owner
            .tasks
            .clone()
            .with_headers(headers)
            .offer(command)
            .await
            .map_err(work::rejected)?;
        Ok(())
    }
}

fn covers(
    policy: &PrivateOfferPolicy,
    terms: &PrivateRoleTarget,
    sender: u64,
    recipient: u64,
    accepted: u64,
    now: u64,
) -> bool {
    policy.sender_revision == sender
        && policy.recipient_revision == recipient
        && policy.scope.role_id == terms.role_id()
        && policy.required_capabilities == terms.required_capabilities()
        && terms.budget() <= policy.max_budget
        && policy.valid_from_ms <= accepted
        && accepted <= now
        && now < policy.expires_at_ms
}

#[cfg(test)]
mod tests;
