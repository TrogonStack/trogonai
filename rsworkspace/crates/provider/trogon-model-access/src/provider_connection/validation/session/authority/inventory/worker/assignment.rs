//! Check the five independent decisions for each managed Session assignment.

use trogon_identity_types::{PrincipalKind, SubjectPrincipal};

use super::super::ApprovedSourceAccess;
use super::{
    ApprovedLaunch, ApprovedPrimaryAccess, AttemptApprovals, GrantError, PrimaryAccessPins, ReadyLaunch, assembly_live,
};
use crate::provider_connection::validation::session::{SourceAccessPins, SupervisedSessionScope};

/// Trusted deployment inventory for one Session attempt.
#[derive(Clone)]
pub struct RegistryAssignmentPins {
    pub scope: SupervisedSessionScope,
    pub launch: ReadyLaunch,
    pub access: PrimaryAccessPins,
    /// One distinct grant ID per principal, in any order. Source grants
    /// bind the Session and plan across attempts.
    pub sources: [SourceAccessPins; 3],
}

impl RegistryAssignmentPins {
    /// Check the names, Session, plan and distinct source grants against
    /// independent inventory before opening watches. This grants no access.
    pub fn validate_principals(&self, outcome: &SubjectPrincipal) -> Result<(), GrantError> {
        let Self {
            scope,
            launch,
            access,
            sources,
        } = self;
        if launch.attempt.is_empty()
            || launch.tenant != scope.tenant
            || launch.key != scope.key
            || access.tenant != scope.tenant
            || access.key != scope.key
            || access.attempt != launch.attempt
            || sources.iter().any(|source| {
                source.tenant != scope.tenant || source.key != scope.key || source.plan_digest != access.plan_digest
            })
        {
            return Err(GrantError::Denied);
        }

        let executor = &scope.caller;
        let reader = &access.reader;
        let [a, b, c] = sources;
        if executor.kind() != PrincipalKind::Service
            || reader.kind() != PrincipalKind::Person
            || outcome.kind() != PrincipalKind::Service
            || outcome == executor
            || a.grant_id == b.grant_id
            || b.grant_id == c.grant_id
            || c.grant_id == a.grant_id
            || ![executor, reader, outcome]
                .into_iter()
                .all(|caller| sources.iter().any(|source| &source.caller == caller))
        {
            return Err(GrantError::Denied);
        }
        Ok(())
    }
}

/// One assignment's five live approval watches. Dropping this ends them.
struct AssembledAssignment {
    launch: ApprovedLaunch,
    primary: ApprovedPrimaryAccess,
    sources: [ApprovedSourceAccess; 3],
}

impl AttemptApprovals {
    /// Read-only snapshot for operators. The running worker still needs the
    /// registry lease, installed host, live watches and Ready verification.
    pub async fn check_assignment(
        &self,
        pins: RegistryAssignmentPins,
        outcome_writer: &SubjectPrincipal,
    ) -> Result<(), GrantError> {
        pins.validate_principals(outcome_writer)?;
        if pins.scope.tenant != self.tenant {
            return Err(GrantError::Denied);
        }
        self.confirm_assignment(&self.watch_assignment(pins).await?)
    }

    /// Read-only snapshot for both sides of a managed handoff. Validates the
    /// shared tenant and distinct Session keys before any inventory I/O, then
    /// keeps all ten watches alive until both assemblies finish. Principals
    /// need not match across Sessions. This grants no access.
    pub async fn check_handoff(
        &self,
        sender: (RegistryAssignmentPins, SubjectPrincipal),
        recipient: (RegistryAssignmentPins, SubjectPrincipal),
    ) -> Result<(), GrantError> {
        let (sender_pins, sender_outcome) = sender;
        let (recipient_pins, recipient_outcome) = recipient;
        sender_pins.validate_principals(&sender_outcome)?;
        recipient_pins.validate_principals(&recipient_outcome)?;
        if sender_pins.scope.tenant != self.tenant
            || recipient_pins.scope.tenant != self.tenant
            || sender_pins.scope.key == recipient_pins.scope.key
        {
            return Err(GrantError::Denied);
        }

        let (sender, recipient) = tokio::try_join!(
            self.watch_assignment(sender_pins),
            self.watch_assignment(recipient_pins),
        )?;
        // Keep both groups alive through the last liveness check.
        self.confirm_assignment(&sender)?;
        self.confirm_assignment(&recipient)
    }

    async fn watch_assignment(&self, pins: RegistryAssignmentPins) -> Result<AssembledAssignment, GrantError> {
        let [a, b, c] = pins.sources;
        let ((launch, primary), first, second, third) = tokio::try_join!(
            self.watch_worker(pins.launch, pins.access),
            self.watch_source(a),
            self.watch_source(b),
            self.watch_source(c),
        )?;
        Ok(AssembledAssignment {
            launch,
            primary,
            sources: [first, second, third],
        })
    }

    fn confirm_assignment(&self, assembled: &AssembledAssignment) -> Result<(), GrantError> {
        let AssembledAssignment {
            launch,
            primary,
            sources,
        } = assembled;
        // Keep every watch through the slowest read. Any generation change
        // or deadline reached while assembling the snapshot invalidates it.
        for source in sources {
            source.require_authorized(&self.tenant, &primary.key, &primary.plan_digest)?;
        }
        assembly_live(&launch.live, launch.deadline)?;
        assembly_live(&primary.live, primary.deadline)
    }
}
