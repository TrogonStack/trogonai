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

fn request_tool_names(handles: &PromptHandles<OfflineTransport>, registry: &Registry) -> Vec<String> {
    tool_advertisement(handles, registry)
        .offered_specs()
        .iter()
        .map(|spec| spec.name.as_str().to_owned())
        .collect()
}

#[test]
fn a_guided_tool_contributes_its_guidance_and_stays_on_the_request_tool_list() {
    let registry = Registry::new()
        .with(Arc::new(StubTool::new("alpha").guided("mind the gap")))
        .expect("alpha registers")
        .with(Arc::new(StubTool::new("beta")))
        .expect("beta registers");

    let handles = handles_with(registry.clone());
    let projection = build_gateway_tool_projection(&handles, &registry);

    assert_eq!(vec!["alpha", "beta"], request_tool_names(&handles, &registry));
    assert_eq!("mind the gap", projection.custom_tool_guidance);
}

#[test]
fn an_empty_tool_set_offers_no_request_tools_and_no_guidance() {
    let registry = Registry::new();
    let handles = handles_with(registry.clone());
    let projection = build_gateway_tool_projection(&handles, &registry);

    assert!(request_tool_names(&handles, &registry).is_empty());
    assert_eq!("", projection.custom_tool_guidance);
}
