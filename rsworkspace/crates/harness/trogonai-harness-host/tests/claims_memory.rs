//! The in-memory store holds to the worker claim contract.

#![cfg(feature = "test-support")]

use std::sync::Arc;

use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore};
use trogonai_harness_host::test_support::claims::Fixture;

struct MemoryFixture {
    clock: Arc<FixedClock>,
    store: Arc<MemoryJournalStore>,
}

impl MemoryFixture {
    fn new() -> Self {
        let clock = Arc::new(FixedClock::new());
        Self {
            store: Arc::new(MemoryJournalStore::with_clock(clock.clone())),
            clock,
        }
    }
}

impl Fixture for MemoryFixture {
    fn store(&self) -> Arc<dyn HandoffStore> {
        self.store.clone()
    }
    fn clock(&self) -> Arc<FixedClock> {
        self.clock.clone()
    }
}

trogonai_harness_host::claim_cases!(MemoryFixture::new());
