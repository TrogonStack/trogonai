use async_trait::async_trait;
use trogonai_harness_contracts::{PermissionTarget, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_types::ToolCallId;

use super::*;

struct Named(ToolSpec);

impl Named {
    fn tool(name: &'static str) -> Arc<dyn Tool> {
        Arc::new(Self(ToolSpec {
            name: ToolName::from_static(name),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
            risk: ToolRisk::Reversible,
            permission_target: PermissionTarget::ToolName,
            permission_category: None,
        }))
    }
}

#[async_trait(?Send)]
impl Tool for Named {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }
}

fn script_call(name: &'static str) -> ToolCall {
    ToolCall::local(
        ToolCallId::from_static("script"),
        ToolName::from_static(name),
        r#"{"code":"return 1"}"#.to_owned(),
    )
}

#[test]
fn a_script_called_by_its_retired_name_becomes_a_call_to_the_current_tool() {
    let registry = Registry::new().with(Named::tool("run_script")).expect("one tool");
    let old = script_call("mcp_run_script");

    let current = registry.canonical_call(&old).expect("the call is renamed");

    assert_eq!(current.name.as_str(), "run_script");
    assert_eq!(current.id, old.id);
    assert_eq!(current.arguments_json, old.arguments_json);
    assert_eq!(
        registry.canonical_call(&current),
        None,
        "a current call is left as it is"
    );
}

#[test]
fn the_retired_name_is_left_alone_when_no_script_is_offered_or_a_tool_holds_it() {
    let old = script_call("mcp_run_script");
    let without = Registry::new().with(Named::tool("read_file")).expect("one tool");
    assert_eq!(without.canonical_call(&old), None);

    let held = Registry::new()
        .with(Named::tool("run_script"))
        .and_then(|registry| registry.with(Named::tool("mcp_run_script")))
        .expect("two tools");
    assert_eq!(held.canonical_call(&old), None);
}
