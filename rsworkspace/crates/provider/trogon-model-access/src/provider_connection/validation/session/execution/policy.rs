use sha2::{Digest as _, Sha256};
use trogon_identity_types::SubjectPrincipal;
use trogon_session_plan::{
    CombinedLease, DelegationOwnerContext, ManagedAttemptEndWriter, ManagedAttemptWriter, ManagedReadyPlanIdentity,
    PlanError, PlanOwnerContext, PlanOwners,
};
use trogon_session_store::{
    AttemptEndAdmission, AttemptReadyAdmission, AttemptStartAdmission, SessionAdmissionLease, SessionKey,
};

use super::super::{ApprovalLease, ReadyConfiguration, SessionRouteError};
use super::{IssuedExecutionCommand, Registration};

#[derive(Clone, Copy)]
pub(super) enum Phase<'a> {
    Start(&'a IssuedExecutionCommand),
    Ready {
        registration: &'a Registration,
        start: &'a IssuedExecutionCommand,
    },
    End(&'a IssuedExecutionCommand, &'a [u8; 32]),
}

/// Each phase retains only the grants needed for that operation.
pub(super) struct AttemptPolicy<'a, O> {
    pub(super) owners: &'a O,
    pub(super) caller: &'a SubjectPrincipal,
    pub(super) key: &'a SessionKey,
    pub(super) phase: Phase<'a>,
}

impl<O: PlanOwners> AttemptPolicy<'_, O> {
    fn scope(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<(), PlanError> {
        if caller != self.caller || key != self.key {
            return Err(PlanError::SourceUnavailable);
        }
        Ok(())
    }

    async fn authorize(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        lease: &ApprovalLease,
    ) -> Result<CombinedLease<O::SourceLease, ApprovalLease>, PlanError> {
        self.scope(caller, key)?;
        lease.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        let source = self.owners.authorize_source(caller, key).await?;
        lease.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        Ok(CombinedLease::new(source, lease.clone()))
    }
}

impl<O: PlanOwners> PlanOwners for AttemptPolicy<'_, O> {
    type SourceLease = CombinedLease<O::SourceLease, ApprovalLease>;
    type PlanLease = O::PlanLease;

    async fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> Result<Self::SourceLease, PlanError> {
        let grant = match self.phase {
            // A scheduler withdrawal must fence a pending Ready append too.
            // authorize_attempt_ready separately retains the launch lease.
            Phase::Start(start) | Phase::Ready { start, .. } => start,
            Phase::End(exit, _) => exit,
        };
        self.authorize(caller, key, &grant.lease).await
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        self.scope(context.caller, context.key)?;
        self.owners.admit_plan(context).await
    }

    async fn authorize_delegation(&self, _: DelegationOwnerContext<'_>) -> Result<Self::SourceLease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

impl<O: PlanOwners> ManagedAttemptWriter for AttemptPolicy<'_, O> {
    async fn authorize_attempt_start(
        &self,
        material: AttemptStartAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self::SourceLease, PlanError> {
        let Phase::Start(start) = self.phase else {
            return Err(PlanError::SourceUnavailable);
        };
        let command = material.command;
        if material.original_command != start.original
            || material.identity.session_key() != material.key
            || command
                .authenticated_remote_subject
                .as_deref()
                .is_none_or(|subject| subject.trim().is_empty())
            || command.session_execution_plan_digest.algorithm != "sha256"
            || command.session_execution_plan_digest.value.as_slice() != material.identity.plan_digest()
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        self.authorize(material.caller, material.key, &start.lease).await
    }

    async fn authorize_attempt_ready(
        &self,
        material: AttemptReadyAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self::SourceLease, PlanError> {
        let Phase::Ready { registration, .. } = self.phase else {
            return Err(PlanError::SourceUnavailable);
        };
        let pins = &registration.launch;
        let start = material.attempt.started;
        let claim = material
            .command
            .ready_attestation_ref
            .as_option()
            .ok_or(PlanError::InvalidPlan)?;
        if material.key != &pins.key
            || material.identity.session_key() != material.key
            || material.command.execution_attempt_id != pins.attempt
            || start.execution_attempt_id != pins.attempt
            || Sha256::digest(material.attempt.original_started).as_slice() != pins.start_digest
            || start.authenticated_remote_subject.as_deref() != Some(pins.execution_subject.as_str())
            || start.host_artifact_ref.digest.algorithm != "sha256"
            || start.host_artifact_ref.digest.value.as_slice() != pins.host_artifact_digest
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let lease = self
            .authorize(material.caller, material.key, &registration.lease)
            .await?;
        let measured = ReadyConfiguration::from_plan(material.identity).map_err(|_| PlanError::InvalidPlan)?;
        registration
            .supervisor
            .verify_publication(pins, measured, claim)
            .await
            .map_err(|error| match error {
                SessionRouteError::Unavailable => PlanError::SourceUnavailable,
                _ => PlanError::OriginalSourceMismatch,
            })?;
        lease.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        Ok(lease)
    }
}

impl<O: PlanOwners> ManagedAttemptEndWriter for AttemptPolicy<'_, O> {
    async fn authorize_attempt_end(
        &self,
        material: AttemptEndAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self::SourceLease, PlanError> {
        let Phase::End(exit, digest) = self.phase else {
            return Err(PlanError::SourceUnavailable);
        };
        if material.original_command != exit.original
            || material.identity.session_key() != material.key
            || Sha256::digest(material.attempt.original_started).as_slice() != digest
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        self.authorize(material.caller, material.key, &exit.lease).await
    }
}
