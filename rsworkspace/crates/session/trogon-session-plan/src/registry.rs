//! The same immutable revision history is folded by the JetStream owner and portable runtimes.
use crate::wire::{agent, agent_state};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AgentRevisionEvolveError {
    #[error("Agent stream already has a genesis event")]
    AlreadyProvisioned,
    #[error("Agent stream has no genesis event")]
    MissingGenesis,
    #[error("Agent event is missing its payload")]
    MissingEvent,
    #[error("Agent event is missing required field '{0}'")]
    MissingField(&'static str),
    #[error("Agent event identity does not match the stream")]
    IdentityMismatch,
    #[error("Agent revision identity is invalid")]
    InvalidRevision,
    #[error("Agent configuration reference is invalid")]
    InvalidConfigurationReference,
    #[error("Agent provisioning id is invalid")]
    InvalidProvisioningId,
    #[error("Agent lifecycle does not allow this event")]
    LifecycleConflict,
    #[error("Agent lifecycle is unknown")]
    UnknownLifecycle,
    #[error("Agent proposal has already activated a revision")]
    ProposalAlreadyActivated,
    #[error("Agent revert does not match an exact retained revision")]
    RevertMismatch,
    #[error("Agent fork origin is invalid")]
    InvalidForkOrigin,
}

/// The registry fold state from the Agent state contract.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRegistryState(pub agent_state::State);

impl Default for AgentRegistryState {
    fn default() -> Self {
        Self(agent_state::State {
            state: Some(agent_state::__buffa::oneof::state::State::Missing(Box::default())),
        })
    }
}

impl AgentRegistryState {
    pub fn present(&self) -> Option<&agent_state::ProvisionedAgent> {
        match self.0.state.as_ref() {
            Some(agent_state::__buffa::oneof::state::State::Present(agent)) => Some(agent),
            _ => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        self.present().is_none()
    }

    pub fn validate(&self) -> Result<(), AgentRevisionEvolveError> {
        match self.present() {
            Some(agent) => validate_provisioned(agent),
            None => Ok(()),
        }
    }

    fn present_mut(&mut self) -> Result<&mut agent_state::ProvisionedAgent, AgentRevisionEvolveError> {
        match self.0.state.as_mut() {
            Some(agent_state::__buffa::oneof::state::State::Present(agent)) => Ok(agent),
            _ => Err(AgentRevisionEvolveError::MissingGenesis),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRegistryEvent(pub agent::AgentEvent);

impl AgentRegistryState {
    pub fn apply(mut self, event: &AgentRegistryEvent) -> Result<Self, AgentRevisionEvolveError> {
        match event.0.event.as_ref().ok_or(AgentRevisionEvolveError::MissingEvent)? {
            agent::__buffa::oneof::agent_event::Event::AgentProvisioned(event) => {
                self.provision(event)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentArchived(event) => {
                self.archive(&event.agent_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentAnnotated(event) => {
                self.annotate(&event.agent_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(event) => {
                self.activate(event)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentUnarchived(event) => {
                self.unarchive(&event.agent_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentProvisioningCompleted(event) => {
                self.complete_provisioning(&event.agent_id, &event.provisioning_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentProvisioningCancelled(event) => {
                self.cancel_provisioning(&event.agent_id, &event.provisioning_id)?;
            }
        }
        Ok(self)
    }
}

impl AgentRegistryState {
    fn provision(&mut self, event: &agent::AgentProvisioned) -> Result<(), AgentRevisionEvolveError> {
        if !self.is_missing() {
            return Err(AgentRevisionEvolveError::AlreadyProvisioned);
        }
        if event.agent_id.is_empty() || event.parent.is_empty() || event.revision != 1 {
            return Err(AgentRevisionEvolveError::InvalidRevision);
        }
        let configuration = event
            .configuration_ref
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("configuration_ref"))?;
        validate_configuration_ref(configuration)?;
        if !event.public_identity_key.is_set() {
            return Err(AgentRevisionEvolveError::MissingField("public_identity_key"));
        }
        let reference = agent::AgentRevisionRef {
            agent_id: event.agent_id.clone(),
            revision_number: event.revision,
            configuration: event.configuration_ref.clone(),
        };
        validate_revision_ref(&reference)?;
        let fork_origin = match event.fork_origin.as_ref() {
            Some(agent::__buffa::oneof::agent_provisioned::ForkOrigin::ForkedFromRevision(source)) => {
                if source.agent_id == event.agent_id || source.configuration.as_option() != Some(configuration) {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
                validate_revision_ref(source)?;
                Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromRevision(
                    source.clone(),
                ))
            }
            Some(agent::__buffa::oneof::agent_provisioned::ForkOrigin::ForkedFromSnapshot(source)) => {
                if source.agent_id == event.agent_id
                    || source.configuration_digest.as_option() != configuration.configuration_digest.as_option()
                {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
                Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromSnapshot(
                    source.clone(),
                ))
            }
            None => None,
        };
        let lifecycle = match event.provisioning_id.as_deref() {
            Some(id) if id.trim().is_empty() => {
                return Err(AgentRevisionEvolveError::InvalidProvisioningId);
            }
            Some(_) => agent::AgentLifecycle::Provisioning,
            None => agent::AgentLifecycle::Active,
        };
        let revision = agent::AgentRevision {
            reference: reference.into(),
            source: Some(agent::__buffa::oneof::agent_revision::Source::Provisioning(
                Box::default(),
            )),
            fork_origin,
        };
        let mut provisioned = agent_state::ProvisionedAgent {
            agent_id: event.agent_id.clone(),
            lifecycle: lifecycle.into(),
            revisions: Default::default(),
            provisioning_id: event.provisioning_id.clone(),
        };
        provisioned.revisions.insert(1, revision);
        self.0.state = Some(agent_state::__buffa::oneof::state::State::Present(Box::new(
            provisioned,
        )));
        Ok(())
    }

    fn annotate(&mut self, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Active])?;
        require_identity(agent, agent_id)
    }

    fn archive(&mut self, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Active])?;
        require_identity(agent, agent_id)?;
        agent.lifecycle = agent::AgentLifecycle::Archived.into();
        Ok(())
    }

    fn unarchive(&mut self, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Archived])?;
        require_identity(agent, agent_id)?;
        agent.lifecycle = agent::AgentLifecycle::Active.into();
        Ok(())
    }

    fn activate(&mut self, event: &agent::AgentRevisionActivated) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Active])?;
        let previous = event
            .previous_revision
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("previous_revision"))?;
        let revision = event
            .revision
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("revision"))?;
        let reference = revision
            .reference
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("reference"))?;
        validate_revision_ref(reference)?;
        if reference.agent_id != agent.agent_id {
            return Err(AgentRevisionEvolveError::IdentityMismatch);
        }
        let latest_number = agent.revisions.keys().copied().max().unwrap_or(0);
        let latest = agent
            .revisions
            .get(&latest_number)
            .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
        if latest.reference.as_option() != Some(previous)
            || previous.revision_number.checked_add(1) != Some(reference.revision_number)
            || latest_number.checked_add(1) != Some(reference.revision_number)
            || agent.revisions.contains_key(&reference.revision_number)
        {
            return Err(AgentRevisionEvolveError::InvalidRevision);
        }
        validate_revision_source(agent, reference.revision_number, revision)?;
        agent.revisions.insert(reference.revision_number, revision.clone());
        Ok(())
    }

    fn complete_provisioning(&mut self, agent_id: &str, provisioning_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Provisioning])?;
        require_identity(agent, agent_id)?;
        if agent.provisioning_id.as_deref() != Some(provisioning_id) || provisioning_id.trim().is_empty() {
            return Err(AgentRevisionEvolveError::LifecycleConflict);
        }
        agent.lifecycle = agent::AgentLifecycle::Active.into();
        Ok(())
    }

    fn cancel_provisioning(&mut self, agent_id: &str, provisioning_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Provisioning])?;
        require_identity(agent, agent_id)?;
        if agent.provisioning_id.as_deref() != Some(provisioning_id) || provisioning_id.trim().is_empty() {
            return Err(AgentRevisionEvolveError::LifecycleConflict);
        }
        agent.lifecycle = agent::AgentLifecycle::ProvisioningCancelled.into();
        Ok(())
    }
}

fn require_lifecycle(
    agent: &agent_state::ProvisionedAgent,
    allowed: &[agent::AgentLifecycle],
) -> Result<agent::AgentLifecycle, AgentRevisionEvolveError> {
    let lifecycle = agent
        .lifecycle
        .as_known()
        .filter(|lifecycle| *lifecycle != agent::AgentLifecycle::Unspecified)
        .ok_or(AgentRevisionEvolveError::UnknownLifecycle)?;
    if !allowed.contains(&lifecycle) {
        return Err(AgentRevisionEvolveError::LifecycleConflict);
    }
    Ok(lifecycle)
}

fn require_identity(agent: &agent_state::ProvisionedAgent, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
    if agent.agent_id != agent_id {
        return Err(AgentRevisionEvolveError::IdentityMismatch);
    }
    Ok(())
}

pub(crate) fn validate_configuration_ref(
    reference: &agent::AgentConfigurationRef,
) -> Result<(), AgentRevisionEvolveError> {
    let digest = reference
        .configuration_digest
        .as_option()
        .ok_or(AgentRevisionEvolveError::InvalidConfigurationReference)?;
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(AgentRevisionEvolveError::InvalidConfigurationReference);
    }
    Ok(())
}

fn validate_revision_ref(reference: &agent::AgentRevisionRef) -> Result<(), AgentRevisionEvolveError> {
    if reference.agent_id.is_empty() || reference.revision_number == 0 {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    validate_configuration_ref(
        reference
            .configuration
            .as_option()
            .ok_or(AgentRevisionEvolveError::InvalidConfigurationReference)?,
    )
}

fn validate_revision_source(
    agent: &agent_state::ProvisionedAgent,
    revision_number: u64,
    revision: &agent::AgentRevision,
) -> Result<(), AgentRevisionEvolveError> {
    if revision.fork_origin.is_some() {
        return Err(AgentRevisionEvolveError::InvalidForkOrigin);
    }
    match revision.source.as_ref() {
        Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(proposal_id)) => {
            if proposal_id.is_empty()
                || agent.revisions.values().any(|existing| {
                    matches!(
                        existing.source.as_ref(),
                        Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(existing_id))
                            if existing_id == proposal_id
                    )
                })
            {
                return Err(AgentRevisionEvolveError::ProposalAlreadyActivated);
            }
        }
        Some(agent::__buffa::oneof::agent_revision::Source::RevertOfRevision(target)) => {
            let reference = revision
                .reference
                .as_option()
                .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
            let retained = agent
                .revisions
                .get(&target.revision_number)
                .ok_or(AgentRevisionEvolveError::RevertMismatch)?;
            if target.agent_id != agent.agent_id
                || target.revision_number == 0
                || target.revision_number >= revision_number
                || retained.reference.as_option() != Some(target.as_ref())
                || target.configuration.as_option() != reference.configuration.as_option()
            {
                return Err(AgentRevisionEvolveError::RevertMismatch);
            }
        }
        _ => return Err(AgentRevisionEvolveError::InvalidRevision),
    }
    Ok(())
}

fn validate_provisioned(agent: &agent_state::ProvisionedAgent) -> Result<(), AgentRevisionEvolveError> {
    if agent.agent_id.is_empty() {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    let lifecycle = require_lifecycle(
        agent,
        &[
            agent::AgentLifecycle::Active,
            agent::AgentLifecycle::Archived,
            agent::AgentLifecycle::Provisioning,
            agent::AgentLifecycle::ProvisioningCancelled,
        ],
    )?;
    if agent.revisions.is_empty()
        || agent
            .revisions
            .keys()
            .any(|number| *number == 0 || *number > agent.revisions.len() as u64)
    {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    if let Some(provisioning_id) = agent.provisioning_id.as_deref()
        && provisioning_id.trim().is_empty()
    {
        return Err(AgentRevisionEvolveError::InvalidProvisioningId);
    }
    if matches!(
        lifecycle,
        agent::AgentLifecycle::Provisioning | agent::AgentLifecycle::ProvisioningCancelled
    ) && (agent.provisioning_id.is_none() || agent.revisions.len() != 1)
    {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    let mut proposals = BTreeSet::new();
    for number in 1..=agent.revisions.len() as u64 {
        let revision = agent
            .revisions
            .get(&number)
            .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
        let reference = revision
            .reference
            .as_option()
            .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
        validate_revision_ref(reference)?;
        if reference.agent_id != agent.agent_id || reference.revision_number != number {
            return Err(AgentRevisionEvolveError::InvalidRevision);
        }
        match revision.source.as_ref() {
            Some(agent::__buffa::oneof::agent_revision::Source::Provisioning(_)) if number == 1 => {}
            Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(proposal_id))
                if number > 1 && !proposal_id.is_empty() =>
            {
                if !proposals.insert(proposal_id.as_str()) {
                    return Err(AgentRevisionEvolveError::ProposalAlreadyActivated);
                }
            }
            Some(agent::__buffa::oneof::agent_revision::Source::RevertOfRevision(target)) if number > 1 => {
                let retained = agent
                    .revisions
                    .get(&target.revision_number)
                    .ok_or(AgentRevisionEvolveError::RevertMismatch)?;
                if target.agent_id != agent.agent_id
                    || target.revision_number == 0
                    || target.revision_number >= number
                    || retained.reference.as_option() != Some(target.as_ref())
                    || target.configuration.as_option() != reference.configuration.as_option()
                {
                    return Err(AgentRevisionEvolveError::RevertMismatch);
                }
            }
            _ => return Err(AgentRevisionEvolveError::InvalidRevision),
        }
        match revision.fork_origin.as_ref() {
            Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromRevision(source)) if number == 1 => {
                validate_revision_ref(source)?;
                if source.agent_id == agent.agent_id
                    || source.configuration.as_option() != reference.configuration.as_option()
                {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
            }
            Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromSnapshot(source)) if number == 1 => {
                if source.agent_id == agent.agent_id
                    || source.configuration_digest.as_option()
                        != reference
                            .configuration
                            .as_option()
                            .and_then(|configuration| configuration.configuration_digest.as_option())
                {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
            }
            Some(_) => return Err(AgentRevisionEvolveError::InvalidForkOrigin),
            None => {}
        }
    }
    Ok(())
}
