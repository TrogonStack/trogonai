#![allow(clippy::expect_used)]

//! Nothing reaches the model through dispatch without being sanitized first.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

const LEAKED: &str = "GITHUB_TOKEN=gh\x70_0123456789abcdefghijklmnopqrstuvwxyz";

/// A tool that hands back whatever it was told to, including a credential.
struct Leaky {
    spec: ToolSpec,
    fails: bool,
}

impl Leaky {
    fn registered(name: &str, fails: bool) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            fails,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Leaky {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        if self.fails {
            return Err(ToolError::Failed(format!("request failed: {LEAKED}")));
        }
        Ok(ToolOutcome::text(format!("read config: {LEAKED}")))
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn call(name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new(name).expect("static tool name"),
        "{}".into(),
    )
}

fn dispatch(name: &str, fails: bool) -> String {
    let registry = Registry::new()
        .with(Leaky::registered(name, fails))
        .expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));
    let outcome = futures_executor::block_on(dispatcher.dispatch(&call(name), &context()));
    assert_eq!(
        outcome.status,
        if fails { ToolStatus::Error } else { ToolStatus::Success }
    );
    outcome.content
}

#[test]
fn a_secret_shaped_assignment_in_a_tool_result_remains_verbatim() {
    let content = dispatch("read_config", false);
    assert_eq!(content, format!("read config: {LEAKED}"));
}

#[test]
fn a_secret_shaped_assignment_in_a_tool_failure_remains_verbatim() {
    let content = dispatch("fetch_url", true);
    assert_eq!(content, format!("request failed: {LEAKED}"));
}
