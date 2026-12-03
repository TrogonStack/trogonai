use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use trogon_sandbox_contract::{
    GitCredentialOperation, GitRepositoryUrl, LeaseAttemptIdentity, PullSecretId, TenantId, WorkerId,
};
use trogon_sandbox_credential_broker::GitCredentialBinding;
use trogon_sandbox_workspace_slots::{PoolConfig, RepositoryId, RepositoryRemote, ReservationId, SlotPool};

use crate::git_http_relay::GitHttpAuthentication;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GitRelayConfig {
    pub(crate) socket_directory: PathBuf,
    grants: Vec<WorkspaceGitGrant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceGitGrant {
    tenant: TenantId,
    worker: WorkerId,
    pool_config: PathBuf,
    repository_id: RepositoryId,
    repository: GitRepositoryUrl,
    repository_ca_file: Option<PathBuf>,
    fetch: Option<OperationGrant>,
    push: Option<OperationGrant>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct OperationGrant {
    reference: PullSecretId,
    authentication: GitHttpAuthentication,
}

pub(crate) struct WorkspaceGitGrants(Vec<ApprovedGitPool>);

struct ApprovedGitPool {
    grant: WorkspaceGitGrant,
    pool: SlotPool,
    repository_ca: Option<reqwest::Certificate>,
}

#[derive(Clone)]
pub(crate) struct GitRelayAuthorization {
    pub(crate) binding: GitCredentialBinding,
    pub(crate) authentication: GitHttpAuthentication,
    pub(crate) repository_ca: Option<reqwest::Certificate>,
}

impl GitRelayConfig {
    pub(crate) fn load(path: &Path) -> Result<(PathBuf, WorkspaceGitGrants)> {
        let config: Self = serde_json::from_reader(File::open(path)?).context("read Git relay configuration")?;
        let mut configured_grants = BTreeSet::new();
        let mut pools = Vec::with_capacity(config.grants.len());
        ensure!(!config.grants.is_empty(), "Git relay configuration has no grants");
        for grant in config.grants {
            ensure!(
                grant.fetch.is_some() || grant.push.is_some(),
                "Git relay grant has no operation"
            );
            if let (Some(fetch), Some(push)) = (&grant.fetch, &grant.push) {
                ensure!(
                    fetch.reference != push.reference,
                    "Git fetch and push require separate credentials"
                );
            }
            let pool: PoolConfig = serde_json::from_reader(File::open(&grant.pool_config)?)
                .context("read Git relay workspace pool configuration")?;
            let expected: RepositoryRemote = grant.repository.as_str().parse()?;
            ensure!(
                pool.repositories.get(&grant.repository_id) == Some(&expected),
                "Git relay repository does not match the workspace pool"
            );
            ensure!(
                configured_grants.insert((
                    grant.tenant.as_str().to_string(),
                    grant.worker.as_str().to_string(),
                    pool.root.clone(),
                    grant.repository_id.clone(),
                )),
                "Git relay has duplicate grants for the same workspace repository"
            );
            let repository_ca = grant
                .repository_ca_file
                .as_deref()
                .map(|file| {
                    let pem = fs::read(file).context("read the Git repository CA file")?;
                    reqwest::Certificate::from_pem(&pem).context("read the Git repository CA")
                })
                .transpose()?;
            pools.push(ApprovedGitPool {
                grant,
                pool: SlotPool::open(pool)?,
                repository_ca,
            });
        }
        Ok((config.socket_directory, WorkspaceGitGrants(pools)))
    }
}

impl WorkspaceGitGrants {
    pub(crate) fn authorize(
        &self,
        tenant: &TenantId,
        attempt: &LeaseAttemptIdentity,
        slot: &Path,
        reservation: ReservationId,
    ) -> Result<Vec<GitRelayAuthorization>> {
        for ApprovedGitPool {
            grant,
            pool,
            repository_ca,
        } in &self.0
        {
            if grant.tenant != *tenant || grant.worker != attempt.target.worker_id {
                continue;
            }
            if !pool.matches_workspace_reservation(
                slot,
                reservation,
                &grant.repository_id,
                grant.repository.as_str(),
            )? {
                continue;
            }
            return Ok([
                (GitCredentialOperation::Fetch, grant.fetch.as_ref()),
                (GitCredentialOperation::Push, grant.push.as_ref()),
            ]
            .into_iter()
            .filter_map(|(operation, scope)| {
                scope.map(|scope| GitRelayAuthorization {
                    binding: GitCredentialBinding {
                        tenant: tenant.clone(),
                        attempt: attempt.clone(),
                        repository: grant.repository.clone(),
                        reference: scope.reference.clone(),
                        operation,
                    },
                    authentication: scope.authentication.clone(),
                    repository_ca: repository_ca.clone(),
                })
            })
            .collect());
        }
        Ok(Vec::new())
    }
}
