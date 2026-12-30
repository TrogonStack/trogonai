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

/// Live non-exclusive assignment facts for one Ready attempt.
///
/// Carries only the trusted runtime identity plus the inventory revision and
/// expiry. Raw assignment records stay crate-private.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreissuedTeamSessionAssignment {
    runtime: TrustedTeamSessionRuntime,
    pub(super) revision: u64,
    pub(super) expires_at_ms: u64,
}

impl PreissuedTeamSessionAssignment {
    pub fn runtime(&self) -> &TrustedTeamSessionRuntime {
        &self.runtime
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }
}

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
        let desired = SessionAssignmentRecord::from_verified(plan, broker, launch, runtime, expires_at_ms)?;
        self.insert(desired).await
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
        let desired = SessionAssignmentRecord::from_verified(plan, broker, launch, runtime, expires_at_ms)?;
        self.insert(desired.into_exclusive()).await
    }

    async fn insert(&self, desired: SessionAssignmentRecord) -> Result<u64, TeamServiceError> {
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
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero also excludes retained delete markers.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                if desired.is_exclusive() {
                    return Err(TeamServiceError::Conflict);
                }
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, &desired)
            }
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
        let expected = if stored.is_exclusive() {
            expected.into_exclusive()
        } else {
            expected
        };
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

    /// Read a live non-exclusive pre-issued assignment for this Ready attempt.
    ///
    /// Missing, tombstoned, mismatched, expired, and exclusive inventory deny.
    /// Only an authenticated Session owner should call this with verified pins.
    pub async fn read_nonexclusive(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
    ) -> Result<PreissuedTeamSessionAssignment, TeamServiceError> {
        let (revision, record) = self.resolve(plan, broker, launch).await?;
        if record.is_exclusive() {
            return Err(TeamServiceError::Denied);
        }
        let runtime = record.runtime();
        runtime.validate()?;
        Ok(PreissuedTeamSessionAssignment {
            runtime,
            revision,
            expires_at_ms: record.expires_at_ms,
        })
    }
}

pub(super) fn now_ms() -> Result<u64, TeamServiceError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| TeamServiceError::Unavailable)?;
    u64::try_from(now.as_millis()).map_err(|_| TeamServiceError::Unavailable)
}

fn confirm(current: kv::Entry, desired: &SessionAssignmentRecord) -> Result<u64, TeamServiceError> {
    if desired.is_exclusive() {
        return Err(TeamServiceError::Conflict);
    }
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
