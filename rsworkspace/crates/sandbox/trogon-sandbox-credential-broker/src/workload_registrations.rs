use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::SystemTime;

use spiffe::SpiffeId;
use trogon_workload_identity::{RegistrationSet, WorkloadRole};

/// What the registrations say about one caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentRegistration {
    /// A current registration names the caller as the agent.
    Registered,
    /// Only a registration that has expired names the caller as the agent.
    Expired,
    /// No registration names the caller as the agent.
    Unregistered,
}

/// The newest set accepted for a scope, and whether it is in use. A withdrawn set still bounds what may replace it.
struct Held {
    newest: RegistrationSet,
    in_use: bool,
}

/// The registration sets grant attestation reads, one per registration scope, replaced as the producer republishes
/// them (ADR#0098). Clones share the same sets.
///
/// A scope's set is refused when it is older than one already accepted for that scope, so a replayed snapshot cannot
/// bring back a revoked registration. Each set carries its own expiry; an expired set attests nobody.
#[derive(Clone, Default)]
pub struct WorkloadRegistrations {
    scopes: Arc<RwLock<BTreeMap<String, Held>>>,
}

impl WorkloadRegistrations {
    pub fn new() -> Self {
        Self::default()
    }

    /// Holds `set` for `scope` and returns `true`, unless it rolls back a set already accepted for that scope; then
    /// the scope is withdrawn and `false` is returned.
    pub fn replace(&self, scope: &str, set: RegistrationSet) -> bool {
        let mut scopes = self.scopes.write().unwrap_or_else(PoisonError::into_inner);
        let Some(held) = scopes.get_mut(scope) else {
            scopes.insert(
                scope.to_owned(),
                Held {
                    newest: set,
                    in_use: true,
                },
            );
            return true;
        };
        let newest = &held.newest;
        let rolls_back = set.registration_revision() < newest.registration_revision()
            || set.trust_revision() < newest.trust_revision()
            || (set.registration_revision() == newest.registration_revision() && &set != newest)
            || (set.approved_roots() != newest.approved_roots() && set.trust_revision() <= newest.trust_revision());
        held.in_use = !rolls_back;
        if !rolls_back {
            held.newest = set;
        }
        !rolls_back
    }

    /// Stops trusting `scope`'s set until a new one is accepted.
    pub fn withdraw(&self, scope: &str) {
        let mut scopes = self.scopes.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = scopes.get_mut(scope) {
            held.in_use = false;
        }
    }

    /// Whether `scope` has a set in use.
    #[cfg(test)]
    pub(crate) fn holds(&self, scope: &str) -> bool {
        let scopes = self.scopes.read().unwrap_or_else(PoisonError::into_inner);
        scopes.get(scope).is_some_and(|held| held.in_use)
    }

    /// Whether `spiffe_id` is registered as `agent` of `tenant` at `now`.
    pub(crate) fn agent(&self, spiffe_id: &SpiffeId, tenant: &str, agent: &str, now: SystemTime) -> AgentRegistration {
        let scopes = self.scopes.read().unwrap_or_else(PoisonError::into_inner);
        let mut found = AgentRegistration::Unregistered;
        for set in scopes.values().filter(|held| held.in_use).map(|held| &held.newest) {
            let names_agent = set
                .binding(spiffe_id)
                .filter(|binding| binding.role() == WorkloadRole::Agent && binding.tenant() == tenant)
                .is_some_and(|binding| binding.application_id().is_some_and(|id| id.as_str() == agent));
            if names_agent {
                if set.expires_at() > now {
                    return AgentRegistration::Registered;
                }
                found = AgentRegistration::Expired;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests;
