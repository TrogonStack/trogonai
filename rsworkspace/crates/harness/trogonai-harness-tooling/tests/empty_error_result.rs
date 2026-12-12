#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Failed dispatches always carry provider-readable text.

use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

struct EmptyFailure(ToolSpec);

#[async_trait(?Send)]
impl Tool for EmptyFailure {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        match arguments["kind"].as_str().expect("kind") {
            "result" => Ok(ToolOutcome::text(" \n\t").as_error()),
            "error" => Err(ToolError::Failed(String::new())),
            "denied" => Err(ToolError::Denied(String::new())),
            _ => Ok(ToolOutcome::text("")),
        }
    }
}

#[test]
fn empty_error_results_become_meaningful_provider_text() {
    let name = ToolName::new("broken").unwrap();
    let mut registry = Registry::new();
    registry
        .register(Arc::new(EmptyFailure(ToolSpec {
            name: name.clone(),
            description: "Fixture".into(),
            input_schema: serde_json::json!({"type":"object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::ToolName,
            permission_category: None,
        })))
        .unwrap();
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));
    let context = ToolContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("session").unwrap(),
        call_id: ToolCallId::new("call").unwrap(),
        mode: PermissionMode::Auto,
        workspace_roots: Vec::new(),
        home: None,
        tool_result_store: None,
    };
    for kind in ["result", "error", "denied"] {
        let call = ToolCall::local(
            context.call_id.clone(),
            name.clone(),
            serde_json::json!({"kind":kind}).to_string(),
        );
        let result = block_on(dispatcher.dispatch(&call, &context));
        assert_ne!(result.status, ToolStatus::Success);
        assert!(result.content.contains("broken"), "{kind}: {:?}", result.content);
        assert!(
            result.content.contains("without a message"),
            "{kind}: {:?}",
            result.content
        );
    }
    let call = ToolCall::local(context.call_id.clone(), name, r#"{"kind":"success"}"#.into());
    let result = block_on(dispatcher.dispatch(&call, &context));
    assert_eq!(result.status, ToolStatus::Success);
    assert!(result.content.is_empty());
}
