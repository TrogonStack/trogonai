use std::num::NonZeroU16;

use tokio::sync::RwLock;
use trogon_sandbox_contract::{LeaseId, Port};

use crate::{BindingError, LeaseBinding};

/// The lease an actor currently serves, replaced on every bind.
#[derive(Debug, Default)]
pub struct BindingState {
    current: RwLock<Option<Bound>>,
    #[cfg(all(target_os = "macos", feature = "native-workspace"))]
    workspace_startup: std::sync::Arc<tokio::sync::Mutex<Option<LeaseId>>>,
}

#[derive(Debug)]
struct Bound {
    lease: LeaseBinding,
    ports: Option<Vec<Port>>,
}

impl BindingState {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn bind(&self, binding: LeaseBinding) {
        *self.current.write().await = Some(Bound {
            lease: binding,
            ports: None,
        });
    }

    #[cfg(all(target_os = "macos", feature = "native-workspace"))]
    pub(crate) async fn prepare_workspace(
        &self,
        lease: &LeaseId,
    ) -> Option<tokio::sync::OwnedMutexGuard<Option<LeaseId>>> {
        let mut startup = self.workspace_startup.clone().lock_owned().await;
        if startup.is_some() || self.current.read().await.is_some() {
            return None;
        }
        *startup = Some(lease.clone());
        Some(startup)
    }

    #[cfg(all(target_os = "macos", feature = "native-workspace"))]
    pub(crate) async fn allow_binding(&self, lease: &LeaseId) -> Option<tokio::sync::MutexGuard<'_, Option<LeaseId>>> {
        let startup = self.workspace_startup.lock().await;
        startup
            .as_ref()
            .is_none_or(|preparing| preparing == lease)
            .then_some(startup)
    }

    pub(crate) async fn declare_application_ports(&self, lease: &LeaseId, ports: Vec<Port>) -> bool {
        let mut current = self.current.write().await;
        let Some(bound) = current.as_mut().filter(|bound| &bound.lease.lease_id == lease) else {
            return false;
        };
        match &bound.ports {
            Some(installed) => installed == &ports,
            None => {
                bound.ports = Some(ports);
                true
            }
        }
    }

    pub(crate) async fn has_application_port(&self, lease: &LeaseId, port: Port) -> bool {
        self.current.read().await.as_ref().is_some_and(|bound| {
            &bound.lease.lease_id == lease && bound.ports.as_ref().is_some_and(|ports| ports.contains(&port))
        })
    }

    /// Resolves the binding for a call that claims to belong to `lease_id`.
    ///
    /// A mismatch is a refusal rather than a best-effort execution: an actor is reused across a suspend and resume
    /// cycle, so a request carrying a stale lease is a request whose sandbox no longer exists.
    pub async fn resolve(&self, lease_id: &LeaseId) -> Result<LeaseBinding, BindingError> {
        let guard = self.current.read().await;
        match guard.as_ref() {
            None => Err(BindingError::Unbound),
            Some(binding) if &binding.lease.lease_id == lease_id => Ok(binding.lease.clone()),
            Some(binding) => Err(BindingError::LeaseMismatch {
                bound: binding.lease.lease_id.clone(),
                requested: lease_id.clone(),
            }),
        }
    }

    pub async fn exposed_port(&self) -> Option<NonZeroU16> {
        self.current
            .read()
            .await
            .as_ref()
            .and_then(|binding| binding.lease.exposed_port)
    }
}

#[cfg(all(test, target_os = "macos", feature = "native-workspace"))]
mod tests;
