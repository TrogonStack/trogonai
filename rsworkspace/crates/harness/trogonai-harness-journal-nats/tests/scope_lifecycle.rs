//! The JetStream store holds to the durable scope lifecycle contract, through
//! independently opened handles.

#[path = "support/nats.rs"]
mod nats;

use std::sync::Arc;

use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::scope_lifecycle::ScopeAdminStore;
use trogonai_harness_host::test_support::scope_lifecycle;

struct Fixture(nats::Nats);

impl scope_lifecycle::Fixture for Fixture {
    fn store(&self) -> Arc<dyn HandoffStore> {
        Arc::new(self.0.store())
    }
    fn admin_store(&self) -> Arc<dyn ScopeAdminStore> {
        Arc::new(self.0.store())
    }
}

trogonai_harness_host::scope_cases!(Fixture(nats::Nats::start()));
