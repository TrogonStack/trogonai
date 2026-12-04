use trogonai_harness_subagent::execution::recovery::ChildResult;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_types::SessionId;

use super::super::fixture::Borrowed;
use super::super::{Slot, SlotFinalizer};
use super::{JoinClaim, JoinError, Owner};

fn child(id: &str) -> SessionId {
    SessionId::new(id).expect("a non-empty session id")
}

/// A slot in the owner's list whose run has ended with `result`.
fn push_finished_slot(owner: &mut Owner<'_>, child_id: &SessionId, result: ChildResult) {
    let slot = Slot::new(child_id.clone(), false);
    slot.mark_finished();
    owner.slots.push(slot);
    let last = owner.slots.len() - 1;
    owner.slots[last].result = result;
}

/// A slot in the owner's list whose run has not ended.
fn push_running_slot(owner: &mut Owner<'_>, child_id: &SessionId) {
    owner.slots.push(Slot::new(child_id.clone(), false));
}

#[test]
fn a_child_that_never_ran_here_cannot_be_collected() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    assert_eq!(owner.claim_for_join(&child("child-a")), Err(JoinError::ChildNotActive));
}

#[test]
fn a_child_whose_run_was_remembered_is_answered_from_what_was_remembered() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.cache_completion(child("child-a"), ChildResult::Completed);

    assert_eq!(
        owner.claim_for_join(&child("child-a")),
        Ok(JoinClaim::Cached(ChildResult::Completed))
    );
}

#[test]
fn a_remembered_run_is_handed_out_once_and_then_forgotten() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.cache_completion(child("child-a"), ChildResult::Completed);

    let first = owner.claim_for_join(&child("child-a"));
    let second = owner.claim_for_join(&child("child-a"));

    assert_eq!(first, Ok(JoinClaim::Cached(ChildResult::Completed)));
    assert_eq!(second, Err(JoinError::ChildNotActive));
}

#[test]
fn claiming_a_slot_marks_it_for_the_caller_that_claimed_it() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_running_slot(&mut owner, &child("child-a"));

    assert_eq!(owner.claim_for_join(&child("child-a")), Ok(JoinClaim::Claimed));
    assert_eq!(owner.slots[0].finalizer, SlotFinalizer::Caller);
}

#[test]
fn a_slot_another_caller_has_claimed_is_refused() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_running_slot(&mut owner, &child("child-a"));
    owner.slots[0].finalizer = SlotFinalizer::Caller;

    assert_eq!(owner.claim_for_join(&child("child-a")), Err(JoinError::JoinInProgress));
}

#[test]
fn a_slot_is_claimed_before_its_run_has_ended_rather_than_after() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_running_slot(&mut owner, &child("child-a"));

    // Claiming only a finished slot would leave the run unclaimed for the whole of its
    // length, which is the window the claim exists to close.
    assert_eq!(owner.claim_for_join(&child("child-a")), Ok(JoinClaim::Claimed));
    assert!(!owner.slots[0].is_finished());
}

#[test]
fn a_slot_nobody_asked_to_run_again_is_taken_down_and_its_result_handed_back() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_finished_slot(&mut owner, &child("child-a"), ChildResult::Completed);

    assert_eq!(owner.settle_join(&child("child-a")), Some(ChildResult::Completed));
    assert!(!owner.has_local_execution(&child("child-a")));
}

#[test]
fn a_slot_somebody_asked_to_run_again_is_put_back_to_work_and_kept() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_finished_slot(&mut owner, &child("child-a"), ChildResult::Completed);
    owner.slots[0].wake_requested = true;

    assert_eq!(owner.settle_join(&child("child-a")), Some(ChildResult::Completed));
    assert!(owner.has_local_execution(&child("child-a")));
    assert!(!owner.slots[0].is_finished());
    assert!(!owner.slots[0].wake_requested);
}

#[test]
fn what_the_run_came_to_is_read_before_the_slot_is_put_back_to_work() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_finished_slot(&mut owner, &child("child-a"), ChildResult::Failed);
    owner.slots[0].wake_requested = true;

    // Putting the slot back to work leaves `result` standing, so a settle
    // that read it afterwards would still answer. This pins the order the
    // reference states at :1440, where the result is taken before the
    // restart branch is even tested.
    assert_eq!(owner.settle_join(&child("child-a")), Some(ChildResult::Failed));
}

#[test]
fn a_slot_asked_to_stop_for_good_is_taken_down_even_though_a_rerun_was_asked() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_finished_slot(&mut owner, &child("child-a"), ChildResult::Completed);
    owner.slots[0].wake_requested = true;
    owner.slots[0].shutdown = true;

    assert_eq!(owner.settle_join(&child("child-a")), Some(ChildResult::Completed));
    assert!(!owner.has_local_execution(&child("child-a")));
}

#[test]
fn a_closed_owner_takes_the_slot_down_rather_than_putting_it_back_to_work() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_finished_slot(&mut owner, &child("child-a"), ChildResult::Completed);
    owner.slots[0].wake_requested = true;
    owner.closed = true;

    assert_eq!(owner.settle_join(&child("child-a")), Some(ChildResult::Completed));
    assert!(!owner.has_local_execution(&child("child-a")));
}

#[test]
fn there_is_nothing_to_settle_for_a_child_with_no_slot() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    assert_eq!(owner.settle_join(&child("child-a")), None);
}

#[test]
fn settling_one_child_leaves_another_childs_slot_alone() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    push_finished_slot(&mut owner, &child("child-a"), ChildResult::Completed);
    push_finished_slot(&mut owner, &child("child-b"), ChildResult::Failed);

    assert_eq!(owner.settle_join(&child("child-a")), Some(ChildResult::Completed));
    assert!(owner.has_local_execution(&child("child-b")));
    assert_eq!(owner.settle_join(&child("child-b")), Some(ChildResult::Failed));
}
