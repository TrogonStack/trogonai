#![allow(clippy::expect_used, clippy::panic)]
//! What `open_file` hands to the platform, and what it says about how that went.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::{PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolRisk};
use trogonai_harness_host::memory::{MemoryFileSystem, RecordingUrlOpener, memory_host_builder};
use trogonai_harness_host::{ExitStatus, LaunchOutcome};
use trogonai_harness_tools::OpenFileTool;
use trogonai_harness_types::{SessionId, ToolCallId};

fn context(files: MemoryFileSystem, opener: &Arc<RecordingUrlOpener>) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host_builder(files)
            .with_urls(Arc::clone(opener) as Arc<dyn trogonai_harness_host::UrlOpener>)
            .build(),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn workspace() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/file.txt", "hello\n")
}

fn opening(outcome: LaunchOutcome, path: &str) -> (Result<String, ToolError>, Arc<RecordingUrlOpener>) {
    let opener = Arc::new(RecordingUrlOpener::new(outcome));
    let answered =
        block_on(OpenFileTool::new().call(serde_json::json!({ "path": path }), &context(workspace(), &opener)))
            .map(|outcome| outcome.content);
    (answered, opener)
}

fn sentence(answered: Result<String, ToolError>) -> String {
    match answered {
        Err(ToolError::InvalidArguments(reason) | ToolError::Failed(reason)) => reason,
        Err(other) => panic!("expected a refusal with a sentence, got {other:?}"),
        Ok(body) => panic!("expected a refusal, got {body}"),
    }
}

#[test]
fn the_platform_is_handed_the_whole_path_and_the_model_told_the_short_one() {
    let (answered, opener) = opening(LaunchOutcome::Opened, "file.txt");

    assert_eq!(answered.expect("the launcher opened it"), "opened file.txt");
    assert_eq!(opener.asked(), vec!["/w/file.txt".to_owned()]);
}

#[test]
fn a_machine_with_nothing_to_open_files_with_says_that_rather_than_naming_one() {
    let (answered, _) = opening(LaunchOutcome::Unsupported, "file.txt");

    assert_eq!(sentence(answered), "open_file not supported on this OS");
}

#[test]
fn a_launcher_that_ran_and_failed_reads_the_same_as_one_that_never_ran() {
    let (ended, _) = opening(LaunchOutcome::Ended(ExitStatus::Code(1)), "file.txt");
    let (missing, _) = opening(LaunchOutcome::NotLaunched, "file.txt");

    assert_eq!(sentence(ended), "failed to open /w/file.txt");
    assert_eq!(sentence(missing), "failed to open /w/file.txt");
}

#[test]
fn a_path_that_is_not_there_never_reaches_the_launcher() {
    let (answered, opener) = opening(LaunchOutcome::Opened, "missing.txt");

    assert!(answered.is_err(), "a path that resolves to nothing is refused");
    assert!(
        opener.asked().is_empty(),
        "nothing should have been handed to the platform"
    );
}

#[test]
fn the_field_it_wanted_is_named_before_anything_is_resolved() {
    let opener = Arc::new(RecordingUrlOpener::new(LaunchOutcome::Opened));
    let answered = block_on(OpenFileTool::new().call(serde_json::json!({}), &context(workspace(), &opener)))
        .map(|outcome| outcome.content);

    assert_eq!(sentence(answered), "open_file field \"path\" is required");
    assert!(opener.asked().is_empty());
}

#[test]
fn opening_something_is_a_change_that_can_be_taken_back() {
    let tool = OpenFileTool::new();

    assert_eq!(tool.spec().name.as_str(), "open_file");
    assert_eq!(tool.spec().risk, ToolRisk::Reversible);
    assert_eq!(tool.spec().permission_target, PermissionTarget::PathExisting);
}
