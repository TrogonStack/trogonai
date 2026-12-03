use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use trogon_sandbox_contract::LeaseId;

use super::DockerWorkerProvider;

#[derive(Debug, thiserror::Error)]
pub(super) enum SlotError {
    #[error("Docker worker has no free lease slots")]
    Full,
    #[error("Docker lease is already being allocated")]
    AlreadyPreparing,
}

/// An allocation holds its reservation until the active registration takes over.
/// Cleanup and rollback can retain a registration across a failed operation.
pub(super) struct LeaseSlots {
    state: Mutex<State>,
    released: tokio::sync::Notify,
}

struct State {
    limit: u32,
    preparing: HashSet<LeaseId>,
}

impl Default for LeaseSlots {
    fn default() -> Self {
        Self {
            released: tokio::sync::Notify::new(),
            state: Mutex::new(State {
                limit: u32::MAX,
                preparing: HashSet::new(),
            }),
        }
    }
}

impl State {
    fn occupied<T>(&self, active: &HashMap<String, T>) -> u32 {
        let unregistered = self
            .preparing
            .iter()
            .filter(|id| !active.contains_key(id.as_str()))
            .count();
        u32::try_from(active.len().saturating_add(unregistered)).unwrap_or(u32::MAX)
    }
}

impl LeaseSlots {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn reserve<'a, T>(&'a self, id: &'a LeaseId, active: &HashMap<String, T>) -> Result<Reservation<'a>, SlotError> {
        let mut state = self.state();
        if !active.contains_key(id.as_str()) && state.occupied(active) >= state.limit {
            return Err(SlotError::Full);
        }
        if !state.preparing.insert(id.clone()) {
            return Err(SlotError::AlreadyPreparing);
        }
        Ok(Reservation { slots: self, id })
    }
}

pub(super) struct Reservation<'a> {
    slots: &'a LeaseSlots,
    id: &'a LeaseId,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.slots.state().preparing.remove(self.id);
    }
}

impl DockerWorkerProvider {
    pub(crate) async fn wait_for_slot_release(&self) {
        self.lease_slots.released.notified().await;
    }

    pub(super) fn report_slot_release(&self) {
        self.lease_slots.released.notify_one();
    }

    pub(crate) fn set_lease_limit(&self, limit: u32) {
        self.lease_slots.state().limit = limit;
    }

    /// Counts live registrations and allocations still acquiring their container.
    pub async fn occupied_lease_slots(&self) -> u32 {
        let active = self.active.lock().await;
        self.lease_slots.state().occupied(&active)
    }

    pub(super) async fn reserve_lease_slot<'a>(&'a self, id: &'a LeaseId) -> Result<Reservation<'a>, SlotError> {
        let active = self.active.lock().await;
        self.lease_slots.reserve(id, &active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_slot_spans_allocation_registration_and_rollback() -> anyhow::Result<()> {
        let slots = LeaseSlots::default();
        slots.state().limit = 1;
        let a = LeaseId::new("a");
        let b = LeaseId::new("b");
        let mut active = HashMap::new();
        let pending = slots.reserve(&a, &active)?;
        assert!(slots.reserve(&b, &active).is_err());
        active.insert(a.to_string(), ());
        assert_eq!(slots.state().occupied(&active), 1);
        drop(pending);
        assert!(slots.reserve(&b, &active).is_err());

        let replacement = slots.reserve(&a, &active)?;
        active.remove(a.as_str());
        assert!(slots.reserve(&b, &active).is_err());
        drop(replacement);
        assert_eq!(slots.state().occupied(&active), 0);
        let _next = slots.reserve(&b, &active)?;
        Ok(())
    }
}
