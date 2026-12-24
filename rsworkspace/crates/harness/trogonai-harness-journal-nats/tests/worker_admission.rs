//! The JetStream store holds to the atomic worker admission and worker claim
//! contracts, through independently opened handles.

#[path = "support/nats.rs"]
mod nats;

use std::sync::Arc;

use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::test_support::worker_admission;

struct Fixture(nats::Nats);

impl worker_admission::Fixture for Fixture {
    fn store(&self) -> Arc<dyn HandoffStore> {
        Arc::new(self.0.store())
    }
    fn clock(&self) -> Arc<FixedClock> {
        self.0.clock()
    }
}

trogonai_harness_host::admission_cases!(Fixture(nats::Nats::start()));
trogonai_harness_host::claim_cases!(Fixture(nats::Nats::start()));
