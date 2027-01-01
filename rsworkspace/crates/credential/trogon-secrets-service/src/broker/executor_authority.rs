//! Durable executor registration authority for broker admission and custody.
//!
//! Transport admission can resolve a registration from the authenticated
//! [`ReleaseCaller`]. Committed custody cannot: durable acceptance retains
//! only tenant, execution project and principal. This adapter answers both
//! reads from one authoritative owner so the transport and custody paths
//! cannot select different registrations.
//!
//! # Owner boundary
//!
//! [`ExecutorRegistrationOwner`] is the production ownership boundary. An
//! implementation must read the current complete registration, return `None`
//! for an unknown or withdrawn executor, and never derive any field from a
//! request. Every read must observe the current revision and recovery fence;
//! there is no cache, renewal or fallback in this adapter.
//! The owner must keep revisions and recovery fences monotonic across
//! renewal, withdrawal and restore. A withdrawn registration must not
//! reappear under the same revision, fence and reply key; that rollback
//! protection cannot live only in this stateless adapter's process memory.
//!
use std::collections::BTreeSet;
use std::future::Future;
use std::time::SystemTime;

use sha2::{Digest as _, Sha256};
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{PrincipalId, ProjectResourceParent};
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionRecipient, AcquisitionRef};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::admission::{AdmissionError, ExecutorRegistration, ExecutorRegistry};
use super::custody_admission::{CustodyExecutorAuthority, CustodyExecutorQuery, DurableExecutor};
use super::ports::TenantDirectory;
use crate::broker_material::{RecipientError, RecipientKeySource, RegisteredRecipient};
use crate::{ReleaseCaller, RequesterXkey, TenantAccount};

pub mod history;
pub mod jetstream;
pub mod provisioning;

/// The durable identity of one executor registration.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecutorRegistrationKey {
    pub tenant_id: NodeId,
    pub principal_id: PrincipalId,
}

/// The execution projects one registration covers.
///
/// There is no implicit all-project value. `AllProjects` must be selected
/// explicitly by the authoritative owner; an empty `Only` list is invalid.
#[derive(Clone, Debug, PartialEq)]
pub enum ExecutorProjectScope {
    AllProjects,
    Only(Vec<ProjectId>),
}

/// The current authoritative registration of one executor.
///
/// `tenant_account` is the authenticated account that admitted the original
/// executor. `reply_xkey` is the public key bound by that registration. The
/// adapter derives the acceptance fingerprint from this key rather than
/// accepting a separately supplied digest.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthoritativeExecutorRegistration {
    pub tenant_id: NodeId,
    pub tenant_account: TenantAccount,
    pub principal_id: PrincipalId,
    pub registration_revision: u64,
    pub recovery_fence: u64,
    pub reply_xkey: RequesterXkey,
    pub project_scope: ExecutorProjectScope,
    pub issued_at: SystemTime,
    pub expires_at: SystemTime,
}

/// Why the authoritative registration owner could not answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExecutorRegistrationOwnerError {
    #[error("the authoritative executor registration owner is unavailable")]
    Unavailable,
}

/// Reads the current authoritative registration by durable identity.
///
/// A withdrawal is `Ok(None)`. A source that cannot answer is
/// [`ExecutorRegistrationOwnerError::Unavailable`], never an empty allow.
pub trait ExecutorRegistrationOwner: Send + Sync {
    fn current(
        &self,
        key: ExecutorRegistrationKey,
    ) -> impl Future<Output = Result<Option<AuthoritativeExecutorRegistration>, ExecutorRegistrationOwnerError>> + Send;
}

/// Adapts one authoritative registration owner to both broker admission
/// traits.
#[derive(Clone)]
pub struct ExecutorRegistrationAuthority<O, T, C = SystemClock> {
    owner: O,
    tenants: T,
    clock: C,
}

impl<O, T> ExecutorRegistrationAuthority<O, T, SystemClock> {
    pub fn new(owner: O, tenants: T) -> Self {
        Self {
            owner,
            tenants,
            clock: SystemClock,
        }
    }
}

impl<O, T, C> ExecutorRegistrationAuthority<O, T, C> {
    pub fn with_clock(owner: O, tenants: T, clock: C) -> Self {
        Self { owner, tenants, clock }
    }

    pub fn owner(&self) -> &O {
        &self.owner
    }

    pub fn tenants(&self) -> &T {
        &self.tenants
    }
}

impl<O, T, C> ExecutorRegistrationAuthority<O, T, C>
where
    O: ExecutorRegistrationOwner,
    T: TenantDirectory,
    C: EpochClock,
{
    async fn resolve_key(
        &self,
        key: &ExecutorRegistrationKey,
        project: Option<&ProjectResourceParent>,
    ) -> Result<(DurableExecutor, RequesterXkey), AdmissionError> {
        if key.tenant_id.value.is_empty() || key.principal_id.value.is_empty() {
            return Err(denied());
        }
        let record = self
            .owner
            .current(key.clone())
            .await
            .map_err(|_| AdmissionError::Unavailable)?
            .ok_or_else(denied)?;
        let registration = self.observe_registration(&record, key, project)?;
        let tenant_node = self
            .tenants
            .tenant_node(&record.tenant_account)
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        if tenant_node != key.tenant_id {
            return Err(denied());
        }
        Ok((
            DurableExecutor {
                registration,
                tenant_account: record.tenant_account,
            },
            record.reply_xkey,
        ))
    }

    fn observe_registration(
        &self,
        record: &AuthoritativeExecutorRegistration,
        key: &ExecutorRegistrationKey,
        project: Option<&ProjectResourceParent>,
    ) -> Result<ExecutorRegistration, AdmissionError> {
        if record.tenant_id != key.tenant_id
            || record.principal_id != key.principal_id
            || record.registration_revision == 0
            || record.recovery_fence == 0
        {
            return Err(denied());
        }
        let now = self.clock.system_time();
        if record.issued_at >= record.expires_at || now < record.issued_at || now >= record.expires_at {
            return Err(denied());
        }
        let project_scope = self.project_scope(&record.project_scope)?;
        if let Some(project) = project {
            let project_id = project.project_id.as_option().ok_or_else(denied)?;
            if project_id.value.is_empty() || !scope_allows(&record.project_scope, project_id) {
                return Err(denied());
            }
        }
        Ok(ExecutorRegistration {
            tenant_id: record.tenant_id.clone(),
            principal_id: record.principal_id.clone(),
            registration_revision: record.registration_revision,
            recovery_fence: record.recovery_fence,
            reply_key_sha256: Sha256::digest(record.reply_xkey.as_str().as_bytes()).to_vec(),
            project_scope,
            expires_at: Some(record.expires_at),
        })
    }

    fn project_scope(&self, scope: &ExecutorProjectScope) -> Result<Vec<String>, AdmissionError> {
        match scope {
            ExecutorProjectScope::AllProjects => Ok(Vec::new()),
            ExecutorProjectScope::Only(projects) => {
                if projects.is_empty() {
                    return Err(denied());
                }
                let mut seen = BTreeSet::new();
                let mut values = Vec::with_capacity(projects.len());
                for project in projects {
                    if project.value.is_empty() || !seen.insert(project.value.clone()) {
                        return Err(denied());
                    }
                    values.push(project.value.clone());
                }
                Ok(values)
            }
        }
    }
}

impl<O, T, C> CustodyExecutorAuthority for ExecutorRegistrationAuthority<O, T, C>
where
    O: ExecutorRegistrationOwner,
    T: TenantDirectory,
    C: EpochClock,
{
    async fn resolve(&self, query: CustodyExecutorQuery) -> Result<DurableExecutor, AdmissionError> {
        let CustodyExecutorQuery {
            tenant_id,
            project,
            principal_id,
        } = query;
        if project
            .project_id
            .as_option()
            .is_none_or(|project| project.value.is_empty())
        {
            return Err(denied());
        }
        self.resolve_key(
            &ExecutorRegistrationKey {
                tenant_id,
                principal_id,
            },
            Some(&project),
        )
        .await
        .map(|(executor, _)| executor)
    }
}

impl<O, T, C> ExecutorRegistry for ExecutorRegistrationAuthority<O, T, C>
where
    O: ExecutorRegistrationOwner,
    T: TenantDirectory,
    C: EpochClock,
{
    async fn registration(&self, caller: &ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
        let tenant_id = self
            .tenants
            .tenant_node(caller.tenant())
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        let key = ExecutorRegistrationKey {
            tenant_id,
            principal_id: PrincipalId {
                value: caller.runtime_service().as_str().to_owned(),
            },
        };
        let (executor, _) = self.resolve_key(&key, None).await?;
        if &executor.tenant_account != caller.tenant() {
            return Err(denied());
        }
        Ok(executor.registration)
    }
}

impl<O, T, C> RecipientKeySource for ExecutorRegistrationAuthority<O, T, C>
where
    O: ExecutorRegistrationOwner,
    T: TenantDirectory,
    C: EpochClock,
{
    async fn resolve_recipient(
        &self,
        acquisition: &AcquisitionRef,
        recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        let key = ExecutorRegistrationKey {
            tenant_id: acquisition
                .tenant_id
                .as_option()
                .cloned()
                .ok_or(RecipientError::NotFound)?,
            principal_id: recipient
                .principal_id
                .as_option()
                .cloned()
                .ok_or(RecipientError::NotFound)?,
        };
        let project = acquisition
            .resource_parent
            .as_option()
            .ok_or(RecipientError::NotFound)?;
        let (executor, xkey) = self
            .resolve_key(&key, Some(project))
            .await
            .map_err(|error| match error {
                AdmissionError::Unavailable => RecipientError::Unavailable,
                _ => RecipientError::NotFound,
            })?;
        let registration = executor.registration;
        if registration.registration_revision != recipient.registration_revision
            || registration.recovery_fence != recipient.recovery_fence
            || registration.reply_key_sha256 != recipient.reply_key_sha256
        {
            return Err(RecipientError::NotFound);
        }
        Ok(RegisteredRecipient {
            principal_id: registration.principal_id,
            registration_revision: registration.registration_revision,
            recovery_fence: registration.recovery_fence,
            xkey,
        })
    }
}

fn scope_allows(scope: &ExecutorProjectScope, project: &ProjectId) -> bool {
    match scope {
        ExecutorProjectScope::AllProjects => true,
        ExecutorProjectScope::Only(projects) => {
            !projects.is_empty() && projects.iter().any(|candidate| candidate == project)
        }
    }
}

fn denied() -> AdmissionError {
    AdmissionError::Denied("executor registration")
}

#[cfg(test)]
mod tests;
