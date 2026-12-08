use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::persisted_result::PersistedToolResult;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ExecutionMemory, ToolExecutionStep, ToolName, UserTurn};

use super::*;

const CHILD: &str = "child";
const PARENT: &str = "parent";

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("the test names a session")
}

fn operation(id: &str) -> OperationId {
    OperationId::new(id).expect("the test names an operation")
}

fn capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

fn started(ledger: &mut Ledger, work: &OperationId, call: &str, at: i64) {
    ledger
        .append_delivery(DeliveryInput {
            id: stable_tool_activity_id(CHILD, work.as_str(), call, ToolActivityPhase::Started),
            source_id: session(CHILD),
            target_id: session(PARENT),
            work_id: Some(work.clone()),
            operation_id: None,
            operation_identity_admitted: false,
            timestamp_ms: UnixMillis::new(at),
            payload: DeliveryPayload::ToolActivity(ToolActivity {
                tool_name: ActivityToolName::new("read_file").expect("the test names a valid tool"),
                phase: ToolActivityPhase::Started,
            }),
        })
        .expect("the test records a call going out");
}

fn turn(results: Vec<PersistedToolResult>) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("do the thing"),
        assistant: "done".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![ToolExecutionStep::new(Vec::new(), results)],
            files: Vec::new(),
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }))
}

fn result(call: &str, status: PersistedToolStatus) -> PersistedToolResult {
    PersistedToolResult::new(
        trogonai_harness_types::ToolCallId::new(call).expect("the test names a call"),
        ToolName::new("read_file").expect("the test names a tool"),
        status,
        "what it said",
    )
}

fn phases(ledger: &Ledger) -> Vec<ToolActivityPhase> {
    ledger
        .deliveries()
        .iter()
        .filter_map(|delivery| match &delivery.payload {
            DeliveryPayload::ToolActivity(activity) => Some(activity.phase),
            _ => None,
        })
        .collect()
}

fn reconcile(capability: &mut SessionChildCapability, work_id: Option<&OperationId>, history: &[HistoryTurn]) -> usize {
    let mut store = communication_store::Store::new(capability, session(CHILD));
    block_on(reconcile_tool_activity_locked(
        &mut store,
        &session(CHILD),
        work_id,
        history,
    ))
    .expect("the record admits the repair")
}

fn filed(capability: &mut SessionChildCapability, ledger: &Ledger) {
    let mut store = communication_store::Store::new(capability, session(CHILD));
    block_on(store.save(ledger)).expect("the test files a record trogonai may hold");
}

fn refiled(capability: &mut SessionChildCapability) -> Ledger {
    let mut store = communication_store::Store::new(capability, session(CHILD));
    block_on(store.load_optional())
        .expect("the record reads back")
        .expect("the test filed one")
}

#[test]
fn a_call_that_was_reported_starting_and_never_ending_gets_its_ending_written_down() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "q-call", 7);
    filed(&mut capability, &ledger);

    let repaired = reconcile(
        &mut capability,
        Some(&work),
        &[turn(vec![result("q-call", PersistedToolStatus::Success)])],
    );

    assert_eq!(repaired, 1);
    assert_eq!(
        phases(&refiled(&mut capability)),
        vec![ToolActivityPhase::Started, ToolActivityPhase::Succeeded]
    );
}

#[test]
fn an_ending_is_copied_from_when_the_call_went_out_rather_than_from_a_clock() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "q-call", 7);
    filed(&mut capability, &ledger);

    reconcile(
        &mut capability,
        Some(&work),
        &[turn(vec![result("q-call", PersistedToolStatus::Success)])],
    );

    let ledger = refiled(&mut capability);
    let ending = ledger
        .deliveries()
        .iter()
        .find(|delivery| {
            matches!(
                &delivery.payload,
                DeliveryPayload::ToolActivity(activity)
                    if activity.phase == ToolActivityPhase::Succeeded
            )
        })
        .expect("the ending was written down");
    assert_eq!(ending.timestamp_ms, UnixMillis::new(7));
    assert_eq!(ending.target_id, session(PARENT));
}

#[test]
fn a_call_that_came_back_with_a_problem_is_filed_as_failed() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "q-call", 7);
    filed(&mut capability, &ledger);

    reconcile(
        &mut capability,
        Some(&work),
        &[turn(vec![result("q-call", PersistedToolStatus::Failure)])],
    );

    assert_eq!(
        phases(&refiled(&mut capability)),
        vec![ToolActivityPhase::Started, ToolActivityPhase::Failed]
    );
}

#[test]
fn repeating_the_repair_writes_nothing_the_second_time() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "q-call", 7);
    filed(&mut capability, &ledger);
    let history = [turn(vec![result("q-call", PersistedToolStatus::Success)])];

    assert_eq!(reconcile(&mut capability, Some(&work), &history), 1);
    assert_eq!(reconcile(&mut capability, Some(&work), &history), 0);
    assert_eq!(refiled(&mut capability).deliveries().len(), 2);
}

#[test]
fn a_call_whose_beginning_was_never_recorded_is_left_alone() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "q-call", 7);
    filed(&mut capability, &ledger);

    let repaired = reconcile(
        &mut capability,
        Some(&work),
        &[turn(vec![result("call-unreported", PersistedToolStatus::Success)])],
    );

    assert_eq!(repaired, 0);
    assert_eq!(refiled(&mut capability).deliveries().len(), 1);
}

#[test]
fn only_the_newest_turn_that_touched_this_work_is_repaired() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "older-call", 3);
    started(&mut ledger, &work, "newer-call", 7);
    filed(&mut capability, &ledger);

    let repaired = reconcile(
        &mut capability,
        Some(&work),
        &[
            turn(vec![result("older-call", PersistedToolStatus::Success)]),
            turn(vec![result("newer-call", PersistedToolStatus::Success)]),
        ],
    );

    assert_eq!(repaired, 1);
    let ledger = refiled(&mut capability);
    assert!(ledger.deliveries().iter().any(|delivery| {
        delivery.id == stable_tool_activity_id(CHILD, work.as_str(), "newer-call", ToolActivityPhase::Succeeded)
    }));
    assert!(!ledger.deliveries().iter().any(|delivery| {
        delivery.id == stable_tool_activity_id(CHILD, work.as_str(), "older-call", ToolActivityPhase::Succeeded)
    }));
}

#[test]
fn a_child_that_was_not_running_a_unit_of_work_has_nothing_to_repair() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "q-call", 7);
    filed(&mut capability, &ledger);

    let repaired = reconcile(
        &mut capability,
        None,
        &[turn(vec![result("q-call", PersistedToolStatus::Success)])],
    );

    assert_eq!(repaired, 0);
    assert_eq!(refiled(&mut capability).deliveries().len(), 1);
}

#[test]
fn a_child_with_no_record_of_its_own_is_not_given_one_by_the_repair() {
    let mut capability = capability();
    let work = operation("r-work");

    let repaired = reconcile(
        &mut capability,
        Some(&work),
        &[turn(vec![result("q-call", PersistedToolStatus::Success)])],
    );

    assert_eq!(repaired, 0);
    let mut store = communication_store::Store::new(&mut capability, session(CHILD));
    assert!(
        block_on(store.load_optional())
            .expect("a child with no record reads as none")
            .is_none()
    );
}

#[test]
fn a_child_with_no_history_is_not_read_out_of_its_record() {
    let mut capability = capability();
    let work = operation("r-work");
    let mut ledger = Ledger::new(session(CHILD));
    started(&mut ledger, &work, "q-call", 7);
    filed(&mut capability, &ledger);

    assert_eq!(reconcile(&mut capability, Some(&work), &[]), 0);
    assert_eq!(refiled(&mut capability).deliveries().len(), 1);
}
