use std::path::PathBuf;

use trogonai_harness_contracts::{PermissionMode, ToolAdvertisement};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

/// Answers every call with the same decision.
struct Answering(PermissionDecision);

impl ToolAdvertisement for Answering {
    fn advertises(&self, _: &ToolSpec, _: PermissionMode) -> bool {
        true
    }
}

#[async_trait::async_trait]
impl PermissionGate for Answering {
    async fn evaluate(&self, _: &ToolSpec, _: bool, _: &serde_json::Value, _: &ToolContext) -> PermissionDecision {
        self.0.clone()
    }
}

fn ask() -> PermissionDecision {
    PermissionDecision::Ask {
        reason: "ask".to_owned(),
        suggested_grants: Vec::new(),
    }
}

fn gate(inner: PermissionDecision) -> AdmittedCallGate {
    let call = call("mcp_echo", r#"{"x":1}"#);
    AdmittedCallGate {
        inner: Arc::new(Answering(inner)),
        session_id: SessionId::new("s1").expect("a session id"),
        call_id: call.id,
        name: call.name,
        arguments: Some(serde_json::json!({"x": 1})),
    }
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("a tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
        risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
        permission_category: None,
    }
}

fn context(call_id: &str) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("a session id"),
        call_id: ToolCallId::new(call_id).expect("a call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn judged(
    gate: &AdmittedCallGate,
    name: &str,
    arguments: serde_json::Value,
    context: &ToolContext,
) -> PermissionDecision {
    futures_executor::block_on(gate.evaluate_execution(&spec(name), true, &arguments, context))
}

#[test]
fn only_the_exact_approved_call_is_allowed() {
    let gate = gate(ask());
    let approved = serde_json::json!({"x": 1});
    assert!(matches!(
        judged(&gate, "mcp_echo", approved.clone(), &context("q-call")),
        PermissionDecision::Allow { .. }
    ));
    for (name, arguments, call_id) in [
        ("mcp_echo", serde_json::json!({"x": 2}), "q-call"),
        ("mcp_other", approved.clone(), "q-call"),
        ("mcp_echo", approved.clone(), "z-call"),
    ] {
        assert!(
            matches!(
                judged(&gate, name, arguments, &context(call_id)),
                PermissionDecision::Ask { .. }
            ),
            "{name} {call_id}"
        );
    }
}

#[test]
fn a_cancelled_call_is_not_allowed() {
    let gate = gate(ask());
    let context = context("q-call");
    context.cancel.cancel();
    assert!(matches!(
        judged(&gate, "mcp_echo", serde_json::json!({"x": 1}), &context),
        PermissionDecision::Ask { .. }
    ));
}

#[test]
fn a_rule_that_denies_still_wins() {
    let gate = gate(PermissionDecision::Deny {
        reason: "no".to_owned(),
        denial: DenialReason::PolicyDenied,
        rule: None,
    });
    assert!(matches!(
        judged(&gate, "mcp_echo", serde_json::json!({"x": 1}), &context("q-call")),
        PermissionDecision::Deny {
            denial: DenialReason::PolicyDenied,
            ..
        }
    ));
}
