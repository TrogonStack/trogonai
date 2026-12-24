//! Per-server lifetime leases and identity allocation.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

static NEXT_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// Hands out the next server identity number, never zero and never reused.
#[must_use]
pub fn allocate_identity() -> u64 {
    let identity = NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed);
    debug_assert!(identity != 0);
    identity
}

struct LifetimeState {
    users: usize,
}

/// Tracks who still holds a lease on one server.
///
/// Retirement is one-way: once [`Self::retire`] runs, [`Self::acquire`] hands
/// back nothing until every outstanding lease has been released.
pub struct Lifetime {
    state: Mutex<LifetimeState>,
    settled: Condvar,
    retiring: AtomicBool,
}

impl Default for Lifetime {
    fn default() -> Self {
        Self {
            state: Mutex::new(LifetimeState { users: 0 }),
            settled: Condvar::new(),
            retiring: AtomicBool::new(false),
        }
    }
}

impl Lifetime {
    /// Takes a lease unless this server is retiring.
    #[must_use]
    pub fn acquire(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.retiring.load(Ordering::Acquire) {
            return false;
        }
        state.users += 1;
        true
    }

    /// Hands a lease back.
    ///
    /// # Panics
    ///
    /// When no lease is outstanding.
    pub fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(state.users > 0, "release without acquire");
        state.users -= 1;
        if state.users == 0 {
            self.settled.notify_all();
        }
    }

    /// Stops handing out new leases.
    pub fn retire(&self) {
        self.retiring.store(true, Ordering::Release);
    }

    /// Waits until every lease taken before retirement has been released.
    ///
    /// # Panics
    ///
    /// When retirement has not been signalled yet.
    pub fn wait(&self) {
        assert!(self.retiring.load(Ordering::Acquire), "wait before retire");
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while state.users > 0 {
            state = self
                .settled
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Reports whether retirement was signalled and every lease is back.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.retiring.load(Ordering::Acquire)
            && self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .users
                == 0
    }
}

#[cfg(test)]
mod tests;
