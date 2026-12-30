//! Bind release bytes to the execution owner's approved Session attempt.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use trogon_session_store::SessionAdmissionLease;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::ContentHash;
use trogonai_harness_wasmtime_host::{HostProviderLease, engine, headless::ManagedComponent};

use super::super::settings_rpc::SettingsError;
use super::super::validation::session::{ApprovalLease, ApprovedLaunch, GrantError};
use super::BoundHost;

/// Deployment-owned guest bytes and host capabilities for one Session.
pub struct ManagedRelease {
    pub bytes: Arc<[u8]>,
    pub lease: HostProviderLease,
    pub clock: Arc<dyn Clock>,
    pub root: WorkspaceRoot,
}

impl ManagedRelease {
    /// Compile on the blocking pool. The closure holds no Session or broker
    /// client and cannot dispatch a turn after cancellation.
    pub async fn install(self, approval: ApprovedLaunch) -> Result<BoundHost, GrantError> {
        tokio::task::spawn_blocking(move || {
            BoundHost::from_approved_release(&self.bytes, &approval, self.lease, self.clock, self.root)
        })
        .await
        .map_err(|_| GrantError::Unavailable)?
        .map_err(|_| GrantError::Denied)
    }
}

impl BoundHost {
    /// Call this on a blocking worker before attaching the Session.
    /// Supply the launch returned by [`crate::provider_connection::validation::session::AttemptApprovals::watch_launch`].
    /// Attachment independently checks the measured digest and live authority.
    pub fn from_approved_release(
        bytes: &[u8],
        approval: &ApprovedLaunch,
        lease: HostProviderLease,
        clock: Arc<dyn Clock>,
        root: WorkspaceRoot,
    ) -> Result<Self, SettingsError> {
        if approval.launch.attempt.is_empty() {
            return Err(SettingsError::Policy);
        }
        let live = ApprovalLease::acquire(&approval.live, approval.deadline);
        live.require_live().map_err(|_| SettingsError::Policy)?;
        let engine = engine().map_err(|_| SettingsError::Policy)?;
        let expected = ContentHash::from_bytes(approval.launch.product_artifact_digest);
        let component = ManagedComponent::compile(&engine, bytes, expected).map_err(|_| SettingsError::Policy)?;
        live.require_live().map_err(|_| SettingsError::Policy)?;
        Ok(Self {
            component: Arc::new(component),
            lease,
            clock,
            root,
        })
    }
}
