use std::rc::Rc;

use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::Registry;
use trogonai_harness_subagent::communication::ApprovalStatus;

use super::approval_fixture::{BlockedChild, RecordingWaiter};

#[test]
fn the_fixture_leaves_a_real_approval_waiting_on_a_person() {
    let mut fixture = BlockedChild::new();
    let host = fixture.host();
    let mut registry = Registry::new(DurableRegistry::new(fixture.store(), &host));
    let waiter = Rc::new(RecordingWaiter::default());

    let request = fixture.register_pending(&mut registry, waiter.clone());

    assert_eq!(
        registry.pending_routes(0, 8).total,
        1,
        "an empty registry would retire nothing and look exactly like the arm never running"
    );
    assert_eq!(fixture.approval_status(&request), ApprovalStatus::Pending);
    assert_eq!(waiter.cancellations(), 0);
}
