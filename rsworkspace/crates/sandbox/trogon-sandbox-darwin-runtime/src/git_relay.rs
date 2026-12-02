use std::fs;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::PathBuf;

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{
    GitCredentialOperation, GuestGitRelayGrant, LeaseAttemptIdentity, TenantId, darwin_git_relay_socket_name,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitRelay {
    pub tenant: TenantId,
    pub socket_root: PathBuf,
}

impl GitRelay {
    pub(crate) fn resolve_root(&mut self) -> Result<()> {
        ensure!(self.socket_root.is_absolute(), "Git relay socket root must be absolute");
        self.socket_root = self
            .socket_root
            .canonicalize()
            .context("resolve Git relay socket root")?;
        self.check_root()
    }

    fn check_root(&self) -> Result<()> {
        let metadata = fs::symlink_metadata(&self.socket_root).context("inspect Git relay socket root")?;
        ensure!(
            metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o777 == 0o700,
            "Git relay socket root must be an owned mode 0700 directory"
        );
        Ok(())
    }

    pub(crate) fn grant(&self) -> GuestGitRelayGrant {
        GuestGitRelayGrant::for_tenant(&self.tenant)
    }

    pub(crate) fn socket(
        &self,
        tenant: &TenantId,
        attempt: &LeaseAttemptIdentity,
        operation: GitCredentialOperation,
    ) -> Result<PathBuf> {
        ensure!(
            &self.tenant == tenant,
            "Git relay tenant does not match the worker grant"
        );
        ensure!(
            attempt.target.epoch.is_some(),
            "Git relay requires a signed assignment epoch"
        );
        self.check_root()?;
        let socket = self
            .socket_root
            .join(darwin_git_relay_socket_name(tenant, attempt, operation));
        let metadata = fs::symlink_metadata(&socket).context("the exact Git relay listener is not registered")?;
        ensure!(
            metadata.file_type().is_socket() && metadata.uid() == unsafe { libc::geteuid() },
            "the exact Git relay listener is not an owned Unix socket"
        );
        Ok(socket)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;

    use trogon_sandbox_contract::{DispatchAttemptId, DispatchTarget, LeaseEpoch, LeaseId, ProviderKind, WorkerId};

    use super::*;

    #[test]
    fn only_the_exact_tenant_attempt_epoch_and_operation_resolve() -> Result<()> {
        let directory = tempfile::tempdir_in("/tmp")?;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
        let tenant = TenantId::new("git-tenant")?;
        let mut relay = GitRelay {
            tenant: tenant.clone(),
            socket_root: directory.path().to_path_buf(),
        };
        relay.resolve_root()?;
        let attempt = LeaseAttemptIdentity {
            lease_id: LeaseId::new("git-lease"),
            provider: ProviderKind::DarwinVm,
            target: DispatchTarget {
                worker_id: WorkerId::new("git-worker")?,
                attempt_id: DispatchAttemptId::new("git-attempt")?,
                epoch: Some(LeaseEpoch::FIRST),
            },
        };
        let fetch = GitCredentialOperation::Fetch;
        let fetch_path = relay
            .socket_root
            .join(darwin_git_relay_socket_name(&tenant, &attempt, fetch));
        let _listener = UnixListener::bind(&fetch_path)?;
        assert_eq!(relay.socket(&tenant, &attempt, fetch)?, fetch_path);
        assert!(relay.socket(&TenantId::new("other-tenant")?, &attempt, fetch).is_err());
        assert!(relay.socket(&tenant, &attempt, GitCredentialOperation::Push).is_err());
        let mut other_attempt = attempt.clone();
        other_attempt.target.attempt_id = DispatchAttemptId::new("other-attempt")?;
        assert!(relay.socket(&tenant, &other_attempt, fetch).is_err());
        let mut other_epoch = attempt.clone();
        other_epoch.target.epoch = Some(LeaseEpoch::new(2)?);
        assert!(relay.socket(&tenant, &other_epoch, fetch).is_err());
        other_epoch.target.epoch = None;
        assert!(relay.socket(&tenant, &other_epoch, fetch).is_err());
        fs::set_permissions(&relay.socket_root, fs::Permissions::from_mode(0o755))?;
        assert!(relay.socket(&tenant, &attempt, fetch).is_err());
        Ok(())
    }
}
