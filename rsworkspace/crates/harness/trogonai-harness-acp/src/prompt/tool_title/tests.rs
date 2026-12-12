use std::sync::{Arc, OnceLock};

use trogonai_harness_contracts::presentation::{CallPresentation, LabelArgKind};
use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_types::{ToolActivityKind, ToolCallId, ToolName};

use super::*;

struct Labelled;

#[async_trait::async_trait(?Send)]
impl Tool for Labelled {
    fn spec(&self) -> &ToolSpec {
        static SPEC: OnceLock<ToolSpec> = OnceLock::new();
        SPEC.get_or_init(|| ToolSpec {
            name: ToolName::new("read_file").expect("a tool name"),
            description: "Reads a file".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::default(),
            permission_category: None,
        })
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        unreachable!("a title never runs the tool")
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Reading", "Read")
            .naming(LabelArgKind::Path, "")
    }
}

fn call(name: &str) -> ToolCall {
    call_with(name, "{}")
}

fn call_with(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("r-call").expect("a call id"),
        ToolName::new(name).expect("a tool name"),
        arguments_json.to_owned(),
    )
}

#[test]
fn a_call_is_titled_with_what_it_acts_on() {
    let registry = Registry::new().with(Arc::new(Labelled)).expect("one tool registers");

    assert_eq!(
        describe_tool_title(&registry, &call_with("read_file", r#"{"path":"notes/todo.txt"}"#)),
        "Reading notes/todo.txt"
    );
}

#[test]
fn a_call_that_names_nothing_is_titled_with_the_action_alone() {
    let registry = Registry::new().with(Arc::new(Labelled)).expect("one tool registers");

    assert_eq!(describe_tool_title(&registry, &call("read_file")), "Reading");
}

#[test]
fn a_name_no_tool_answers_to_is_shown_as_the_model_wrote_it() {
    let registry = Registry::new();

    assert_eq!(
        describe_tool_title(&registry, &call("mcp_weather_forecast")),
        "mcp_weather_forecast"
    );
}
