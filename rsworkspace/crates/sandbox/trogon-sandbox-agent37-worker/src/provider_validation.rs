use trogon_sandbox_contract::{
    LeasePersistence, LeasePrewarm, LeaseRequest, NetworkPolicy, PrivilegedAccess, SandboxImage, WorkspaceSource,
};

use crate::Agent37Provider;
use crate::Agent37ProviderError;
use crate::check::ensure;

impl Agent37Provider {
    /// Refuses everything this worker cannot honor, so a lease never starts with options it would ignore. It
    /// returns the `network` value the instance is created with, when the policy is not the default.
    pub(crate) fn validate_lease(&self, request: &LeaseRequest) -> Result<Option<&'static str>, Agent37ProviderError> {
        let spec = &request.spec;
        self.check_image(spec.image())?;
        trogon_sandbox_protocol::reject_unsupported_vault_binding(
            spec,
            &crate::profile::capability_profile(&self.config),
        )?;
        ensure(
            spec.privileged() == PrivilegedAccess::Denied,
            Agent37ProviderError::Rejected("privileged access is unavailable on Agent37"),
        )?;
        ensure(
            matches!(spec.workspace(), WorkspaceSource::Empty(_))
                && spec.mounts().is_empty()
                && spec.drives().is_empty(),
            Agent37ProviderError::Rejected("workspace sources, remote mounts and drives are unavailable on Agent37"),
        )?;
        let network = match spec.network_policy() {
            None | Some(NetworkPolicy::AllowAll) => None,
            Some(NetworkPolicy::DenyAll) => Some("deny-all"),
            Some(_) => {
                return Err(Agent37ProviderError::Rejected(
                    "only allow-all and deny-all network policies are available on Agent37",
                ));
            }
        };
        ensure(
            spec.fs_policy().is_none_or(|policy| policy.is_empty())
                && spec.secret_bindings().is_empty()
                && spec.platform().is_default()
                && spec.user().is_none(),
            Agent37ProviderError::Rejected(
                "filesystem policy, secret bindings, platform and user options are unavailable",
            ),
        )?;
        ensure(
            spec.disk_mib().is_none(),
            Agent37ProviderError::Rejected("a disk size cannot be requested on Agent37"),
        )?;
        ensure(
            request.ttl_seconds > 0
                && request.persistent == LeasePersistence::Ephemeral
                && request.prewarm == LeasePrewarm::Regular,
            Agent37ProviderError::Rejected("lease must be ephemeral, not prewarmed and have a ttl"),
        )?;
        if let Some(cwd) = spec.working_dir() {
            ensure(
                cwd.starts_with('/') && cwd != "/" && !cwd.contains('\0'),
                Agent37ProviderError::Rejected("working directory must be an absolute path below the root"),
            )?;
        }
        Ok(network)
    }

    fn check_image(&self, image: &SandboxImage) -> Result<(), Agent37ProviderError> {
        match image {
            SandboxImage::Registry { reference, .. }
                if reference.allowlist_string() == self.config.template.as_str() =>
            {
                Ok(())
            }
            SandboxImage::NativeSnapshot { .. } => Err(Agent37ProviderError::Rejected(
                "native snapshot restore is unavailable on Agent37",
            )),
            _ => Err(Agent37ProviderError::Rejected(
                "the image is not the template this worker serves",
            )),
        }
    }
}
