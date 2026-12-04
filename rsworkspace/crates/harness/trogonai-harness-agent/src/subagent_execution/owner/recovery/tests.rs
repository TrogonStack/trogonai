use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::log_markers::SESSION_LOCK_FILE;
use trogonai_harness_subagent::communication::{DeliveryPayload, TerminalState};
use trogonai_harness_subagent::execution::recovery::ChildResult;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::time::UnixMillis;

use super::super::fixture::{Borrowed, Host, Resume, adopt, child, seed};
use super::*;

/// The directory the seed made for a child, as the memory host holds it.
fn session_dir(borrowed: &Borrowed, name: &str) -> Arc<MemoryPrivateDir> {
    borrowed.sessions_dir.dir(name).expect("the seeded child's directory")
}

/// Holds the child's writer lock, as another process would hold it.
///
/// The directory is reached rather than made: starting a session over a
/// name that already exists is refused with `SessionStartError::AlreadyExists`,
/// so one put there first would fail the seed instead of being adopted by
/// it.
fn hold_session_lock(borrowed: &Borrowed, name: &str) {
    session_dir(borrowed, name).hold_lock(SESSION_LOCK_FILE);
}

/// Lets that lock go, as the process holding it would.
fn release_session_lock(borrowed: &Borrowed, name: &str) {
    session_dir(borrowed, name).release_lock(SESSION_LOCK_FILE);
}

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("a valid session id")
}

fn operation(id: &str) -> OperationId {
    OperationId::new(id).expect("a valid operation id")
}

fn work(id: &str) -> WorkId {
    WorkId::new(id).expect("a valid work id")
}

fn queued(id: &str, status: QueueStatus) -> QueuedMessage {
    let mut message = QueuedMessage::new(operation(id), session("parent"), "do the thing", UnixMillis::new(1));
    message.status = status;
    message
}

fn delivery(id: &str, sequence: u64) -> Delivery {
    Delivery {
        sequence,
        revision: 1,
        id: operation(id),
        source_id: session("child"),
        target_id: session("parent"),
        work_id: None,
        operation_id: None,
        timestamp_ms: UnixMillis::new(1),
        payload: DeliveryPayload::Terminal(TerminalState::Completed),
    }
}

fn answered() -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("do the thing"),
        "done",
    )))
}

fn interrupted() -> HistoryTurn {
    HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new(
        "do the thing",
    ))))
}

#[test]
fn an_empty_queue_has_nothing_pending() {
    assert!(!has_pending(&[]));
}

#[test]
fn a_queue_of_turns_already_dealt_with_has_nothing_pending() {
    let queue = [
        queued("op-1", QueueStatus::Completed),
        queued("op-2", QueueStatus::Cancelled),
        queued("op-3", QueueStatus::Running),
    ];
    assert!(!has_pending(&queue));
}

#[test]
fn one_pending_turn_anywhere_in_the_queue_is_enough() {
    let queue = [
        queued("op-1", QueueStatus::Completed),
        queued("op-2", QueueStatus::Pending),
    ];
    assert!(has_pending(&queue));
}

#[test]
fn restart_recovery_never_promotes_a_committed_interrupted_transcript_to_completion() {
    // The work id alone does not say the work finished, and an interrupted last turn is the
    // record that says it did not.
    let interrupted_history = [answered(), interrupted()];
    assert_eq!(
        completed_work_id_for_recovery(Some(&work("work-id")), &interrupted_history),
        None
    );

    let completed_history = [interrupted(), answered()];
    assert_eq!(
        completed_work_id_for_recovery(Some(&work("work-id")), &completed_history),
        Some(operation("work-id"))
    );
}

#[test]
fn a_work_id_no_queued_item_could_be_keyed_by_completes_nothing() {
    // A work id may carry whitespace; an operation id may not, so no item in the queue can
    // be called this.
    let spaced = work("work id");
    assert_eq!(completed_work_id_for_recovery(Some(&spaced), &[answered()]), None);
}

#[test]
fn a_session_that_was_never_given_work_has_none_to_complete() {
    assert_eq!(completed_work_id_for_recovery(None, &[answered()]), None);
}

#[test]
fn a_session_with_no_history_has_no_record_that_its_work_finished() {
    assert_eq!(completed_work_id_for_recovery(Some(&work("work-id")), &[]), None);
}

#[test]
fn a_delivery_is_found_by_its_own_name_and_not_a_neighbours() {
    let deliveries = [delivery("op-1", 1), delivery("op-2", 2)];

    assert_eq!(
        find_delivery_by_id(&deliveries, &operation("op-2")).map(|found| found.sequence),
        Some(2)
    );
    assert_eq!(find_delivery_by_id(&deliveries, &operation("op-3")), None);
    assert_eq!(find_delivery_by_id(&[], &operation("op-1")), None);
}

/// A child this owner is running, whose session another process holds.
///
/// There is no concurrency here to get it from: `start` takes no lock and `slot_main` does
/// not run until `join` awaits it, so the lock is held directly and the slot is what
/// `start` leaves behind.
fn owner_over_a_held_child<'a>(borrowed: &'a Borrowed, held: &Host, manager: &'a Manager<'a>, name: &str) -> Owner<'a> {
    seed(borrowed, held, &["parent", name]);
    adopt(manager, held, "parent", name);
    hold_session_lock(borrowed, name);
    let mut owner = Owner::new(&borrowed.store, manager, &borrowed.services, None);
    owner
        .start(&child(name), false)
        .expect("a slot for a child this owner runs");
    owner
}

#[test]
fn a_child_this_owner_is_running_is_counted_busy_without_being_marked() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    let manager = Manager::new(&borrowed.store);
    let mut owner = owner_over_a_held_child(&borrowed, &held, &manager, "local-live-child");

    let report = block_on(owner.recover(&resume.as_access(), &held.as_host(), UnixMillis::new(8)));

    assert_eq!(report.sessions_external_busy, 1);
    assert!(
        !owner.recovery_external_busy.contains(&child("local-live-child")),
        "a child with a slot here is not somebody else's to claim"
    );
}

#[test]
fn a_child_with_no_slot_here_is_marked_as_somebody_elses() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    let manager = Manager::new(&borrowed.store);
    seed(&borrowed, &held, &["parent", "foreign-child"]);
    adopt(&manager, &held, "parent", "foreign-child");
    hold_session_lock(&borrowed, "foreign-child");
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    let report = block_on(owner.recover(&resume.as_access(), &held.as_host(), UnixMillis::new(8)));

    assert_eq!(report.sessions_external_busy, 1);
    assert!(
        owner.recovery_external_busy.contains(&child("foreign-child")),
        "nothing here is running it, so somebody else is"
    );
}

#[test]
fn a_child_that_let_its_session_go_reconciles_on_the_next_pass() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    let manager = Manager::new(&borrowed.store);
    let mut owner = owner_over_a_held_child(&borrowed, &held, &manager, "local-live-child");
    let while_held = block_on(owner.recover(&resume.as_access(), &held.as_host(), UnixMillis::new(8)));

    release_session_lock(&borrowed, "local-live-child");
    let joined = block_on(owner.join(&child("local-live-child"), &resume.as_access(), &held.as_host()));
    let settled = block_on(owner.recover(&resume.as_access(), &held.as_host(), UnixMillis::new(9)));

    assert_eq!(
        while_held.sessions_external_busy, 1,
        "the pass before the release saw the lock, so the release is what moved"
    );
    assert_eq!(
        joined,
        Ok(ChildResult::NoWork),
        "the session was taken up and found nothing queued, not refused as held"
    );
    assert!(settled.fully_reconciled());
    assert!(!owner.recovery_external_busy.contains(&child("local-live-child")));
}

#[test]
fn marking_a_child_held_is_news_only_the_first_time() {
    let mut held = ExternalBusySet::new();

    assert!(held.mark(session("child-1")));
    assert!(!held.mark(session("child-1")));
    assert_eq!(held.len(), 1);
    assert!(held.contains(&session("child-1")));
}

#[test]
fn clearing_a_child_reports_whether_it_had_been_held() {
    let mut held = ExternalBusySet::new();
    held.mark(session("child-1"));

    assert!(held.clear(&session("child-1")));
    assert!(!held.clear(&session("child-1")));
    assert!(held.is_empty());
}

#[test]
fn clearing_a_child_leaves_the_others_held() {
    let mut held = ExternalBusySet::new();
    held.mark(session("child-1"));
    held.mark(session("child-2"));

    assert!(held.clear(&session("child-1")));

    assert!(!held.contains(&session("child-1")));
    assert!(held.contains(&session("child-2")));
    assert_eq!(held.iter().collect::<Vec<_>>(), vec![&session("child-2")]);
}
