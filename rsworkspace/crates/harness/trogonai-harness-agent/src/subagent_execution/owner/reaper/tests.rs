use std::cell::RefCell;

use trogonai_harness_subagent::communication_manager::{Error, PollOutcome};
use trogonai_harness_subagent::execution::notification::NotificationPoller;
use trogonai_harness_subagent::execution::recovery::{ChildResult, StartResult};
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::super::fixture::Borrowed;
use super::super::{Slot, SlotFinalizer};
use super::{Owner, ReaperPause};

fn child(id: &str) -> SessionId {
    SessionId::new(id).expect("a non-empty session id")
}

fn work(id: &str) -> OperationId {
    OperationId::new(id).expect("an operation id")
}

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

/// Runs one pass and hands back what it said to wait for.
fn reap(owner: &mut Owner<'_>, now_ms: UnixMillis) -> ReaperPause {
    futures_executor::block_on(owner.reap(now_ms))
}

/// A poller that says every report has run its course, and remembers when
/// it was asked.
///
/// Remembering is the point: half of what the pass decides is whether to
/// poll at all, and that is only visible from here.
struct RecordingPoller {
    polled: RefCell<Vec<UnixMillis>>,
    next_check_ms: Option<UnixMillis>,
}

impl RecordingPoller {
    /// A poller that says the run of reports has ended.
    fn stopping() -> Self {
        Self {
            polled: RefCell::new(Vec::new()),
            next_check_ms: None,
        }
    }

    /// A poller that asks to be called again at `next_check_ms`.
    fn rescheduling(next_check_ms: UnixMillis) -> Self {
        Self {
            polled: RefCell::new(Vec::new()),
            next_check_ms: Some(next_check_ms),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl NotificationPoller for RecordingPoller {
    async fn poll(
        &self,
        _child_id: &SessionId,
        _work_id: &OperationId,
        now_ms: UnixMillis,
    ) -> Result<PollOutcome, Error> {
        self.polled.borrow_mut().push(now_ms);
        Ok(match self.next_check_ms {
            Some(next_check_ms) => PollOutcome::Pending(next_check_ms),
            None => PollOutcome::Stopped,
        })
    }
}

/// A slot in the owner's list that has already run and stopped.
fn push_finished_slot(owner: &mut Owner<'_>, child_id: &SessionId, result: ChildResult) {
    let slot = Slot::new(child_id.clone(), false);
    slot.mark_finished();
    owner.slots.push(slot);
    owner.slots.last_mut().expect("the slot just pushed").result = result;
}

#[test]
fn a_slot_whose_run_has_stopped_is_taken_down_and_what_it_came_to_is_kept() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("finished");
    push_finished_slot(&mut owner, &child_id, ChildResult::Completed);

    assert_eq!(reap(&mut owner, at(1)), ReaperPause::UntilWoken);

    assert!(!owner.has_local_execution(&child_id));
    assert_eq!(owner.last_result(&child_id), Some(ChildResult::Completed));
}

#[test]
fn a_slot_still_running_is_left_where_it_is() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("running");
    owner.slots.push(Slot::new(child_id.clone(), false));

    assert_eq!(reap(&mut owner, at(1)), ReaperPause::UntilWoken);

    assert!(owner.has_local_execution(&child_id));
    assert_eq!(owner.last_result(&child_id), None);
}

#[test]
fn a_slot_that_asked_to_go_round_again_is_put_back_to_work_instead_of_taken_down() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("wakes");
    push_finished_slot(&mut owner, &child_id, ChildResult::Idle);
    owner.slots[0].wake_requested = true;
    owner.slots[0].cancel = true;

    assert_eq!(reap(&mut owner, at(1)), ReaperPause::UntilWoken);

    let slot = owner.find_slot(&child_id).expect("the slot to still be here");
    assert!(!slot.is_finished());
    assert!(!slot.wake_requested);
    assert!(!slot.cancel);
    assert_eq!(slot.finalizer, SlotFinalizer::Unclaimed);
    assert_eq!(owner.last_result(&child_id), None);
}

#[test]
fn putting_a_slot_back_to_work_records_that_a_child_ran_here() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("wakes");
    push_finished_slot(&mut owner, &child_id, ChildResult::Idle);
    owner.slots[0].wake_requested = true;
    assert!(!owner.started_any());

    reap(&mut owner, at(1));

    assert!(owner.started_any());
}

#[test]
fn a_slot_asked_to_stop_for_good_is_taken_down_even_though_it_asked_to_go_round_again() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("stops");
    push_finished_slot(&mut owner, &child_id, ChildResult::OwnerStopped);
    owner.slots[0].wake_requested = true;
    owner.slots[0].shutdown = true;

    reap(&mut owner, at(1));

    assert!(!owner.has_local_execution(&child_id));
    assert_eq!(owner.last_result(&child_id), Some(ChildResult::OwnerStopped));
}

#[test]
fn a_slot_a_caller_has_claimed_is_left_for_that_caller() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("claimed");
    push_finished_slot(&mut owner, &child_id, ChildResult::Completed);
    owner.slots[0].finalizer = SlotFinalizer::Caller;

    reap(&mut owner, at(1));

    let slot = owner.find_slot(&child_id).expect("the slot to be left alone");
    assert!(slot.is_finished());
    assert_eq!(slot.finalizer, SlotFinalizer::Caller);
}

#[test]
fn every_slot_the_pass_can_take_down_goes_in_one_pass() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let first = child("first");
    let second = child("second");
    push_finished_slot(&mut owner, &first, ChildResult::Completed);
    push_finished_slot(&mut owner, &second, ChildResult::Failed);

    reap(&mut owner, at(1));

    assert!(!owner.has_local_execution(&first));
    assert!(!owner.has_local_execution(&second));
    assert_eq!(owner.last_result(&first), Some(ChildResult::Completed));
    assert_eq!(owner.last_result(&second), Some(ChildResult::Failed));
}

#[test]
fn a_closed_owner_takes_nothing_down() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("finished");
    // Shutting down empties the slot list, so the slot goes in after.
    owner.shutdown();
    push_finished_slot(&mut owner, &child_id, ChildResult::Completed);

    assert_eq!(reap(&mut owner, at(1)), ReaperPause::Closed);

    assert!(owner.has_local_execution(&child_id));
}

#[test]
fn a_slot_whose_restart_never_started_is_passed_over_until_a_caller_asks_again() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("restart-wake");
    push_finished_slot(&mut owner, &child_id, ChildResult::Idle);
    owner.slots[0].wake_requested = true;
    owner.slots[0].restart_failed = true;

    reap(&mut owner, at(1));

    let slot = owner.find_slot(&child_id).expect("the slot to be passed over");
    assert!(slot.is_finished());
    assert!(slot.wake_requested);

    assert_eq!(owner.start(&child_id, false), Ok(StartResult::AlreadyRunning));
    reap(&mut owner, at(1));

    let slot = owner.find_slot(&child_id).expect("the slot to be back at work");
    assert!(!slot.is_finished());
    assert!(!slot.restart_failed);
}

#[test]
fn a_restart_flag_on_a_slot_still_running_does_not_hold_the_pass_off_it() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let child_id = child("restart-failed-only");
    push_finished_slot(&mut owner, &child_id, ChildResult::Completed);
    owner.slots[0].restart_failed = true;

    reap(&mut owner, at(1));

    assert!(!owner.has_local_execution(&child_id));
}

#[test]
fn a_report_not_yet_due_is_what_the_pass_waits_for() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let poller = RecordingPoller::stopping();
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, Some(&poller));
    assert!(owner.register_notification_schedule(&child("reports"), &work("w1"), Some(at(500))));

    assert_eq!(reap(&mut owner, at(100)), ReaperPause::UntilDue(at(500)));

    assert!(poller.polled.borrow().is_empty());
}

#[test]
fn a_report_due_at_this_very_moment_is_turned_by_the_pass() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let poller = RecordingPoller::stopping();
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, Some(&poller));
    assert!(owner.register_notification_schedule(&child("reports"), &work("w1"), Some(at(100))));

    assert_eq!(reap(&mut owner, at(100)), ReaperPause::UntilWoken);

    assert_eq!(*poller.polled.borrow(), vec![at(100)]);
}

#[test]
fn a_pass_that_took_a_slot_down_still_turns_a_report_that_is_due() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let poller = RecordingPoller::stopping();
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, Some(&poller));
    let child_id = child("finished");
    push_finished_slot(&mut owner, &child_id, ChildResult::Completed);
    assert!(owner.register_notification_schedule(&child_id, &work("w1"), Some(at(100))));

    reap(&mut owner, at(100));

    assert!(!owner.has_local_execution(&child_id));
    assert_eq!(*poller.polled.borrow(), vec![at(100)]);
}

#[test]
fn what_the_pass_waits_for_is_what_the_report_it_just_turned_asked_for() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let poller = RecordingPoller::rescheduling(at(900));
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, Some(&poller));
    assert!(owner.register_notification_schedule(&child("reports"), &work("w1"), Some(at(100))));

    assert_eq!(reap(&mut owner, at(100)), ReaperPause::UntilDue(at(900)));

    assert_eq!(*poller.polled.borrow(), vec![at(100)]);
}

#[test]
fn there_is_nothing_to_put_back_to_work_for_a_child_with_no_slot() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    assert!(!owner.restart_joined_slot(&child("nobody")));
    assert!(!owner.started_any());
}
