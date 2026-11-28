//! Durable scope lifecycle through separate public host-admin capabilities.

#![cfg(feature = "test-support")]

use std::sync::Arc;
use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_host::scope_lifecycle::ScopeAdminStore;
use trogonai_harness_host::test_support::scope_lifecycle as cases;

#[derive(Default)]
struct MemoryFixture(Arc<MemoryJournalStore>);

impl cases::Fixture for MemoryFixture {
    fn store(&self) -> Arc<dyn HandoffStore> {
        self.0.clone()
    }
    fn admin_store(&self) -> Arc<dyn ScopeAdminStore> {
        self.0.clone()
    }
}

trogonai_harness_host::scope_cases!(MemoryFixture::default());

#[test]
fn host_mutation_identity_and_generation_are_bounded_before_any_effect() {
    use trogonai_harness_host::scope_lifecycle::{ScopeAdminError, ScopeChangeId, ScopeGeneration};
    assert_eq!(ScopeGeneration::new(0), Err(ScopeAdminError::Invalid));
    for id in ["".to_owned(), "host\nchange".to_owned(), "x".repeat(129)] {
        assert_eq!(ScopeChangeId::new(id), Err(ScopeAdminError::Invalid));
    }
}
