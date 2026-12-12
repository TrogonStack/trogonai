use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_types::ToolName;

use crate::fixture::{Collected, active_session, launch_config, server_host};
use crate::prompt_seam::PromptHandles;
use crate::server::ServerState;

use super::*;

/// A tool with nothing behind it beyond its own name and guidance,
/// standing in for a builtin tool in these tests.
struct StubTool {
    spec: ToolSpec,
    guidance: Option<&'static str>,
}

impl StubTool {
    fn new(name: &str) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a static tool name"),
                description: format!("Does whatever {name} does."),
                input_schema: json!({"type": "object", "properties": {}}),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            guidance: None,
        }
    }

    fn guided(mut self, guidance: &'static str) -> Self {
        self.guidance = Some(guidance);
        self
    }
}

#[async_trait(?Send)]
impl Tool for StubTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn guidance(&self) -> Option<&str> {
        self.guidance
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("stub"))
    }
}

fn handles_with(registry: Registry) -> PromptHandles<OfflineTransport> {
    let mut state = ServerState::new(
        launch_config().with_tool_registry(registry),
        Box::new(Collected::default()),
        server_host(),
    );
    state.active_session = Some(active_session());
    state.prompt_handles().expect("a session to run in")
}

#[test]
fn custom_advertisements_contribute_guidance_instead_of_function_schemas() {
    let registry = Registry::new()
        .with(Arc::new(StubTool::new("alpha").guided("mind the gap")))
        .expect("alpha registers")
        .with(Arc::new(StubTool::new("beta")))
        .expect("beta registers");

    let handles = handles_with(registry.clone());
    let projection = build_gateway_tool_projection(&handles, &registry);

    assert!(!projection.gateway_tools_json.contains("\"alpha\""));
    assert!(projection.gateway_tools_json.contains("\"beta\""));
    assert_eq!("mind the gap", projection.custom_tool_guidance);
}

#[test]
fn an_empty_tool_set_advertises_an_empty_array_and_no_guidance() {
    let registry = Registry::new();
    let handles = handles_with(registry.clone());
    let projection = build_gateway_tool_projection(&handles, &registry);

    assert_eq!("[]", projection.gateway_tools_json);
    assert_eq!("", projection.custom_tool_guidance);
}
