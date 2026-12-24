#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Proves the trogonai crates we build on are reachable as git dependencies.

use std::any::type_name;

use trogon_decider::Decider;
use trogon_decider_nats::JetStreamStore;
use trogon_scheduler::Schedule;
use trogon_scheduler_domain::ScheduleState;

fn assert_decider<D: Decider>() {}

#[test]
fn trogonai_types_are_reachable() {
    assert_decider::<trogon_scheduler_domain::CreateSchedule>();
    assert!(type_name::<JetStreamStore<()>>().contains("JetStreamStore"));
    assert!(type_name::<Schedule>().contains("Schedule"));
    assert!(type_name::<ScheduleState>().contains("ScheduleState"));
}
