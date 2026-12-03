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
mod tests;
