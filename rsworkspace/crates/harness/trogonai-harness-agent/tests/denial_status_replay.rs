//! Explicit execution denial provenance survives public transcript accounting.

#![allow(clippy::unwrap_used)]

use trogonai_harness_agent::execution_memory::build_execution_memory;
use trogonai_harness_agent::tool_batch::{StepBatch, TurnSuffix};
use trogonai_harness_agent::tool_contracts::{ToolExecutionResult, ToolFailureKind};
use trogonai_harness_contracts::failure::PermissionDenied;
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::{Message, ToolCall, ToolCallId, ToolName, ToolResultMemory, ToolStatus};

#[test]
fn actual_denial_flags_survive_accounting_without_reclassifying_error_bodies() {
    let calls: Vec<_> = (0..5)
        .map(|i| {
            ToolCall::local(
                ToolCallId::new(format!("call-{i}")).unwrap(),
                ToolName::new("read_file").unwrap(),
                r#"{"path":"report.txt"}"#.to_owned(),
            )
        })
        .collect();
    let body = PermissionDenied::new(ToolName::new("read_file").unwrap(), DenialReason::UserDenied).to_json();
    let denied_flag = ToolExecutionResult {
        denied: true,
        ..ToolExecutionResult::failure(&body)
    };
    let denied_kind = ToolExecutionResult {
        failure_kind: ToolFailureKind::Denied,
        ..ToolExecutionResult::failure(&body)
    };
    let executions = [
        denied_flag,
        denied_kind,
        ToolExecutionResult::failure(&body),
        ToolExecutionResult::cancelled(),
        ToolExecutionResult::success("read the file"),
    ];
    let mut suffix = TurnSuffix::new();
    suffix.append_assistant_step(None, calls.clone());
    let mut batch = StepBatch::new();
    for (call, execution) in calls.iter().zip(executions) {
        suffix.append_ordinary_executed_result(
            &Registry::new(),
            &mut batch,
            call,
            &execution.model_output,
            ToolResultMemory::inline(execution.model_output.len(), execution.model_output.len(), false),
            &execution,
            None,
        );
    }
    let statuses: Vec<_> = suffix
        .messages()
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult { status, .. } => Some(*status),
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        [
            ToolStatus::Denied,
            ToolStatus::Denied,
            ToolStatus::Error,
            ToolStatus::Error,
            ToolStatus::Success
        ]
    );
    let persisted = build_execution_memory(&FixedClock::new(), suffix.messages()).unwrap();
    let results = &persisted.tool_steps[0].tool_results;
    assert_eq!(
        results.iter().map(|r| r.status.label()).collect::<Vec<_>>(),
        ["denied", "denied", "failure", "failure", "success"]
    );
    assert_eq!(
        persisted.files.iter().map(|f| f.status.label()).collect::<Vec<_>>(),
        ["denied", "denied", "failure", "failure", "success"]
    );
    assert!(persisted.files.iter().all(|f| !f.model_view_covers_full_file));
}
