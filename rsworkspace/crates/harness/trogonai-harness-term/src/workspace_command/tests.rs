//! Unit tests.

use async_trait::async_trait;
use trogonai_harness_contracts::{ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

struct HostTool(ToolSpec);

#[async_trait(?Send)]
impl Tool for HostTool {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        unreachable!("only asked about")
    }
}

fn host_tool(permission_target: PermissionTarget) -> HostTool {
    HostTool(ToolSpec {
        name: ToolName::new("workspace_execute").expect("a tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target,
        risk: ToolRisk::Irreversible,
    })
}

fn call(arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call-1").expect("a call id"),
        ToolName::new("workspace_execute").expect("a tool name"),
        arguments.to_owned(),
    )
}

#[test]
fn a_host_tool_that_runs_a_command_in_the_workspace_is_asked_about_as_that_command() {
    let command = command_line(
        &host_tool(PermissionTarget::CommandCwd),
        &call(r#"{"command":"git fetch origin","timeoutMs":1000}"#),
    );

    assert_eq!(command.as_deref(), Some("git fetch origin"));
}

#[test]
fn a_host_tool_that_runs_no_command_names_none() {
    let command = command_line(
        &host_tool(PermissionTarget::ToolName),
        &call(r#"{"command":"git fetch origin"}"#),
    );

    assert_eq!(command, None);
}

#[test]
fn a_workspace_command_the_host_cannot_speak_for_is_shown_alone() {
    let request = question(&call(r#"{"command":"ls"}"#), "ls".to_owned(), None).expect("a question");

    assert_eq!(request.command(), Some("ls"));
    assert!(request.repository_git_programs().is_empty());
    assert!(!request.repository_git_programs_incomplete());
}
