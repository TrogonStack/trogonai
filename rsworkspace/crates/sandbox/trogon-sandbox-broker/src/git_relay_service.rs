use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::num::NonZeroU32;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CredentialIssueRequest, CredentialScope, LeaseAttemptIdentity, LeaseId, PolicyFence, PullSecretId,
    ServiceAccountId, TenantId, darwin_git_relay_socket_name,
};
use trogon_sandbox_credential_broker::{
    CommittedPolicyStore, CredentialBroker, FenceMode, InProcessKey, NatsKvCommittedPolicies,
};

use crate::core::BrokerCore;
use crate::git_http_relay::GitHttpRelay;
use crate::git_relay_config::{GitRelayAuthorization, GitRelayConfig, WorkspaceGitGrants};

pub(crate) struct GitRelayService {
    directory: PathBuf,
    pub(crate) grants: Arc<WorkspaceGitGrants>,
    credentials: Arc<CredentialBroker>,
    policies: NatsKvCommittedPolicies,
    listeners: Mutex<HashMap<LeaseAttemptIdentity, Vec<RelayListener>>>,
    shutdown: CancellationToken,
    owner: File,
}

impl Drop for GitRelayService {
    fn drop(&mut self) {
        self.shutdown();
        if let Err(error) = self.owner.unlock() {
            tracing::warn!(%error, "release Git relay directory ownership");
        }
    }
}

struct RelayListener {
    path: PathBuf,
    cancel: CancellationToken,
}

impl Drop for RelayListener {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Err(error) = fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "remove private Git relay listener");
        }
    }
}

impl GitRelayService {
    pub(crate) async fn open(
        config: &Path,
        jetstream: &jetstream::Context,
        kms_key: InProcessKey,
        shutdown: CancellationToken,
    ) -> Result<Self> {
        let (directory, grants) = GitRelayConfig::load(config)?;
        let owner = open_socket_directory(&directory)?;
        let credentials =
            CredentialBroker::jetstream(jetstream.clone(), Arc::new(kms_key), FenceMode::Required).await?;
        let policies = NatsKvCommittedPolicies::new(NatsKvCommittedPolicies::open_bucket(jetstream).await?);
        Ok(Self {
            directory,
            grants: Arc::new(grants),
            credentials: Arc::new(credentials),
            policies,
            listeners: Mutex::default(),
            shutdown,
            owner,
        })
    }

    pub(crate) async fn restore_revision(
        &self,
        tenant: &TenantId,
        lease_id: &LeaseId,
        references: &HashSet<PullSecretId>,
    ) -> Result<Option<u64>> {
        Ok(self
            .policies
            .committed(tenant, lease_id)
            .await?
            .filter(|policy| policy.references == *references)
            .map(|policy| policy.revision))
    }

    pub(crate) fn listen(
        &self,
        core: &Arc<BrokerCore>,
        authorization: Vec<GitRelayAuthorization>,
        policy_revision: u64,
    ) -> Result<()> {
        let Some(attempt) = authorization.first().map(|grant| grant.binding.attempt.clone()) else {
            return Ok(());
        };
        let mut listeners = self.listeners.lock().unwrap_or_else(|error| error.into_inner());
        ensure!(!self.shutdown.is_cancelled(), "Git relay is shutting down");
        if listeners.contains_key(&attempt) {
            return Ok(());
        }
        let mut sockets = Vec::with_capacity(authorization.len());
        for grant in authorization {
            let binding = grant.binding;
            let path = self.directory.join(darwin_git_relay_socket_name(
                &binding.tenant,
                &binding.attempt,
                binding.operation,
            ));
            let request = CredentialIssueRequest {
                pull_secret_id: binding.reference.clone(),
                scope: CredentialScope::GitRepository {
                    repository: binding.repository.clone(),
                    operation: binding.operation,
                },
                ttl_seconds: NonZeroU32::MIN.saturating_add(59),
                requester: ServiceAccountId::new("darwin-git-relay"),
                fence: Some(PolicyFence {
                    lease_id: binding.attempt.lease_id.clone(),
                    policy_revision,
                }),
            };
            let router = GitHttpRelay::new_with_repository_ca(
                core.clone(),
                self.credentials.clone(),
                binding,
                request,
                grant.authentication,
                grant.repository_ca,
            )?
            .router();
            let listener = UnixListener::bind(&path).context("bind the private Git relay socket")?;
            let cancel = self.shutdown.child_token();
            let serve = cancel.clone();
            tokio::spawn(async move {
                if let Err(error) = axum::serve(listener, router)
                    .with_graceful_shutdown(serve.cancelled_owned())
                    .await
                {
                    tracing::warn!(%error, "serve private Git relay listener");
                }
            });
            sockets.push(RelayListener { path, cancel });
        }
        listeners.insert(attempt, sockets);
        Ok(())
    }

    pub(crate) fn stop_lease(&self, lease_id: &LeaseId) {
        self.listeners
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|attempt, _| attempt.lease_id != *lease_id);
    }

    pub(crate) fn shutdown(&self) {
        self.shutdown.cancel();
        self.listeners.lock().unwrap_or_else(|error| error.into_inner()).clear();
    }
}

fn open_socket_directory(directory: &Path) -> Result<File> {
    let metadata = fs::symlink_metadata(directory)?;
    // SAFETY: geteuid has no pointer arguments or preconditions.
    let owner = unsafe { libc::geteuid() };
    ensure!(
        directory.is_absolute()
            && directory.canonicalize()?.as_os_str() == directory.as_os_str()
            && metadata.file_type().is_dir()
            && metadata.uid() == owner
            && metadata.mode() & 0o777 == 0o700,
        "Git relay socket directory must be a canonical, owner-only directory"
    );
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(directory.join("owner.lock"))?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == owner && metadata.mode() & 0o777 == 0o600,
        "Git relay owner lock must be a private regular file"
    );
    lock.try_lock()
        .context("take exclusive Git relay directory ownership")?;
    for entry in directory.read_dir()? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".sock")) else {
            continue;
        };
        if stem.len() == 32 && stem.bytes().all(|byte| byte.is_ascii_hexdigit()) && entry.file_type()?.is_socket() {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[tokio::test]
    async fn socket_directory_admits_one_owner_and_cleans_only_stale_sockets() -> Result<()> {
        let directory = tempfile::tempdir_in(Path::new("/tmp").canonicalize()?)?;
        let path = directory.path();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        assert!(open_socket_directory(path).is_err());

        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        let stale = path.join("00000000000000000000000000000000.sock");
        let other = path.join("11111111111111111111111111111111.sock");
        drop(UnixListener::bind(&stale)?);
        fs::write(&other, b"fixture")?;
        let owner = open_socket_directory(path)?;
        assert!(!stale.exists());
        assert_eq!(fs::read(other)?, b"fixture");
        assert!(open_socket_directory(path).is_err());
        owner.unlock()?;
        drop(owner);
        open_socket_directory(path)?;
        Ok(())
    }
}
