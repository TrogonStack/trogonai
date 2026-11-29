use futures_executor::block_on;
use trogonai_harness_subagent::communication::{DeliveryPayload, Ledger, TerminalState};
use trogonai_harness_subagent::communication_store;
use trogonai_harness_subagent::execution::services::ControlError;
use trogonai_harness_subagent::execution::waiter::ChildWaiter;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_subagent::notification::{NotificationPolicy, StopCondition, TerminalEvents};
use trogonai_harness_types::time::UnixMillis;

use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, TraceSink, Tracer};
use trogonai_harness_session::writable::SessionHost;

use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::Registry;
use trogonai_harness_subagent::communication::ApprovalStatus;

use crate::subagent_execution::turn_context::permission::approval_fixture::{BlockedChild, RecordingWaiter};

use super::super::fixture::{
    Borrowed, Host, Resume, StoppedPoller, adopt, calling, child, now, queue, queued_work_id, seed,
};
use super::{CloseError, ControlAccess, Execution, Owner};

/// One minute after [`now`], so a schedule registered for it is not due
/// yet and only a wake can bring it forward.
fn later() -> UnixMillis {
    UnixMillis::new(1_700_000_060_000)
}

#[test]
fn a_cleanup_the_record_refuses_leaves_the_report_schedule_to_try_again() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let work_id = queued_work_id(&borrowed, "child-a");
    // A notification the compaction will actually remove, so the manager
    // reaches its save. With an empty ledger it returns early having
    // written nothing, and no write fault can reach a write that never
    // happens.
    edit_ledger(&borrowed, "child-a", |ledger| {
        ledger
            .upsert_work_notification(work_id.clone(), reports_its_ending(), now())
            .expect("a policy the record will act on");
    });
    let poller = StoppedPoller::default();
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, Some(&poller));
    assert!(
        owner.register_notification_schedule(&child("child-a"), &work_id, Some(later())),
        "a report due later, which is what the refused cleanup below must not lose"
    );

    // Every write under the sessions directory fails from here, so the manager cannot
    // record the ending.
    borrowed.sessions_dir.faults().fail_file_sync();

    let moved = block_on(owner.stop_notification_policies(&held.as_host(), &child("child-a"), now()));

    assert!(
        moved,
        "the schedule moved, because a refused cleanup brings the report forward"
    );
    let report = block_on(owner.poll_notifications(now()));
    assert_eq!(
        report.registered, 1,
        "a record that would not take the ending keeps its schedule, so the next pass \
             tries again rather than losing the child's reports"
    );
    assert_eq!(
        report.due, 1,
        "and the schedule was brought forward to now from the later time it was \
             registered for, which is what tells a wake apart from being left alone"
    );
    assert_eq!(report.stopped, 1);
    assert_eq!(
        poller.polled(),
        vec![(child("child-a"), work_id)],
        "the surviving schedule is the child's own work, not some other child's"
    );
}

#[test]
fn a_committed_cancellation_retires_the_approval_its_child_was_waiting_on() {
    let mut fixture = BlockedChild::new();
    let borrowed = Borrowed::new();
    let waiter = Rc::new(RecordingWaiter::default());
    let request;
    {
        let host = fixture.host();
        let mut registry = Registry::new(DurableRegistry::new(fixture.store(), &host));
        request = fixture.register_pending(&mut registry, waiter.clone());
        let manager = Manager::new(fixture.store());
        let mut owner = Owner::new(fixture.store(), &manager, &borrowed.services, None);
        let mut access = ControlAccess::with_registry(&registry);
        block_on(owner.complete_committed_cancellation(&mut access, &host, &BlockedChild::child_id(), now()))
            .expect("a cancellation over a child whose approval is pending");
    }

    assert_eq!(
        fixture.approval_status(&request),
        ApprovalStatus::Cancelled,
        "the approval the child was blocked on is retired, not left Pending"
    );
    assert_eq!(
        waiter.cancellations(),
        1,
        "the turn waiting on that approval is told to stop"
    );
}

#[test]
fn committing_a_cancellation_marks_the_child_s_own_slot_and_no_other() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");
    owner.start(&child("child-b"), false).expect("a fresh slot");
    let mut access = ControlAccess::without_registry();

    block_on(owner.complete_committed_cancellation(&mut access, &held.as_host(), &child("child-a"), now()))
        .expect("a cancellation with no registry to retire");

    assert!(
        owner
            .find_slot(&child("child-a"))
            .expect("the slot just started")
            .cancel
    );
    assert!(!owner.find_slot(&child("child-b")).expect("the other slot").cancel);
}

#[test]
fn committing_a_cancellation_wakes_the_waiters_for_that_child_alone() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");
    let waiting_here = ChildWaiter::for_child(child("child-a"));
    let waiting_elsewhere = ChildWaiter::for_child(child("child-b"));
    owner.register_child_waiter(&waiting_here).expect("an open owner");
    owner.register_child_waiter(&waiting_elsewhere).expect("an open owner");
    let mut access = ControlAccess::without_registry();

    block_on(owner.complete_committed_cancellation(&mut access, &held.as_host(), &child("child-a"), now()))
        .expect("a cancellation with no registry to retire");

    assert!(waiting_here.is_signaled());
    assert!(!waiting_elsewhere.is_signaled());
}

#[test]
fn a_cancellation_committed_for_a_child_running_elsewhere_still_wakes_its_waiters() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let waiting = ChildWaiter::for_child(child("child-a"));
    owner.register_child_waiter(&waiting).expect("an open owner");
    let mut access = ControlAccess::without_registry();

    block_on(owner.complete_committed_cancellation(&mut access, &held.as_host(), &child("child-a"), now()))
        .expect("a child this owner never ran");

    assert!(owner.find_slot(&child("child-a")).is_none());
    assert!(waiting.is_signaled());
}

/// What the queued turn ended up called, read back rather than guessed.
fn edit_ledger(borrowed: &Borrowed, name: &str, edit: impl FnOnce(&mut Ledger)) {
    let mut capability = block_on(borrowed.store.open_subagent_control_writable(&child(name)))
        .expect("a writable hold on the child branch");
    let mut store = communication_store::Store::new(&mut capability, child(name));
    let mut ledger = block_on(store.load_optional())
        .expect("an outbox that reads")
        .unwrap_or_else(|| Ledger::new(child(name)));
    edit(&mut ledger);
    block_on(store.save(&ledger)).expect("a filed outbox");
}

fn ledger_of(borrowed: &Borrowed, name: &str) -> Ledger {
    let mut capability = block_on(borrowed.store.open_subagent_control_writable(&child(name)))
        .expect("a writable hold on the child branch");
    let mut store = communication_store::Store::new(&mut capability, child(name));
    block_on(store.load()).expect("an outbox that reads")
}

fn reports_its_ending() -> NotificationPolicy {
    NotificationPolicy {
        terminal: TerminalEvents::default(),
        stop_conditions: vec![StopCondition::Terminal],
        ..NotificationPolicy::default()
    }
}

#[test]
fn cancelling_a_child_with_no_record_refuses_before_touching_its_slot() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");
    let waiting = ChildWaiter::for_child(child("child-a"));
    owner.register_child_waiter(&waiting).expect("an open owner");
    let mut access = ControlAccess::without_registry();

    let refused = block_on(owner.cancel(
        &mut access,
        &held.as_host(),
        &child("child-a"),
        "the parent asked",
        now(),
    ));

    assert_eq!(refused, Err(ControlError::ChildNotFound));
    assert!(
        !owner
            .find_slot(&child("child-a"))
            .expect("the slot just started")
            .cancel
    );
    assert!(!waiting.is_signaled());
}

#[test]
fn a_durable_cancellation_names_a_missing_child_rather_than_a_broken_store() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let access = ControlAccess::without_registry();

    let refused =
        block_on(owner.cancel_durable(&access, &held.as_host(), &child("child-a"), "the parent asked", now()));

    assert_eq!(refused, Err(ControlError::ChildNotFound));
}

#[test]
fn a_durable_cancellation_with_nothing_queued_answers_zero() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let access = ControlAccess::without_registry();

    let count = block_on(owner.cancel_durable(&access, &held.as_host(), &child("child-a"), "the parent asked", now()))
        .expect("a child whose record opens");

    assert_eq!(count, 0);
}

#[test]
fn cancelling_a_child_with_a_queued_turn_retires_the_turn_and_marks_the_slot() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");
    let mut access = ControlAccess::without_registry();

    let count = block_on(owner.cancel(
        &mut access,
        &held.as_host(),
        &child("child-a"),
        "the parent asked",
        now(),
    ))
    .expect("a child whose record opens");

    assert_eq!(count, 1);
    assert!(
        owner
            .find_slot(&child("child-a"))
            .expect("the slot just started")
            .cancel
    );
}

#[test]
fn a_cancellation_that_already_happened_cancels_nothing_the_second_time() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let access = ControlAccess::without_registry();

    let first = block_on(owner.cancel_durable(&access, &held.as_host(), &child("child-a"), "the parent asked", now()))
        .expect("a child whose record opens");
    let again = block_on(owner.cancel_durable(&access, &held.as_host(), &child("child-a"), "the parent asked", now()))
        .expect("a record that is still there");

    assert_eq!(first, 1);
    assert_eq!(again, 0);
}

#[test]
fn detaching_a_child_the_manager_refuses_reports_that_refusal() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    let refused = block_on(owner.detach(&held.as_host(), &child("child-a"), &calling("parent-id", "op-detach")));

    assert!(refused.is_err());
}

#[test]
fn closing_a_child_the_manager_refuses_reports_that_refusal() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let mut access = ControlAccess::without_registry();

    let refused = block_on(owner.close(
        &mut access,
        &resume.as_access(),
        &held.as_host(),
        &child("child-a"),
        &calling("parent-id", "op-close"),
    ));

    assert!(matches!(refused, Err(CloseError::Refused(_))));
}

#[test]
fn a_close_the_manager_commits_finishes_the_close_rather_than_only_reporting_it() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    let resume = Resume::new(&held);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let waiting = ChildWaiter::for_child(child("child-a"));
    owner.register_child_waiter(&waiting).expect("an open owner");
    let mut access = ControlAccess::without_registry();

    let closed = block_on(owner.close(
        &mut access,
        &resume.as_access(),
        &held.as_host(),
        &child("child-a"),
        &calling("parent-id", "op-close"),
    ))
    .expect("a child the manager agrees to close");

    assert!(
        matches!(closed, Execution::Receipt(_)),
        "the manager committed the close"
    );
    assert!(
        waiting.is_signaled(),
        "a committed close finishes the close, it does not merely report the receipt"
    );
}

#[test]
fn a_committed_close_takes_down_a_slot_that_is_still_live() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let resume = Resume::new(&held);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner
        .start(&child("child-a"), false)
        .expect("an owner that will take a child");
    assert!(
        owner
            .find_slot(&child("child-a"))
            .is_some_and(|slot| !slot.is_finished()),
        "the child holds a live slot before the close, which is the whole point of this test"
    );
    let waiting = ChildWaiter::for_child(child("child-a"));
    owner.register_child_waiter(&waiting).expect("an open owner");
    let mut access = ControlAccess::without_registry();

    let closed = block_on(owner.close(
        &mut access,
        &resume.as_access(),
        &held.as_host(),
        &child("child-a"),
        &calling("parent-id", "op-close"),
    ))
    .expect("a child the manager agrees to close");

    assert!(matches!(closed, Execution::Receipt(_)));
    assert!(
        owner.find_slot(&child("child-a")).is_none(),
        "the close drove the live slot to a stop and collected it, rather than returning over the top of a still-running child"
    );
    assert!(waiting.is_signaled());
}

/// How many turns were started on a child while `sink` was collecting.
///
/// `begin_processing` writes this line once per [`Owner::run_one`], before
/// the queue is looked at, so it counts passes through the run loop rather
/// than turns that found work. That is the quantity in question here: the
/// pass a close is meant to prevent finds nothing to do, so nothing further
/// down the run reaches a seam a double could count.
fn turns_started(sink: &CapturingTraceSink) -> usize {
    sink.lines()
        .iter()
        .filter(|line| line.contains("begin processing off queue"))
        .count()
}

#[test]
fn a_close_committed_under_a_pending_wake_does_not_start_the_child_again() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let resume = Resume::new(&held);
    let sink = Arc::new(CapturingTraceSink::new());
    let base = held.as_host();
    let tracer = Arc::new(Tracer::new(Arc::clone(base.clock)).with_sink(Arc::clone(&sink) as Arc<dyn TraceSink>));
    let host = SessionHost {
        tracer: &tracer,
        ..base
    };
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner
        .start(&child("child-a"), false)
        .expect("an owner that will take a child");
    let slot = owner
        .slots
        .iter_mut()
        .find(|slot| slot.child_id == child("child-a"))
        .expect("the live slot this close has to hold down");
    slot.wake_requested = true;
    let mut access = ControlAccess::without_registry();

    block_on(owner.close(
        &mut access,
        &resume.as_access(),
        &host,
        &child("child-a"),
        &calling("parent-id", "op-close"),
    ))
    .expect("a child the manager agrees to close");

    assert_eq!(
        turns_started(&sink),
        1,
        "a close that commits while a wake is pending starts the child once and stops there, \
             rather than honouring the wake and opening a turn the close has already decided \
             will not finish"
    );
}

#[test]
fn a_close_committed_under_a_pending_wake_still_leaves_no_slot_behind() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let resume = Resume::new(&held);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner
        .start(&child("child-a"), false)
        .expect("an owner that will take a child");
    let slot = owner
        .slots
        .iter_mut()
        .find(|slot| slot.child_id == child("child-a"))
        .expect("the live slot this close has to hold down");
    // A wake asked for underneath the close, which is the state the close
    // has to survive rather than a state any other test here reaches.
    //
    // The end state is all this asserts, and the end state alone cannot
    // tell whether `complete_committed_close` set `shutdown`: without the
    // flag `slot_main` restarts once, clears `wake_requested` on the way
    // round, and the second pass settles here anyway. The extra pass is
    // what the flag actually prevents, and it is pinned separately by
    // `a_close_committed_under_a_pending_wake_does_not_start_the_child_again`.
    slot.wake_requested = true;
    let mut access = ControlAccess::without_registry();

    block_on(owner.close(
        &mut access,
        &resume.as_access(),
        &held.as_host(),
        &child("child-a"),
        &calling("parent-id", "op-close"),
    ))
    .expect("a child the manager agrees to close");

    assert!(
        owner.find_slot(&child("child-a")).is_none(),
        "a close that commits while a wake is pending still ends with nothing here claiming \
             to run the child, rather than leaving the woken slot in place"
    );
}

#[test]
fn a_committed_close_with_no_local_slot_still_finishes_without_a_worker_to_stop() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let waiting = ChildWaiter::for_child(child("child-a"));
    owner.register_child_waiter(&waiting).expect("an open owner");
    let mut access = ControlAccess::without_registry();

    block_on(owner.complete_committed_close(
        &mut access,
        &resume.as_access(),
        &held.as_host(),
        &child("child-a"),
        now(),
    ))
    .expect("a close committed against a child with nothing running locally");

    assert!(owner.find_slot(&child("child-a")).is_none());
    assert!(
        waiting.is_signaled(),
        "the waiters for that child are still told, even with no slot to hold down"
    );
}

#[test]
fn a_cancellation_files_the_terminal_delivery_the_child_s_reports_were_promised() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let work_id = queued_work_id(&borrowed, "child-a");
    edit_ledger(&borrowed, "child-a", |ledger| {
        ledger
            .upsert_work_notification(work_id, reports_its_ending(), now())
            .expect("a policy the record will act on");
    });
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let access = ControlAccess::without_registry();

    let count = block_on(owner.cancel_durable(&access, &held.as_host(), &child("child-a"), "the parent asked", now()))
        .expect("a child whose record opens");

    assert_eq!(count, 1);
    assert!(
        ledger_of(&borrowed, "child-a")
            .deliveries()
            .iter()
            .any(|delivery| matches!(delivery.payload, DeliveryPayload::Terminal(TerminalState::Cancelled))),
        "the cancelled turn had a report promised for its ending, and reconciliation is what files it"
    );
}

#[test]
fn detaching_a_child_compacts_the_reports_it_will_never_send() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let work_id = queued_work_id(&borrowed, "child-a");
    edit_ledger(&borrowed, "child-a", |ledger| {
        ledger
            .upsert_work_notification(work_id, reports_its_ending(), now())
            .expect("a policy the record will act on");
    });
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    let detached = block_on(owner.detach(&held.as_host(), &child("child-a"), &calling("parent-id", "op-detach")))
        .expect("a child the manager agrees to detach");

    assert!(matches!(detached, Execution::Receipt(_)));
    assert!(
        ledger_of(&borrowed, "child-a").work_notifications().is_empty(),
        "a detached child reports to nobody, so its schedule is compacted rather than left to fire"
    );
}

#[test]
fn a_committed_close_compacts_the_reports_the_child_will_never_send() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let work_id = queued_work_id(&borrowed, "child-a");
    edit_ledger(&borrowed, "child-a", |ledger| {
        ledger
            .upsert_work_notification(work_id, reports_its_ending(), now())
            .expect("a policy the record will act on");
    });
    let resume = Resume::new(&held);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let mut access = ControlAccess::without_registry();

    block_on(owner.close(
        &mut access,
        &resume.as_access(),
        &held.as_host(),
        &child("child-a"),
        &calling("parent-id", "op-close"),
    ))
    .expect("a child the manager agrees to close");

    assert!(
        ledger_of(&borrowed, "child-a").work_notifications().is_empty(),
        "a closed child reports to nobody, so its schedule is compacted rather than left to fire"
    );
}
