//! Session-owner publisher for trusted Team Session bindings (ADR 0116).

mod plan;
mod receipt;
mod record;
mod runtime;
mod session_assignment;

use async_nats::jetstream::{self, kv};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_team_service::TeamServiceError;

use crate::{
    authority::Authority,
    constants::{CLAIMED_BINDING_VERSION, TEAM_SESSIONS, VALUE_LIMIT},
};
pub use receipt::{AssignedSessionBinding, ExclusiveSessionRevisions};
pub use session_assignment::{
    PreissuedTeamSessionAssignment, ReadyAttemptPin, TeamSessionAssignmentPublisher, VerifiedBrokerAccount,
};

impl TeamSessionAssignmentPublisher {
    pub(crate) async fn check_binding(&self, owner: &SessionOwnerRecord) -> Result<(), TeamServiceError> {
        let pin = owner.assignment.as_ref().ok_or(TeamServiceError::InvalidInput)?;
        let key =
            session_assignment::assignment_key(&pin.broker_account, &pin.namespace, &owner.session_id, &pin.attempt_id);
        let entry = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        let record = session_assignment::SessionAssignmentRecord::parse(&entry.value)?;
        if entry.revision != pin.revision
            || record.is_expired(session_assignment::now_ms()?)
            || !owner.matches_assignment(&record)
        {
            return Err(TeamServiceError::Denied);
        }
        Ok(())
    }
}

pub(crate) use record::SessionOwnerRecord;

pub use plan::VerifiedTeamSessionPlan;
pub use runtime::TrustedTeamSessionRuntime;

/// Publishes and revokes Session bindings in the protected `TEAM_SESSIONS` bucket.
pub struct TeamSessionPublisher {
    store: Authority,
}

enum BindingMode {
    ConfirmExact,
    Exclusive,
}

enum AssignedPublish<'a> {
    ConfirmNonexclusive,
    ExclusiveAt(u64, Option<&'a TrustedTeamSessionRuntime>),
    ClaimNonexclusiveAt(&'a PreissuedTeamSessionAssignment),
}

impl TeamSessionPublisher {
    /// Opens the native `TEAM_SESSIONS` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_SESSIONS).await?,
        })
    }

    /// Create or confirm the caller's v1 binding. Plan identity fields come only from `plan`.
    ///
    /// An assigned binding cannot be confirmed through this API.
    pub async fn publish(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        runtime: &TrustedTeamSessionRuntime,
    ) -> Result<u64, TeamServiceError> {
        runtime.validate()?;
        let desired = SessionOwnerRecord::from_verified(plan, runtime)?;
        self.insert(&desired, BindingMode::ConfirmExact).await
    }

    async fn insert(&self, desired: &SessionOwnerRecord, mode: BindingMode) -> Result<u64, TeamServiceError> {
        let key = binding_key(&desired.tenant_id, &desired.caller_id);
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if let Some(current) = self.store.read(&key).await? {
            return match mode {
                BindingMode::ConfirmExact => confirm(current, desired),
                BindingMode::Exclusive => Err(TeamServiceError::Conflict),
            };
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a revoked caller and expose its retained Peer history.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                if matches!(mode, BindingMode::Exclusive) {
                    return Err(TeamServiceError::Conflict);
                }
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, desired)
            }
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Resolve the live unexpired assignment and publish or confirm the matching v2 binding.
    ///
    /// Retries succeed only for the exact live assignment revision and content.
    /// Expired assignments are rejected before a binding is written or confirmed.
    /// Non-exclusive inventory uses confirm-exact binding creation; exclusive inventory
    /// must use [`Self::publish_assigned_at`].
    pub async fn publish_assigned(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
    ) -> Result<AssignedSessionBinding, TeamServiceError> {
        self.publish_current(plan, broker, launch, assignments, AssignedPublish::ConfirmNonexclusive)
            .await
    }

    /// Create a binding once for the exclusive revision issued by this runtime. A replacement must
    /// never redirect a launch to a different caller, even on the same plan.
    pub async fn publish_assigned_at(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
        revision: u64,
    ) -> Result<AssignedSessionBinding, TeamServiceError> {
        self.publish_current(
            plan,
            broker,
            launch,
            assignments,
            AssignedPublish::ExclusiveAt(revision, None),
        )
        .await
    }

    /// Claim a non-exclusive assignment at an exact inventory revision with an exclusive binding.
    ///
    /// A second Session owner cannot adopt or revoke the live worker through this path.
    /// The version 3 binding also excludes legacy retries via [`Self::publish_assigned`].
    /// Exclusive inventory still uses [`Self::publish_assigned_at`].
    pub async fn publish_assigned_once(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
        issued: &PreissuedTeamSessionAssignment,
    ) -> Result<AssignedSessionBinding, TeamServiceError> {
        self.publish_current(
            plan,
            broker,
            launch,
            assignments,
            AssignedPublish::ClaimNonexclusiveAt(issued),
        )
        .await
    }

    /// Attest a previously claimed, still-live version 3 binding without writing or returning a receipt.
    ///
    /// Reconstructs the exact expected claimed binding from current non-exclusive inventory and the
    /// issued pins. Missing, legacy, mismatched, revoked, and retained records deny. Never creates,
    /// renews, or adopts a binding, and never returns a revocation handle.
    pub async fn check_claimed_once(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
        issued: &PreissuedTeamSessionAssignment,
    ) -> Result<(), TeamServiceError> {
        let (expected, _) = Self::resolve_binding(
            plan,
            broker,
            launch,
            assignments,
            AssignedPublish::ClaimNonexclusiveAt(issued),
        )
        .await?;
        let key = binding_key(&expected.tenant_id, &expected.caller_id);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        if SessionOwnerRecord::parse(&current.value)? != expected {
            return Err(TeamServiceError::Denied);
        }
        assignments.check_binding(&expected).await
    }

    /// Verify a still-live exclusive assignment and its original binding without
    /// issuing, extending or adopting either record. No teardown handle escapes.
    pub async fn check_exclusive_at(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
        runtime: &TrustedTeamSessionRuntime,
        revisions: ExclusiveSessionRevisions,
    ) -> Result<(), TeamServiceError> {
        runtime.validate()?;
        let (expected, _) = Self::resolve_binding(
            plan,
            broker,
            launch,
            assignments,
            AssignedPublish::ExclusiveAt(revisions.assignment.get(), Some(runtime)),
        )
        .await?;
        self.check_assigned(
            assignments,
            &AssignedSessionBinding {
                binding_revision: revisions.binding.get(),
                expected,
            },
        )
        .await
    }

    async fn publish_current(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
        mode: AssignedPublish<'_>,
    ) -> Result<AssignedSessionBinding, TeamServiceError> {
        let (desired, binding_mode) = Self::resolve_binding(plan, broker, launch, assignments, mode).await?;
        let binding_revision = self.insert(&desired, binding_mode).await?;
        let receipt = AssignedSessionBinding {
            binding_revision,
            expected: desired,
        };
        if let Err(error) = self.check_assigned(assignments, &receipt).await {
            // A failed post-write read must not strand an unmonitored binding.
            self.revoke_assigned(&receipt).await?;
            return Err(error);
        }
        Ok(receipt)
    }

    async fn resolve_binding(
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        assignments: &TeamSessionAssignmentPublisher,
        mode: AssignedPublish<'_>,
    ) -> Result<(SessionOwnerRecord, BindingMode), TeamServiceError> {
        let (assignment_revision, assignment) = assignments.resolve(plan, broker, launch).await?;
        let (expected_revision, binding_mode, require_exclusive_assignment) = match mode {
            AssignedPublish::ConfirmNonexclusive => (None, BindingMode::ConfirmExact, false),
            AssignedPublish::ExclusiveAt(revision, runtime) => {
                if runtime.is_some_and(|expected| expected != &assignment.runtime()) {
                    return Err(TeamServiceError::Denied);
                }
                (Some(revision), BindingMode::Exclusive, true)
            }
            AssignedPublish::ClaimNonexclusiveAt(issued) => {
                if issued.runtime() != &assignment.runtime() || issued.expires_at_ms != assignment.expires_at_ms {
                    return Err(TeamServiceError::Denied);
                }
                (Some(issued.revision), BindingMode::Exclusive, false)
            }
        };
        if assignment.is_exclusive() != require_exclusive_assignment {
            return Err(TeamServiceError::Denied);
        }
        if expected_revision.is_some_and(|revision| revision != assignment_revision) {
            return Err(TeamServiceError::Conflict);
        }
        let mut desired = SessionOwnerRecord::from_assignment(plan, &assignment, assignment_revision)?;
        if matches!(mode, AssignedPublish::ClaimNonexclusiveAt(_)) {
            desired.version = CLAIMED_BINDING_VERSION;
        }
        Ok((desired, binding_mode))
    }

    /// Check the original binding and inventory without writing or extending either lease.
    pub async fn check_assigned(
        &self,
        assignments: &TeamSessionAssignmentPublisher,
        receipt: &AssignedSessionBinding,
    ) -> Result<(), TeamServiceError> {
        let expected = &receipt.expected;
        let key = binding_key(&expected.tenant_id, &expected.caller_id);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        if current.revision != receipt.binding_revision || SessionOwnerRecord::parse(&current.value)? != *expected {
            return Err(TeamServiceError::Denied);
        }
        assignments.check_binding(expected).await
    }

    /// Remove the binding only when the observed record still matches and the revision holds.
    pub async fn revoke(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        runtime: &TrustedTeamSessionRuntime,
        expected_revision: u64,
    ) -> Result<(), TeamServiceError> {
        runtime.validate()?;
        if expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected = SessionOwnerRecord::from_verified(plan, runtime)?;
        self.remove(&expected, expected_revision).await
    }

    /// The original receipt remains usable after assignment revocation, expiry or inventory loss.
    pub async fn revoke_assigned(&self, receipt: &AssignedSessionBinding) -> Result<(), TeamServiceError> {
        self.remove(&receipt.expected, receipt.binding_revision).await
    }

    async fn remove(&self, expected: &SessionOwnerRecord, expected_revision: u64) -> Result<(), TeamServiceError> {
        let key = binding_key(&expected.tenant_id, &expected.caller_id);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != expected_revision || SessionOwnerRecord::parse(&current.value)? != *expected {
            return Err(TeamServiceError::Conflict);
        }
        delete_revision(self.store.bucket(), &key, expected_revision).await
    }
}

fn confirm(current: kv::Entry, desired: &SessionOwnerRecord) -> Result<u64, TeamServiceError> {
    if &SessionOwnerRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

async fn delete_revision(bucket: &kv::Store, key: &str, expected_revision: u64) -> Result<(), TeamServiceError> {
    match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(bucket, key, Some(expected_revision)).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
        Err(_) => Err(TeamServiceError::Unavailable),
    }
}

pub(crate) fn binding_key(tenant: &str, caller: &str) -> String {
    format!("{}.{}", hex::encode(tenant), hex::encode(caller))
}

#[cfg(test)]
mod tests;
