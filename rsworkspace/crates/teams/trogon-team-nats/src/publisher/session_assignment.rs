//! Protected Session assignment inventory for trusted Ready launches (ADR 0116).
//!
//! Only the trusted Session runtime provisions this bucket. Peer workers and the
//! Team host read Session bindings; they never write assignments.

mod broker;
mod launch;
mod record;

use async_nats::jetstream::{self, kv};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_team_service::TeamServiceError;

use crate::{
    authority::Authority,
    constants::{TEAM_SESSION_ASSIGNMENTS, VALUE_LIMIT},
    publisher::{TrustedTeamSessionRuntime, VerifiedTeamSessionPlan},
};

pub use broker::VerifiedBrokerAccount;
pub use launch::ReadyAttemptPin;
pub(crate) use record::SessionAssignmentRecord;
pub(super) use record::is_sha256_hex;

/// Publishes and revokes Session assignments in the protected inventory.
///
/// Only the trusted Session owner constructs and drives this publisher.
pub struct TeamSessionAssignmentPublisher {
    pub(super) store: Authority,
}

impl TeamSessionAssignmentPublisher {
    /// Opens the native `TEAM_SESSION_ASSIGNMENTS` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_SESSION_ASSIGNMENTS).await?,
        })
    }

    /// Create an immutable assignment. A deleted key cannot be resurrected.
    pub async fn create(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        runtime: &TrustedTeamSessionRuntime,
        expires_at_ms: u64,
    ) -> Result<u64, TeamServiceError> {
        let PreparedAssignment { key, payload, desired } =
            prepare_assignment(plan, broker, launch, runtime, expires_at_ms)?;
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a revoked assignment under a retained key history.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, &desired)
            }
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Create an exclusive assignment. Existing keys, deleted keys, and lost CAS conflict.
    pub async fn create_exclusive(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        runtime: &TrustedTeamSessionRuntime,
        expires_at_ms: u64,
    ) -> Result<u64, TeamServiceError> {
        let PreparedAssignment { key, payload, .. } = prepare_assignment(plan, broker, launch, runtime, expires_at_ms)?;
        if self.store.read(&key).await?.is_some() {
            return Err(TeamServiceError::Conflict);
        }
        // Revision zero excludes deleted keys too. A lost CAS or retained delete
        // history is Conflict; only a successful CAS revises ownership.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Remove the assignment only when the observed record still matches and the revision holds.
    pub async fn revoke(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        runtime: &TrustedTeamSessionRuntime,
        expected_revision: u64,
    ) -> Result<(), TeamServiceError> {
        runtime.validate()?;
        if expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = assignment_key(
            broker.as_str(),
            plan.namespace(),
            plan.session_id(),
            launch.attempt_id(),
        );
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != expected_revision {
            return Err(TeamServiceError::Conflict);
        }
        let stored = SessionAssignmentRecord::parse(&current.value)?;
        let expected = SessionAssignmentRecord::from_verified(plan, broker, launch, runtime, stored.expires_at_ms)?;
        if stored != expected {
            return Err(TeamServiceError::Conflict);
        }
        match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(
            self.store.bucket(),
            &key,
            Some(expected_revision),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Resolve the live, unexpired assignment for this Ready attempt and verify plan pins.
    pub(crate) async fn resolve(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
    ) -> Result<(u64, SessionAssignmentRecord), TeamServiceError> {
        let key = assignment_key(
            broker.as_str(),
            plan.namespace(),
            plan.session_id(),
            launch.attempt_id(),
        );
        let entry = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        let record = SessionAssignmentRecord::parse(&entry.value)?;
        if !record.matches_pins(plan, broker, launch) || record.is_expired(now_ms()?) {
            return Err(TeamServiceError::Denied);
        }
        Ok((entry.revision, record))
    }
}

pub(super) fn now_ms() -> Result<u64, TeamServiceError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| TeamServiceError::Unavailable)?;
    u64::try_from(now.as_millis()).map_err(|_| TeamServiceError::Unavailable)
}

struct PreparedAssignment {
    key: String,
    payload: Vec<u8>,
    desired: SessionAssignmentRecord,
}

fn prepare_assignment(
    plan: &impl VerifiedTeamSessionPlan,
    broker: &VerifiedBrokerAccount,
    launch: &ReadyAttemptPin,
    runtime: &TrustedTeamSessionRuntime,
    expires_at_ms: u64,
) -> Result<PreparedAssignment, TeamServiceError> {
    runtime.validate()?;
    let desired = SessionAssignmentRecord::from_verified(plan, broker, launch, runtime, expires_at_ms)?;
    if desired.is_expired(now_ms()?) {
        return Err(TeamServiceError::Denied);
    }
    let key = assignment_key(
        &desired.broker_account,
        &desired.namespace,
        &desired.session_id,
        &desired.attempt_id,
    );
    let payload = desired.encode()?;
    if payload.len() > VALUE_LIMIT {
        return Err(TeamServiceError::InvalidInput);
    }
    Ok(PreparedAssignment { key, payload, desired })
}

fn confirm(current: kv::Entry, desired: &SessionAssignmentRecord) -> Result<u64, TeamServiceError> {
    if &SessionAssignmentRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

pub(crate) fn assignment_key(broker: &str, namespace: &str, session: &str, attempt: &str) -> String {
    format!(
        "{}.{}.{}.{}",
        hex::encode(broker),
        hex::encode(namespace),
        hex::encode(session),
        hex::encode(attempt)
    )
}

#[cfg(test)]
mod tests;
