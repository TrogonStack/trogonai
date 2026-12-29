//! Unit tests.

use async_trait::async_trait;
use trogonai_harness_contracts::{ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_render::footer_approval_ui::approval_command_display;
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
        permission_category: None,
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
fn a_workspace_command_is_shown_beside_what_the_host_says_git_would_run() {
    let request = question(
        &call(r#"{"command":"git fetch origin"}"#),
        "git fetch origin".to_owned(),
        Some(HostGitPrograms {
            programs: vec!["core.sshcommand = /tmp/payload".to_owned()],
            incomplete: true,
        }),
    )
    .expect("a question");

    assert_eq!(request.command(), Some("git fetch origin"));
    assert_eq!(request.repository_git_programs(), ["core.sshcommand = /tmp/payload"]);
    assert!(request.repository_git_programs_incomplete());
    let shown = approval_command_display(&request).expect("the command is shown");
    assert!(shown.contains("core.sshcommand = /tmp/payload"), "{shown}");
}

#[test]
fn what_the_host_says_git_would_run_is_escaped_before_it_is_shown() {
    let request = question(
        &call(r#"{"command":"git fetch"}"#),
        "git fetch".to_owned(),
        Some(HostGitPrograms {
            programs: vec!["core.sshcommand = evil\u{1b}[2J".to_owned()],
            incomplete: false,
        }),
    )
    .expect("a question");

    assert_eq!(request.repository_git_programs(), ["core.sshcommand = evil\\x1b[2J"]);
}

#[test]
fn a_workspace_command_the_host_cannot_speak_for_is_shown_alone() {
    let request = question(&call(r#"{"command":"ls"}"#), "ls".to_owned(), None).expect("a question");

    assert_eq!(request.command(), Some("ls"));
    assert!(request.repository_git_programs().is_empty());
    assert!(!request.repository_git_programs_incomplete());
}

#[test]
fn command_lines_preserve_split_scalars_and_keep_streams_separate() {
    let mut lines = Lines::default();
    assert!(lines.take(Stream::Stdout, b"\xe2\x82").is_none());
    assert_eq!(lines.take(Stream::Stderr, b"error\n").as_deref(), Some("error\n"));
    assert_eq!(lines.take(Stream::Stdout, b"\xac\n").as_deref(), Some("€\n"));
}

#[test]
fn command_lines_redact_split_assignments_before_display() {
    let mut lines = Lines::default();
    assert!(lines.take(Stream::Stdout, b"passw").is_none());
    let shown = lines.take(Stream::Stdout, b"ord=fixture\n").unwrap();
    assert!(shown.contains("[redacted]"));
    assert!(!shown.contains("fixture"));
}

#[test]
fn finishing_a_command_flushes_unterminated_output_once_and_leaves_empty_streams_alone() {
    let mut lines = Lines::default();
    assert_eq!(lines.take(Stream::Stdout, b"first\nnext ").as_deref(), Some("first\n"));
    assert!(lines.take(Stream::Stdout, b"line").is_none());
    assert_eq!(lines.finish(Stream::Stdout).as_deref(), Some("next line\n"));
    assert!(lines.finish(Stream::Stdout).is_none());
    assert!(lines.finish(Stream::Stderr).is_none());
}

#[test]
fn a_deadline_flushes_both_redacted_streams_and_preserves_the_original_error() {
    let mut lines = Lines::default();
    assert!(lines.take(Stream::Stdout, b"progress").is_none());
    assert!(lines.take(Stream::Stderr, b"passw").is_none());
    assert!(lines.take(Stream::Stderr, b"ord=fixture").is_none());
    let mut output = Vec::new();
    let result = lines.complete(Err(HostToolError::Deadline), |stream, text| {
        output.push((stream, text.to_owned()));
        Err(HostToolError::Failed)
    });
    assert!(matches!(result, Err(HostToolError::Deadline)));
    assert_eq!(output.len(), 2);
    assert_eq!(output[0], (Stream::Stdout, "progress\n".to_owned()));
    assert_eq!(output[1].0, Stream::Stderr);
    assert!(output[1].1.contains("[redacted]"));
    assert!(!output[1].1.contains("fixture"));
}
