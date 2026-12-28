//! Session-owner publisher for trusted Team Session bindings (ADR 0116).

mod plan;
mod record;
mod runtime;

use async_nats::jetstream::{self, kv};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_team_service::TeamServiceError;

use crate::{
    authority::Authority,
    constants::{TEAM_SESSIONS, VALUE_LIMIT},
};
pub(crate) use record::SessionOwnerRecord;

pub use plan::VerifiedTeamSessionPlan;
pub use runtime::TrustedTeamSessionRuntime;

/// Publishes and revokes Session bindings in the protected `TEAM_SESSIONS` bucket.
pub struct TeamSessionPublisher {
    store: Authority,
}

impl TeamSessionPublisher {
    /// Opens the native `TEAM_SESSIONS` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_SESSIONS).await?,
        })
    }

    /// Create or confirm the caller's binding. Plan identity fields come only from `plan`.
    pub async fn publish(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        runtime: &TrustedTeamSessionRuntime,
    ) -> Result<u64, TeamServiceError> {
        runtime.validate()?;
        let desired = SessionOwnerRecord::from_verified(plan, runtime)?;
        let key = binding_key(&desired.tenant_id, &desired.caller_id);
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a revoked caller and expose its retained Peer history.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, &desired)
            }
            Err(_) => Err(TeamServiceError::Unavailable),
        }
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
        let key = binding_key(&expected.tenant_id, &expected.caller_id);
        let Some(current) = self.store.read(&key).await? else {
            return Err(TeamServiceError::NotFound);
        };
        if current.revision != expected_revision || SessionOwnerRecord::parse(&current.value)? != expected {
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
}

fn confirm(current: kv::Entry, desired: &SessionOwnerRecord) -> Result<u64, TeamServiceError> {
    if &SessionOwnerRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

pub(crate) fn binding_key(tenant: &str, caller: &str) -> String {
    format!("{}.{}", hex::encode(tenant), hex::encode(caller))
}

#[cfg(test)]
mod tests;
