#![allow(clippy::expect_used)]

//! What a call is judged against when its path is not there.

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::{PermissionMode, PermissionTarget, ToolContext, ToolRisk, ToolSpec};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::target::{TargetError, TargetResolver, WorkspaceTargets};
use trogonai_harness_tooling::{
    live_authority_target, recoverable_existing_path_failure, resolution_failure_message, resolution_refuses_call,
};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::PathResolver;

fn spec(name: &str, permission_target: PermissionTarget) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("a static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: ToolRisk::ReadOnly,
        permission_target,
        permission_category: None,
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn targets() -> WorkspaceTargets {
    WorkspaceTargets::new(PathResolver::new(Arc::new(
        MemoryFileSystem::new()
            .with_file("/w/src/lib.rs", "")
            .with_file("/etc/passwd", ""),
    )))
}

fn judged_with(name: &str, target: PermissionTarget, arguments: &serde_json::Value) -> Result<String, TargetError> {
    block_on(live_authority_target(
        &targets(),
        &spec(name, target),
        arguments,
        &context(),
    ))
    .map(|target| target.as_str().to_owned())
}

fn judged(name: &str, target: PermissionTarget, path: &str) -> Result<String, TargetError> {
    judged_with(name, target, &serde_json::json!({ "path": path }))
}

fn failure(name: &str, target: PermissionTarget, path: &str) -> TargetError {
    block_on(targets().resolve(&spec(name, target), &serde_json::json!({ "path": path }), &context()))
        .expect_err("the path does not resolve")
}

fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_string(),
    )
}

#[test]
fn a_path_that_is_there_is_judged_as_itself() {
    let target = judged("read_file", PermissionTarget::PathExisting, "src/lib.rs").expect("the file is there");

    assert_eq!(target, "/w/src/lib.rs");
}

#[test]
fn a_missing_file_is_judged_as_where_it_would_be() {
    let target =
        judged("read_file", PermissionTarget::PathExisting, "src/gone.rs").expect("the directory holding it is there");

    assert_eq!(target, "/w/src/gone.rs");
}

#[test]
fn a_missing_directory_is_judged_as_what_was_asked_for() {
    let target = judged("read_file", PermissionTarget::PathExisting, "gone/away.rs")
        .expect("what was asked for is still in scope");

    assert_eq!(target, "/w/gone/away.rs");
}

#[test]
fn a_reach_outside_the_workspace_is_not_retried_into_something_allowed() {
    let refused = judged("semantic_search", PermissionTarget::PathExisting, "/etc/passwd")
        .expect_err("the file is outside the workspace");

    assert!(matches!(
        refused,
        TargetError::Resolve(trogonai_harness_workspace::ResolveError::PathOutsideWorkspace(_))
    ));
}

#[test]
fn only_the_search_tool_refuses_outright_for_reaching_outside() {
    let outside = failure("semantic_search", PermissionTarget::PathExisting, "/etc/passwd");

    assert!(resolution_refuses_call(
        &ToolName::new("semantic_search").expect("a static tool name"),
        &outside
    ));
    assert!(!resolution_refuses_call(
        &ToolName::new("read_file").expect("a static tool name"),
        &outside
    ));
}

#[test]
fn a_missing_file_is_not_a_refusal_for_anyone() {
    let missing = failure("read_file", PermissionTarget::PathExisting, "src/gone.rs");

    assert!(!resolution_refuses_call(
        &ToolName::new("semantic_search").expect("a static tool name"),
        &missing
    ));
    assert!(recoverable_existing_path_failure(&missing));
}

#[test]
fn resolution_failures_name_the_argument_the_model_can_correct() {
    let outside = failure("semantic_search", PermissionTarget::PathExisting, "/etc/passwd");
    let missing = failure("read_file", PermissionTarget::PathExisting, "src/gone.rs");
    let no_home = failure("read_file", PermissionTarget::PathExisting, "~/notes.md");

    assert_eq!(
        resolution_failure_message(
            &call("semantic_search", serde_json::json!({"path": "/etc/passwd"})),
            &outside
        )
        .as_deref(),
        Some("Path is outside the workspace: /etc/passwd")
    );
    assert_eq!(
        resolution_failure_message(&call("read_file", serde_json::json!({"path": "src/gone.rs"})), &missing).as_deref(),
        Some("Path not found: src/gone.rs")
    );
    assert_eq!(
        resolution_failure_message(&call("read_file", serde_json::json!({"path": "~/notes.md"})), &no_home).as_deref(),
        Some("Cannot resolve path \"~/notes.md\": HomeNotSet")
    );
}

#[test]
fn arguments_that_name_no_target_are_described_to_the_model_that_wrote_them() {
    let not_an_object = block_on(targets().resolve(
        &spec("read_file", PermissionTarget::PathExisting),
        &serde_json::json!("not an object"),
        &context(),
    ))
    .expect_err("the arguments are not an object");
    let no_path = block_on(targets().resolve(
        &spec("read_file", PermissionTarget::PathExisting),
        &serde_json::json!({"file": "src/lib.rs"}),
        &context(),
    ))
    .expect_err("the arguments carry no path");

    assert_eq!(
        resolution_failure_message(&call("read_file", serde_json::json!("not an object")), &not_an_object).as_deref(),
        Some("arguments were not a JSON object")
    );
    assert_eq!(
        resolution_failure_message(&call("read_file", serde_json::json!({"file": "src/lib.rs"})), &no_path).as_deref(),
        Some("read_file needs a string `path` argument")
    );
    assert!(!recoverable_existing_path_failure(&not_an_object));
}

#[test]
fn each_tool_class_prefers_the_path_argument_it_resolves() {
    let missing = failure("read_file", PermissionTarget::PathExisting, "missing");
    let file = call("read_file", serde_json::json!({"path": "missing", "cwd": "decoy"}));
    let command = call(
        "shell",
        serde_json::json!({"command": "ls", "path": "decoy", "cwd": "missing"}),
    );

    assert_eq!(
        resolution_failure_message(&file, &missing).as_deref(),
        Some("Path not found: missing")
    );
    assert_eq!(
        resolution_failure_message(&command, &missing).as_deref(),
        Some("Path not found: missing")
    );
}
