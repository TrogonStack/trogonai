use trogon_sandbox_contract::{SandboxSpec, WorkspaceSource};

use super::SubstrateError;

/// The worker's own copy of the broker's pre-dispatch checks.
///
/// Duplicated on purpose. The broker rejects these as `InvalidSpec`, which is what a tenant
/// should see; by the time a spec reaches here a rejection can only surface as a backend
/// error. That makes this the wrong place to *report* the problem but the right place to
/// stop it, because a worker that trusts its input has no defence against a broker bug.
pub(super) fn validate_spec(spec: &SandboxSpec) -> Result<(), SubstrateError> {
    trogon_sandbox_protocol::reject_unsupported_device(spec, &crate::profile::PROFILE)
        .map_err(|error| SubstrateError::InvalidSpec(error.to_string()))?;
    if spec.vcpu_millis().is_some() {
        return Err(SubstrateError::InvalidSpec(
            "vcpu_millis is unsupported by the substrate worker; actor CPU capacity is configured by the operator"
                .into(),
        ));
    }
    if !spec.env().is_empty() {
        return Err(SubstrateError::InvalidSpec(
            "spec.env is not supported on the substrate provider".to_string(),
        ));
    }
    if !spec.mounts().is_empty() {
        return Err(SubstrateError::InvalidSpec(
            "remote mounts are not supported on the substrate provider: the actor sandbox has no FUSE".to_string(),
        ));
    }
    if !spec.drives().is_empty() {
        return Err(SubstrateError::InvalidSpec(
            "persistent drives are not supported on the substrate provider: actor volumes do not outlive the actor"
                .to_string(),
        ));
    }
    if spec.privileged().is_granted() {
        return Err(SubstrateError::InvalidSpec(
            "privileged: true is not supported on the substrate provider: it has no capability plumbing".to_string(),
        ));
    }
    if spec.user().is_some() {
        return Err(SubstrateError::InvalidSpec(
            "user overrides are not supported on the substrate provider: the container user is frozen into the actor template".to_string(),
        ));
    }
    if spec.exposed_ports().len() > 1 {
        return Err(SubstrateError::InvalidSpec(format!(
            "the substrate provider exposes at most one port per sandbox, {} were requested",
            spec.exposed_ports().len()
        )));
    }
    if let WorkspaceSource::HostMount { .. } = spec.workspace() {
        return Err(SubstrateError::InvalidSpec(
            "host_mount workspaces are not supported on the substrate provider".to_string(),
        ));
    }
    Ok(())
}
