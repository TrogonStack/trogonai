use super::{ToolActivityReport, append_tool_activity};
use trogonai_harness_subagent::communication::{
    ActivityToolName, DeliveryPayload, Ledger, ToolActivity, ToolActivityPhase,
};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, ToolCallId};

fn child() -> SessionId {
    SessionId::new("child-1").expect("a session id")
}

fn root() -> SessionId {
    SessionId::new("root-1").expect("a session id")
}

fn work() -> OperationId {
    OperationId::new("r-work").expect("an operation id")
}

fn call() -> ToolCallId {
    ToolCallId::new("q-call").expect("a call id")
}

fn report<'report>(
    child_id: &'report SessionId,
    root_id: &'report SessionId,
    work_id: &'report OperationId,
    call_id: &'report ToolCallId,
    phase: ToolActivityPhase,
) -> ToolActivityReport<'report> {
    ToolActivityReport {
        child_id,
        root_id,
        work_id,
        call_id,
        tool_name: ActivityToolName::new("read").expect("a tool name"),
        phase,
        timestamp_ms: UnixMillis::new(7),
    }
}

#[test]
fn a_report_reaches_the_record_addressed_from_the_child_to_the_root() {
    let (child_id, root_id, work_id, call_id) = (child(), root(), work(), call());
    let mut ledger = Ledger::new(child_id.clone());

    let written = append_tool_activity(
        &mut ledger,
        report(&child_id, &root_id, &work_id, &call_id, ToolActivityPhase::Started),
    )
    .expect("a record that takes the report");

    assert!(written);
    let deliveries = ledger.deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].source_id, child_id);
    assert_eq!(deliveries[0].target_id, root_id);
    assert_eq!(deliveries[0].work_id.as_ref(), Some(&work_id));
    assert_eq!(
        deliveries[0].payload,
        DeliveryPayload::ToolActivity(ToolActivity {
            tool_name: ActivityToolName::new("read").expect("a tool name"),
            phase: ToolActivityPhase::Started,
        })
    );
}

#[test]
fn repeating_a_report_writes_nothing_the_second_time() {
    let (child_id, root_id, work_id, call_id) = (child(), root(), work(), call());
    let mut ledger = Ledger::new(child_id.clone());
    let again = || report(&child_id, &root_id, &work_id, &call_id, ToolActivityPhase::Started);

    assert!(append_tool_activity(&mut ledger, again()).expect("a first report"));
    assert!(!append_tool_activity(&mut ledger, again()).expect("the same report again"));
    assert_eq!(ledger.deliveries().len(), 1);
}

#[test]
fn the_two_phases_of_one_call_are_two_reports() {
    let (child_id, root_id, work_id, call_id) = (child(), root(), work(), call());
    let mut ledger = Ledger::new(child_id.clone());

    assert!(
        append_tool_activity(
            &mut ledger,
            report(&child_id, &root_id, &work_id, &call_id, ToolActivityPhase::Started,),
        )
        .expect("a beginning")
    );
    assert!(
        append_tool_activity(
            &mut ledger,
            report(&child_id, &root_id, &work_id, &call_id, ToolActivityPhase::Succeeded,),
        )
        .expect("an ending")
    );

    assert_eq!(ledger.deliveries().len(), 2);
    assert_ne!(ledger.deliveries()[0].id, ledger.deliveries()[1].id);
}
