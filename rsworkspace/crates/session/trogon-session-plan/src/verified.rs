use std::time::Instant;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_session_store::SessionAdmissionLease;

use crate::{
    artifact::MAX_AGENT_CONFIGURATION_BYTES,
    error::PlanError,
    owner::{PlanSourceLease, RuntimePlanInterpreter},
    wire::{agent, session},
};

/// Owner-produced plan lease. Construction checks the original configuration
/// digest and runtime registration; the original bytes and interpreter remain
/// available only while the retained authority lease is live.
#[derive(Clone)]
pub struct VerifiedPlanSourceLease<L, I> {
    authority: L,
    revision: agent::AgentRevisionRef,
    original_configuration: Vec<u8>,
    candidate: Option<session::CandidateRef>,
    project_id: String,
    interpreter: I,
}

impl<L, I> VerifiedPlanSourceLease<L, I>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
{
    pub fn new(
        authority: L,
        revision: agent::AgentRevisionRef,
        original_configuration: Vec<u8>,
        candidate: Option<session::CandidateRef>,
        project_id: String,
        interpreter: I,
    ) -> Result<Self, PlanError> {
        if revision.agent_id.is_empty() || revision.revision_number == 0 {
            return Err(PlanError::InvalidPlan);
        }
        if project_id.is_empty() {
            return Err(PlanError::InvalidPlan);
        }
        if original_configuration.is_empty() || original_configuration.len() > MAX_AGENT_CONFIGURATION_BYTES {
            return Err(PlanError::Limit);
        }
        let configuration = revision.configuration.as_option().ok_or(PlanError::InvalidPlan)?;
        let digest = configuration
            .configuration_digest
            .as_option()
            .ok_or(PlanError::InvalidPlan)?;
        if digest.algorithm != "sha256" || digest.value.as_slice() != Sha256::digest(&original_configuration).as_slice()
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let decoded =
            agent::AgentConfiguration::decode_from_slice(&original_configuration).map_err(|_| PlanError::Wire)?;
        if decoded.contract_version != 1 {
            return Err(PlanError::UnsupportedContract);
        }
        if decoded.runtime.as_option() != Some(interpreter.implementation()) {
            return Err(PlanError::UnsupportedRuntime);
        }
        let settings = decoded.settings.as_option().ok_or(PlanError::OriginalSourceMismatch)?;
        if settings.type_url != interpreter.settings_type_url() {
            return Err(PlanError::UnsupportedRuntime);
        }
        if Instant::now() >= authority.deadline() {
            return Err(PlanError::AuthorityWithdrawn);
        }
        authority.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        Ok(Self {
            authority,
            revision,
            original_configuration,
            candidate,
            project_id,
            interpreter,
        })
    }
}

impl<L, I> SessionAdmissionLease for VerifiedPlanSourceLease<L, I>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
{
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        self.authority
            .require_live()
            .map_err(|_| PlanError::AuthorityWithdrawn)?;
        if Instant::now() >= self.authority.deadline() {
            return Err(PlanError::AuthorityWithdrawn);
        }
        Ok(())
    }

    fn deadline(&self) -> Instant {
        self.authority.deadline()
    }

    async fn withdrawn(&self) {
        self.authority.withdrawn().await;
    }
}

impl<L, I> PlanSourceLease for VerifiedPlanSourceLease<L, I>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
{
    fn revision(&self) -> &agent::AgentRevisionRef {
        &self.revision
    }

    fn original_configuration(&self) -> Result<&[u8], PlanError> {
        self.require_live()?;
        Ok(&self.original_configuration)
    }

    fn candidate(&self) -> Option<&session::CandidateRef> {
        self.candidate.as_ref()
    }

    fn project_id(&self) -> &str {
        &self.project_id
    }

    fn interpreter(&self) -> &dyn RuntimePlanInterpreter {
        &self.interpreter
    }
}
