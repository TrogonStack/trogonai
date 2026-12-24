use trogonai_harness_subagent::execution::recovery::ChildResult;
use trogonai_harness_subagent::execution::waiter::ChildWaiter;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_subagent::ui_projection_chat::LiveChildOwner;
use trogonai_harness_types::SessionId;

use super::super::SlotFinalizer;
use super::super::fixture::Borrowed;
use super::{Owner, StartError, StartResult};

fn child(id: &str) -> SessionId {
    SessionId::new(id).expect("a non-empty session id")
}

#[test]
fn an_owner_that_has_never_run_anything_says_so() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    assert!(!owner.started_any());
}

#[test]
fn opening_a_slot_is_what_records_that_a_child_ran_here() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    owner.start(&child("child-a"), false).expect("a fresh slot");

    assert!(owner.started_any());
}

#[test]
fn a_start_the_owner_refused_is_not_a_child_that_ran_here() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.shutdown();

    assert!(matches!(
        owner.start(&child("child-a"), false),
        Err(StartError::OwnerClosed)
    ));
    assert!(!owner.started_any());
}

#[test]
fn that_a_child_once_ran_here_outlives_the_shutdown_that_stopped_it() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");

    owner.shutdown();

    assert!(owner.started_any());
}

#[test]
fn a_child_nothing_is_running_gets_a_slot_of_its_own() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    assert_eq!(owner.start(&child("child-a"), false), Ok(StartResult::Started));
    assert!(owner.has_local_execution(&child("child-a")));
}

#[test]
fn a_child_that_already_has_a_slot_is_woken_rather_than_doubled() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    assert_eq!(owner.start(&child("child-a"), false), Ok(StartResult::Started));
    assert_eq!(owner.start(&child("child-a"), false), Ok(StartResult::AlreadyRunning));

    let slot = owner.find_slot(&child("child-a")).expect("the one slot");
    assert!(slot.wake_requested);
}

#[test]
fn a_retry_one_caller_asked_for_is_not_cleared_by_another_caller_who_did_not() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    owner.start(&child("child-a"), true).expect("a fresh slot");
    owner.start(&child("child-a"), false).expect("the slot it already has");

    let slot = owner.find_slot(&child("child-a")).expect("the one slot");
    assert!(slot.retry_interrupted);
}

#[test]
fn waking_a_slot_clears_the_failure_of_the_last_attempt_to_restart_it() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    owner.start(&child("child-a"), false).expect("a fresh slot");
    owner.slots.iter_mut().for_each(|slot| slot.restart_failed = true);

    owner.start(&child("child-a"), false).expect("the slot it already has");

    let slot = owner.find_slot(&child("child-a")).expect("the one slot");
    assert!(!slot.restart_failed);
}

#[test]
fn how_an_earlier_run_ended_is_forgotten_when_the_child_is_put_back_to_work() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.cache_completion(child("child-a"), ChildResult::Completed);

    owner.start(&child("child-a"), false).expect("a fresh slot");

    assert_eq!(owner.last_result(&child("child-a")), None);
}

#[test]
fn a_child_already_running_also_forgets_how_its_last_run_ended() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");
    owner.cache_completion(child("child-a"), ChildResult::ExternalBusy);

    assert_eq!(owner.start(&child("child-a"), false), Ok(StartResult::AlreadyRunning));

    assert!(!owner.external_busy(&child("child-a")));
}

#[test]
fn an_owner_that_has_shut_down_takes_no_more_work() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.shutdown();

    assert_eq!(owner.start(&child("child-a"), false), Err(StartError::OwnerClosed));
    assert!(owner.is_closed());
}

#[test]
fn shutting_down_leaves_nothing_claiming_to_run_a_child() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");
    owner.start(&child("child-b"), false).expect("a fresh slot");
    owner.cache_completion(child("child-c"), ChildResult::ExternalBusy);
    owner.recovery_external_busy.mark(child("child-d"));

    owner.shutdown();

    assert!(!owner.has_local_execution(&child("child-a")));
    assert!(!owner.has_local_execution(&child("child-b")));
    assert!(!owner.external_busy(&child("child-c")));
    assert!(!owner.external_busy(&child("child-d")));
    assert_eq!(owner.last_result(&child("child-c")), None);
}

#[test]
fn a_caller_waiting_on_any_child_is_told_when_the_owner_goes_down() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let waiting_here = ChildWaiter::for_child(child("child-a"));
    let waiting_elsewhere = ChildWaiter::for_child(child("child-b"));
    owner.register_child_waiter(&waiting_here).expect("an open owner");
    owner.register_child_waiter(&waiting_elsewhere).expect("an open owner");

    owner.shutdown();

    assert!(waiting_here.is_signaled());
    assert!(waiting_elsewhere.is_signaled());
}

#[test]
fn a_slot_a_shut_down_owner_left_behind_would_not_be_put_back_to_work() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");
    let mut slot = owner.remove_slot(&child("child-a")).expect("the slot just started");
    slot.wake_requested = true;
    slot.finalizer = SlotFinalizer::Unclaimed;

    assert!(owner.should_restart(&slot));
    owner.shutdown();
    assert!(!owner.should_restart(&slot));
}
