//! One rule set decides both what the model is offered and what it may run.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    PermissionAction, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet, RuleGate};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

struct Stub(ToolSpec);

impl Stub {
    fn registered(name: &str, risk: ToolRisk, permission_target: PermissionTarget) -> Arc<dyn Tool> {
        Arc::new(Self(ToolSpec {
            name: ToolName::new(name).expect("static tool name"),
            description: String::new(),
            input_schema: serde_json::json!({}),
            permission_target,
            risk,
            permission_category: None,
        }))
    }
}

#[async_trait(?Send)]
impl Tool for Stub {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("ran"))
    }
}

fn dispatcher(rules: &[(&str, &str, PermissionAction)]) -> Dispatcher {
    let registry = Registry::new()
        .with(Stub::registered(
            "run_command",
            ToolRisk::Irreversible,
            PermissionTarget::CommandCwd,
        ))
        .expect("registered")
        .with(Stub::registered(
            "web_search",
            ToolRisk::ReadOnly,
            PermissionTarget::ToolName,
        ))
        .expect("registered");
    let gate = RuleGate::new(PermissionRuleSet::new(
        rules
            .iter()
            .map(|(permission, pattern, action)| PermissionRule::new(*permission, *pattern, *action))
            .collect(),
    ));
    Dispatcher::new(registry, Arc::new(gate))
}

fn context(mode: PermissionMode) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn advertised_names(dispatcher: &Dispatcher, mode: PermissionMode) -> Vec<String> {
    dispatcher
        .advertised(&context(mode).host, mode)
        .into_iter()
        .map(|spec| spec.name.to_string())
        .collect()
}

#[test]
fn a_wholly_denied_tool_is_never_offered_to_the_model() {
    let dispatcher = dispatcher(&[("bash", "*", PermissionAction::Deny)]);

    assert_eq!(
        advertised_names(&dispatcher, PermissionMode::Auto),
        vec!["web_search"],
        "a tool whose every call would be refused is not worth a turn to discover"
    );
}

#[test]
fn a_tool_that_is_offered_is_a_tool_that_can_run() {
    let dispatcher = dispatcher(&[("bash", "/w::git *", PermissionAction::Allow)]);

    assert!(advertised_names(&dispatcher, PermissionMode::Auto).contains(&"run_command".to_string()));

    let call = ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new("run_command").expect("static tool name"),
        r#"{"command":"git status"}"#.into(),
    );
    let outcome = futures_executor::block_on(dispatcher.dispatch(&call, &context(PermissionMode::Auto)));
    assert_eq!(outcome.status, ToolStatus::Success, "{outcome:?}");
}

#[test]
fn a_wildcard_exception_advertises_only_the_calls_the_gate_permits() {
    let dispatcher = dispatcher(&[
        ("bash", "*", PermissionAction::Deny),
        ("bash", "/w::npm *", PermissionAction::Allow),
    ]);

    assert!(advertised_names(&dispatcher, PermissionMode::Auto).contains(&"run_command".to_string()));

    for (command, expected) in [
        ("npm test", ToolStatus::Success),
        ("npm test && echo marker", ToolStatus::Denied),
        ("git status", ToolStatus::Denied),
    ] {
        let call = ToolCall::local(
            ToolCallId::new("c1").expect("static call id"),
            ToolName::new("run_command").expect("static tool name"),
            serde_json::json!({"command": command}).to_string(),
        );
        let outcome = futures_executor::block_on(dispatcher.dispatch(&call, &context(PermissionMode::Auto)));
        assert_eq!(outcome.status, expected, "{command:?}: {outcome:?}");
    }
}

#[test]
fn the_advertised_list_and_the_gate_cannot_be_given_different_policies() {
    let dispatcher = dispatcher(&[("bash", "*", PermissionAction::Deny)]);

    let call = ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new("run_command").expect("static tool name"),
        r#"{"command":"git status"}"#.into(),
    );
    let outcome = futures_executor::block_on(dispatcher.dispatch(&call, &context(PermissionMode::Auto)));

    assert_eq!(outcome.status, ToolStatus::Denied);
    assert!(
        !advertised_names(&dispatcher, PermissionMode::Auto).contains(&"run_command".to_string()),
        "the tool the gate refuses is the tool the projection hides, because they read one rule set"
    );
}

#[test]
fn yolo_offers_everything_the_rules_deny() {
    let dispatcher = dispatcher(&[("*", "*", PermissionAction::Deny)]);

    assert_eq!(
        advertised_names(&dispatcher, PermissionMode::Yolo).len(),
        2,
        "rules do not apply in yolo, so hiding a tool would hide one that will run"
    );
}
