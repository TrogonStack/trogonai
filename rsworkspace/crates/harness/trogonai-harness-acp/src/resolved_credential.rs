//! A credential resolved after a connection's `GatewayProvider` was already
//! built.
//!
//! `CredentialSeam` requires `Send + Sync`, so this holds its credential
//! behind an `Arc<Mutex<..>>` rather than trogonai-harness-acp's usual `Rc<RefCell<..>>`.
//! Nothing here spawns an OS thread; the `Mutex` exists only to satisfy that
//! bound.

use std::sync::{Arc, Mutex, MutexGuard};

use trogonai_harness_gateway::{CredentialSeam, GatewayAuthorization};
use trogonai_harness_types::Credential;

mod constants;
use constants::LOCK_POISONED;

/// A credential cell shared between a connection's `GatewayProvider` and
/// whatever later resolves the credential the connection uses.
///
/// The team travels with the credential rather than beside it: an `trogonai-agent login`
/// token is refused by the gateway unless the request also names the team it
/// bills to, so a holder that reads the credential out of this cell needs the
/// team from the same place or it sends a turn that cannot be served.
#[derive(Debug, Clone, Default)]
pub struct ResolvedCredential {
    authorization: Arc<Mutex<Option<GatewayAuthorization>>>,
    gateway_team: Arc<Mutex<Option<String>>>,
}

impl ResolvedCredential {
    /// A cell holding no credential yet.
    #[must_use]
    pub fn unresolved() -> Self {
        Self::default()
    }

    /// Replaces whatever credential this cell held, reaching every clone of
    /// it and the very next request a `GatewayProvider` sharing it makes.
    ///
    /// `gateway_team` is the team that credential bills to, which is `None`
    /// for a key that names its own.
    pub fn resolve(&self, credential: Credential, gateway_team: Option<String>) {
        *lock(&self.authorization) = Some(GatewayAuthorization::Direct(credential));
        *lock(&self.gateway_team) = gateway_team;
    }

    /// Resolves this cell to authority retained by the embedding host.
    pub fn resolve_host_managed(&self) {
        *lock(&self.authorization) = Some(GatewayAuthorization::HostManaged);
        *lock(&self.gateway_team) = None;
    }
}

impl CredentialSeam for ResolvedCredential {
    fn credential(&self) -> Option<Credential> {
        match lock(&self.authorization).clone() {
            Some(GatewayAuthorization::Direct(credential)) => Some(credential),
            Some(GatewayAuthorization::HostManaged) | None => None,
        }
    }

    fn authorization(&self) -> Option<GatewayAuthorization> {
        lock(&self.authorization).clone()
    }

    fn gateway_team(&self) -> Option<String> {
        lock(&self.gateway_team).clone()
    }
}

/// Takes one of the cell's halves.
///
/// A poisoned lock stops the caller rather than hand out a credential some
/// other holder left half replaced.
#[expect(
    clippy::expect_used,
    reason = "a poisoned lock means another thread already panicked mid-update"
)]
fn lock<T>(half: &Mutex<T>) -> MutexGuard<'_, T> {
    half.lock().expect(LOCK_POISONED)
}

#[cfg(test)]
mod tests;
