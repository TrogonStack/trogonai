use std::sync::Arc;

use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_types::ToolCallId;

use super::*;

fn shell_tool(nested: bool) -> Arc<dyn Tool> {
    let input_schema = if nested {
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["request"],
            "properties": {
                "request": {
                    "oneOf": [
                        { "type": "object", "properties": { "action": { "type": "string" } } }
                    ]
                }
            }
        })
    } else {
        serde_json::json!({ "type": "object" })
    };
    struct Fixture {
        spec: ToolSpec,
    }
    #[async_trait::async_trait(?Send)]
    impl Tool for Fixture {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }
        async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
            Ok(ToolOutcome::text("ok"))
        }
    }
    Arc::new(Fixture {
        spec: ToolSpec {
            name: ToolName::new("shell").expect("name"),
            description: String::new(),
            input_schema,
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::CommandCwd,
            permission_category: None,
        },
    })
}

fn subagent_tool() -> Arc<dyn Tool> {
    struct Fixture {
        spec: ToolSpec,
    }
    #[async_trait::async_trait(?Send)]
    impl Tool for Fixture {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }
        async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
            Ok(ToolOutcome::text("ok"))
        }
    }
    Arc::new(Fixture {
        spec: ToolSpec {
            name: ToolName::new("subagent").expect("name"),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::CommandCwd,
            permission_category: None,
        },
    })
}

fn call(id: &str, name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        ToolName::new(name).expect("name"),
        arguments_json.to_owned(),
    )
}

#[test]
fn subagent_normalization_wraps_flat_run_arguments() {
    let mut registry = Registry::new();
    registry.register(subagent_tool()).expect("register");
    let calls = [call("flat", "subagent", r#"{"action":"run","task":"review"}"#)];
    let normalized = normalize_subagent_request_tool_calls(&registry, true, &calls).expect("changed");
    assert_eq!(
        normalized[0].arguments_json,
        r#"{"request":{"action":"run","task":"review"}}"#
    );
}

#[test]
fn subagent_normalization_leaves_canonical_and_legacy_arguments_alone() {
    let mut registry = Registry::new();
    registry.register(subagent_tool()).expect("register");
    let calls = [
        call(
            "message",
            "subagent",
            r#"{"request":{"action":"message","agent":"reviewer","message":"review"}}"#,
        ),
        call(
            "canonical",
            "subagent",
            r#"{"request":{"action":"run","task":"canonical"}}"#,
        ),
        call(
            "legacy",
            "subagent",
            r#"{"command":{"lifecycle":{"id":"child-4","action":"cancel"}}}"#,
        ),
    ];
    assert!(normalize_subagent_request_tool_calls(&registry, true, &calls).is_none());
}

#[test]
fn terminal_normalization_is_skipped_when_the_attempt_is_ineligible() {
    let mut registry = Registry::new();
    registry.register(shell_tool(true)).expect("register");
    let calls = [call("write", "shell", r#"{"request":{"action":"list"}}"#)];
    assert!(normalize_terminal_request_tool_calls(&registry, false, &calls).is_none());
}
