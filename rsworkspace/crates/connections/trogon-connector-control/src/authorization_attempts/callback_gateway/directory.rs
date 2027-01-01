//! Authoritative attempt-id to custody-project routing.
//!
//! Signed state names only the attempt. The callback edge must find the
//! project that owns the attempt stream before it can load and claim it. The
//! consent/begin dispatcher registers the mapping before it returns a redirect;
//! the callback only reads it. The bucket is a protected connections-service
//! resource, and the loaded attempt still has to prove the same parent.

use std::collections::BTreeMap;

use async_nats::jetstream::kv;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::constants::{MAX_ATTEMPT_ID_LEN, MAX_PROJECT_ID_LEN};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttemptDirectoryError {
    #[error("attempt directory is unavailable: {0}")]
    Unavailable(String),
    #[error("attempt is already routed to another project")]
    Conflict,
    #[error("attempt directory record is invalid")]
    InvalidRecord,
    #[error("attempt id is invalid")]
    InvalidAttempt,
    #[error("tenant account id is invalid")]
    InvalidTenant,
    #[error("project parent is invalid")]
    InvalidParent,
}

/// Resolves the custody project for a verified attempt id.
pub trait AttemptProjectDirectory {
    type Error: std::error::Error + Send + Sync + 'static;

    fn lookup(
        &self,
        tenant_account_id: &str,
        attempt_id: &str,
    ) -> impl Future<Output = Result<Option<types::ProjectResourceParent>, Self::Error>> + Send;
}

/// NATS KV-backed attempt directory. Keys are hex-encoded attempt ids so an
/// opaque id can never become a subject token.
#[derive(Clone)]
pub struct KvAttemptProjectDirectory {
    bucket: kv::Store,
}

impl KvAttemptProjectDirectory {
    pub const fn new(bucket: kv::Store) -> Self {
        Self { bucket }
    }

    /// Records the attempt's custody project. Repeating the same registration
    /// is idempotent; a different project is a conflict.
    pub async fn register(
        &self,
        tenant_account_id: &str,
        attempt_id: &str,
        parent: &types::ProjectResourceParent,
    ) -> Result<(), AttemptDirectoryError> {
        let key = attempt_key(tenant_account_id, attempt_id)?;
        let value = project_id(parent)?.as_bytes().to_vec();
        match self.bucket.create(key.clone(), value.clone().into()).await {
            Ok(_) => Ok(()),
            Err(create_error) => match self.bucket.get(key).await {
                Ok(Some(existing)) if existing.as_ref() == value.as_slice() => Ok(()),
                Ok(Some(_)) => Err(AttemptDirectoryError::Conflict),
                Ok(None) => Err(AttemptDirectoryError::Unavailable(create_error.to_string())),
                Err(error) => Err(AttemptDirectoryError::Unavailable(error.to_string())),
            },
        }
    }

    pub async fn forget(&self, tenant_account_id: &str, attempt_id: &str) -> Result<(), AttemptDirectoryError> {
        let key = attempt_key(tenant_account_id, attempt_id)?;
        self.bucket
            .delete(key)
            .await
            .map_err(|error| AttemptDirectoryError::Unavailable(error.to_string()))
    }
}

impl AttemptProjectDirectory for KvAttemptProjectDirectory {
    type Error = AttemptDirectoryError;

    async fn lookup(
        &self,
        tenant_account_id: &str,
        attempt_id: &str,
    ) -> Result<Option<types::ProjectResourceParent>, Self::Error> {
        let key = attempt_key(tenant_account_id, attempt_id)?;
        let Some(value) = self
            .bucket
            .get(key)
            .await
            .map_err(|error| AttemptDirectoryError::Unavailable(error.to_string()))?
        else {
            return Ok(None);
        };
        let project = std::str::from_utf8(&value).map_err(|_| AttemptDirectoryError::InvalidRecord)?;
        if project.is_empty() || project.len() > MAX_PROJECT_ID_LEN || has_control(project) {
            return Err(AttemptDirectoryError::InvalidRecord);
        }
        Ok(Some(types::ProjectResourceParent {
            project_id: ProjectId {
                value: project.to_owned(),
            }
            .into(),
        }))
    }
}

/// Fixed directory for a composition root that owns a closed project set.
#[derive(Clone, Debug, Default)]
pub struct StaticAttemptProjectDirectory {
    entries: BTreeMap<(String, String), types::ProjectResourceParent>,
}

impl StaticAttemptProjectDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &mut self,
        tenant_account_id: impl Into<String>,
        attempt_id: impl Into<String>,
        parent: types::ProjectResourceParent,
    ) -> Result<(), AttemptDirectoryError> {
        let tenant_account_id = tenant_account_id.into();
        let attempt_id = attempt_id.into();
        validate_tenant(&tenant_account_id)?;
        validate_attempt_id(&attempt_id)?;
        project_id(&parent)?;
        self.entries.insert((tenant_account_id, attempt_id), parent);
        Ok(())
    }
}

impl AttemptProjectDirectory for StaticAttemptProjectDirectory {
    type Error = AttemptDirectoryError;

    async fn lookup(
        &self,
        tenant_account_id: &str,
        attempt_id: &str,
    ) -> Result<Option<types::ProjectResourceParent>, Self::Error> {
        validate_tenant(tenant_account_id)?;
        validate_attempt_id(attempt_id)?;
        Ok(self
            .entries
            .get(&(tenant_account_id.to_owned(), attempt_id.to_owned()))
            .cloned())
    }
}

fn attempt_key(tenant_account_id: &str, attempt_id: &str) -> Result<String, AttemptDirectoryError> {
    validate_tenant(tenant_account_id)?;
    validate_attempt_id(attempt_id)?;
    Ok(format!(
        "{}.{}",
        hex::encode(tenant_account_id),
        hex::encode(attempt_id)
    ))
}

fn validate_attempt_id(attempt_id: &str) -> Result<(), AttemptDirectoryError> {
    if attempt_id.is_empty() || attempt_id.len() > MAX_ATTEMPT_ID_LEN || has_control(attempt_id) {
        return Err(AttemptDirectoryError::InvalidAttempt);
    }
    Ok(())
}

pub(crate) fn validate_tenant(tenant_account_id: &str) -> Result<(), AttemptDirectoryError> {
    if tenant_account_id.is_empty() || tenant_account_id.len() > MAX_ATTEMPT_ID_LEN || has_control(tenant_account_id) {
        return Err(AttemptDirectoryError::InvalidTenant);
    }
    Ok(())
}

fn project_id(parent: &types::ProjectResourceParent) -> Result<&str, AttemptDirectoryError> {
    parent
        .project_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty() && id.len() <= MAX_PROJECT_ID_LEN && !has_control(id))
        .ok_or(AttemptDirectoryError::InvalidParent)
}

fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}
