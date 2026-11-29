use std::time::{Duration, SystemTime};

use trogonai_harness_gateway::NetworkCallKind;
use trogonai_harness_tooling::ToolCallOutcome;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn network_call() -> TracedNetworkCall {
    TracedNetworkCall::new(
        NetworkCallKind::Gateway,
        SystemTime::UNIX_EPOCH,
        Duration::from_millis(12),
    )
    .asking("anthropic/claude-opus-5")
}

fn tool_call() -> TracedToolCall {
    TracedToolCall::finished(
        ToolCallId::new("q-call").expect("a valid call id"),
        &ToolName::new("read").expect("a valid tool name"),
        SystemTime::UNIX_EPOCH,
        Duration::from_millis(3),
        ToolCallOutcome::Succeeded,
        "{}",
        "ok",
    )
}

#[test]
fn a_session_that_has_done_nothing_reports_nothing() {
    assert!(SessionDiagnostics::new().is_empty());
}

#[test]
fn both_kinds_of_call_are_reported_from_the_same_session() {
    let mut diagnostics = SessionDiagnostics::new();
    diagnostics.record_network_call(network_call());
    diagnostics.record_tool_call(tool_call());

    assert_eq!(diagnostics.network_calls().len(), 1);
    assert_eq!(diagnostics.tool_calls().len(), 1);
    assert!(!diagnostics.is_empty());
}

#[test]
fn clearing_a_session_forgets_both_rings_and_not_just_one() {
    let mut diagnostics = SessionDiagnostics::new();
    diagnostics.record_network_call(network_call());
    diagnostics.record_tool_call(tool_call());
    diagnostics.clear();

    assert!(diagnostics.network_calls().is_empty());
    assert!(diagnostics.tool_calls().is_empty());
    assert_eq!(diagnostics.network_lifetime_stats().total_calls, 0);
    assert_eq!(diagnostics.tool_call_lifetime_stats().total_calls, 0);
    assert!(diagnostics.network_turn_rollups().is_empty());
}
