use std::num::NonZeroU32;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    DarwinGuestRelays, DarwinSnapshotId, Digest, GuestGitRelayGrant, GuestModelRelayGrant, NetworkPolicy, OciImageRef,
    ProviderKind, SandboxImage, SandboxSpec, TenantId, WorkerId, WorkspaceSource,
};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestWorkspaceGrant {
    fingerprint: Digest,
    writable: bool,
}

impl GuestWorkspaceGrant {
    pub fn for_path(tenant: &TenantId, directory: &Path, writable: bool) -> Option<Self> {
        let mut digest = Sha256::new();
        digest.update(b"trogon-sandbox/workspace-grant/v1");
        for value in [tenant.as_str().as_bytes(), directory.to_str()?.as_bytes()] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
        }
        Some(Self {
            fingerprint: Digest::from_sha256(digest.finalize().into()),
            writable,
        })
    }

    fn permits(&self, required: &Self) -> bool {
        self.fingerprint == required.fingerprint && (self.writable || !required.writable)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestBootProfile {
    pub image: OciImageRef,
    pub max_cpus: NonZeroU32,
    pub max_memory_mib: NonZeroU32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mib: Option<NonZeroU32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shares: Vec<GuestWorkspaceGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_relay: Option<GuestModelRelayGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_relay: Option<GuestGitRelayGrant>,
}

impl GuestBootProfile {
    pub fn accepts_on(&self, worker: &WorkerId, tenant: &TenantId, spec: &SandboxSpec) -> bool {
        if let SandboxImage::NativeSnapshot { reference } = spec.image() {
            return reference.provider == ProviderKind::DarwinVm
                && spec.platform().guest.is_none_or(|guest| guest.accelerator.is_none())
                && DarwinSnapshotId::matches_worker(reference.id.as_str(), worker)
                && matches!(spec.network_policy(), None | Some(NetworkPolicy::DenyAll))
                && self.accepts_resources(tenant, spec);
        }
        self.accepts(tenant, spec)
    }

    pub fn accepts(&self, tenant: &TenantId, spec: &SandboxSpec) -> bool {
        matches!(spec.image(), SandboxImage::Registry { reference, pull_secret: None } if self.image.digest.is_some() && reference == &self.image)
            && self.accepts_resources(tenant, spec)
    }

    fn accepts_resources(&self, tenant: &TenantId, spec: &SandboxSpec) -> bool {
        if let Some(policy) = spec.network_policy()
            && policy != &NetworkPolicy::DenyAll
        {
            let Some(relays) = DarwinGuestRelays::from_policy(policy) else {
                return false;
            };
            if (relays.model
                && !self
                    .model_relay
                    .as_ref()
                    .is_some_and(|grant| grant.permits(tenant, policy)))
                || (relays.wants_git() && !self.git_relay.as_ref().is_some_and(|grant| grant.permits(tenant)))
            {
                return false;
            }
        }
        let cpus = spec.vcpu_millis().unwrap_or(1000);
        if cpus == 0
            || !cpus.is_multiple_of(1000)
            || cpus / 1000 > self.max_cpus.get()
            || spec.memory_mib() > self.max_memory_mib
            || spec
                .disk_mib()
                .is_some_and(|requested| self.disk_mib.map(NonZeroU32::get) != Some(requested))
        {
            return false;
        }
        match spec.workspace() {
            WorkspaceSource::Empty(_) => true,
            WorkspaceSource::HostMount { path, access } => {
                GuestWorkspaceGrant::for_path(tenant, Path::new(path), !access.is_read_only())
                    .is_some_and(|need| self.shares.iter().any(|grant| grant.permits(&need)))
            }
            _ => false,
        }
    }
}
