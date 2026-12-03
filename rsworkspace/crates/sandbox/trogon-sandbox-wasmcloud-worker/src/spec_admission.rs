use trogon_sandbox_contract::{BootMode, NetworkPolicy, SandboxImage, SandboxSpec, WorkspaceSource};

use crate::{AdmittedSpec, GuestRegistryPolicy, SpecAdmissionError};

/// Refuses every spec field the wasmCloud worker cannot honour, instead of silently ignoring it.
///
/// Accepted: a registry image, an empty workspace, env, `cpu_seconds`, `memory_mib`, and an unset or
/// deny-all network policy. Everything else that asks for a capability is refused.
pub struct SpecAdmission;

impl SpecAdmission {
    pub fn admit(spec: &SandboxSpec) -> Result<AdmittedSpec, SpecAdmissionError> {
        Self::with_registries(spec, &GuestRegistryPolicy::default())
    }

    pub(crate) fn with_registries(
        spec: &SandboxSpec,
        policy: &GuestRegistryPolicy,
    ) -> Result<AdmittedSpec, SpecAdmissionError> {
        let SandboxImage::Registry { reference, pull_secret } = spec.image() else {
            return Err(SpecAdmissionError::UnsupportedImage);
        };
        if pull_secret.is_some() {
            return Err(SpecAdmissionError::PullSecret);
        }
        policy.check(&reference.registry)?;
        if !matches!(spec.workspace(), WorkspaceSource::Empty(_)) {
            return Err(SpecAdmissionError::Workspace);
        }
        if let Some(grant) = spec.wasi_capabilities() {
            if !grant.preopens.is_empty() {
                return Err(SpecAdmissionError::Preopens);
            }
            if !grant.allowed_egress.is_empty() {
                return Err(SpecAdmissionError::AllowedEgress);
            }
        }
        if !spec.mounts().is_empty() {
            return Err(SpecAdmissionError::Mounts);
        }
        if !spec.drives().is_empty() {
            return Err(SpecAdmissionError::Drives);
        }
        if !spec.exposed_ports().is_empty() {
            return Err(SpecAdmissionError::ExposedPorts);
        }
        if spec.boot_mode() != BootMode::EntrypointDefault {
            return Err(SpecAdmissionError::BootOverride);
        }
        if !spec.secret_bindings().is_empty() {
            return Err(SpecAdmissionError::Secrets);
        }
        if spec.snapshot_out().is_some() {
            return Err(SpecAdmissionError::Snapshots);
        }
        if !matches!(spec.network_policy(), None | Some(NetworkPolicy::DenyAll)) {
            return Err(SpecAdmissionError::Network);
        }
        if !spec.platform().is_default() {
            return Err(SpecAdmissionError::Platform);
        }
        if spec.vcpu_millis().is_some() {
            return Err(SpecAdmissionError::VcpuMillis);
        }
        if spec.disk_mib().is_some() {
            return Err(SpecAdmissionError::DiskMib);
        }
        if spec.working_dir().is_some() {
            return Err(SpecAdmissionError::WorkingDir);
        }
        if spec.user().is_some() {
            return Err(SpecAdmissionError::User);
        }
        if spec.privileged().is_granted() {
            return Err(SpecAdmissionError::Privileged);
        }
        if spec.fs_policy().is_some() {
            return Err(SpecAdmissionError::FsPolicy);
        }
        Ok(AdmittedSpec {
            image: reference.clone(),
            env: spec.env().clone(),
            memory_mib: spec.memory_mib(),
            cpu_seconds: spec.cpu_seconds(),
        })
    }
}

#[cfg(test)]
mod tests;
