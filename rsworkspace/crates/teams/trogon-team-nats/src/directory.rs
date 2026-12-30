//! Immutable Team mapping per collaboration reference, tenant and Project.

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_team_service::TeamServiceError;

use crate::{
    authority::Authority,
    constants::{DIRECTORY_VERSION, TEAM_DIRECTORY, VALUE_LIMIT},
    inventory_id::exact_id,
};

/// Trusted collaboration directory for resolving a connector reference to one Team.
///
/// Give the directory owner write access and Session and Team hosts read access.
pub struct TeamDirectory {
    store: Authority,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryRecord {
    version: u64,
    tenant_id: String,
    project_id: String,
    collaboration_ref: String,
    team_id: String,
}

impl TeamDirectory {
    /// Opens the native `TEAM_DIRECTORY` bucket and refuses an unsafe KV profile.
    ///
    /// Never creates or recreates the bucket.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_DIRECTORY).await?,
        })
    }

    /// Create or confirm the collaboration mapping. Exact same payload is idempotent.
    ///
    /// A different live mapping, or a revoked key under retained history, is
    /// refused. Revision-zero CAS prevents delete/recreate ABA resurrection.
    pub async fn register(
        &self,
        tenant: &str,
        project: &str,
        collaboration_ref: &str,
        team: &str,
    ) -> Result<u64, TeamServiceError> {
        let desired = DirectoryRecord::from_parts(tenant, project, collaboration_ref, team)?;
        let key = directory_key(tenant, project, collaboration_ref);
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a retired collaboration reference under retained history.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, &desired)
            }
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Remove the mapping only when the observed record still matches and the revision holds.
    pub async fn revoke(
        &self,
        tenant: &str,
        project: &str,
        collaboration_ref: &str,
        team: &str,
        revision: u64,
    ) -> Result<(), TeamServiceError> {
        if revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected = DirectoryRecord::from_parts(tenant, project, collaboration_ref, team)?;
        let key = directory_key(tenant, project, collaboration_ref);
        let Some(current) = self.store.read(&key).await? else {
            return Err(TeamServiceError::NotFound);
        };
        if current.revision != revision || DirectoryRecord::parse(&current.value)? != expected {
            return Err(TeamServiceError::Conflict);
        }
        match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(self.store.bucket(), &key, Some(revision))
            .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Resolve the live Team for an exact collaboration reference.
    ///
    /// Missing, revoked, mismatched, malformed, or out-of-scope mappings fail
    /// closed. A successful read returns the Team ID and the KV revision.
    pub async fn resolve(
        &self,
        tenant: &str,
        project: &str,
        collaboration_ref: &str,
    ) -> Result<(String, u64), TeamServiceError> {
        if !exact_id(tenant) || !exact_id(project) || !exact_id(collaboration_ref) {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = directory_key(tenant, project, collaboration_ref);
        let Some(entry) = self.store.read(&key).await? else {
            return Err(TeamServiceError::NotFound);
        };
        let record = DirectoryRecord::parse(&entry.value)?;
        if record.tenant_id != tenant || record.project_id != project || record.collaboration_ref != collaboration_ref {
            return Err(TeamServiceError::Denied);
        }
        Ok((record.team_id, entry.revision))
    }
}

impl DirectoryRecord {
    fn from_parts(tenant: &str, project: &str, collaboration_ref: &str, team: &str) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: DIRECTORY_VERSION,
            tenant_id: tenant.to_owned(),
            project_id: project.to_owned(),
            collaboration_ref: collaboration_ref.to_owned(),
            team_id: team.to_owned(),
        };
        record.validate()?;
        Ok(record)
    }

    fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        if bytes.trim_ascii_start().first() != Some(&b'{') {
            return Err(TeamServiceError::InvalidInput);
        }
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if self.version != DIRECTORY_VERSION
            || !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.collaboration_ref)
            || !exact_id(&self.team_id)
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}

fn confirm(current: kv::Entry, desired: &DirectoryRecord) -> Result<u64, TeamServiceError> {
    if &DirectoryRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

fn directory_key(tenant: &str, project: &str, collaboration_ref: &str) -> String {
    format!(
        "{}.{}.{}",
        hex::encode(tenant),
        hex::encode(project),
        hex::encode(collaboration_ref)
    )
}

#[cfg(test)]
mod tests;
