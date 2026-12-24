use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;
use crate::shell::input::{Action, Input};

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/workspace")],
        home: None,
        tool_result_store: None,
    }
}

fn run_input(cwd: Option<&str>) -> Input {
    Input {
        action: Action::Run,
        command: Some("true".to_owned()),
        cwd: cwd.map(str::to_owned),
        profile: None,
        shell: None,
        tty: false,
        yield_time_ms: Input::default_yield_time(Action::Run),
        timeout_ms: None,
        reload: false,
        session_id: None,
        chars: None,
        keys: Vec::new(),
        force: false,
    }
}

#[test]
fn absent_cwd_and_dot_both_mean_the_workspace_root() {
    let files = MemoryFileSystem::new().with_directory("/workspace");
    let context = context(files);
    block_on(async {
        let absent = resolve_cwd(None, &context).await.expect("the workspace root");
        assert_eq!(absent, PathBuf::from("/workspace"));
        let dot = resolve_cwd(Some("."), &context)
            .await
            .expect("dot is the workspace root");
        assert_eq!(dot, PathBuf::from("/workspace"));
    });
}

#[test]
fn a_workspace_clean_host_refuses_a_profile() {
    let message = command_environment(
        CapturedCommandHost::WorkspaceClean,
        None,
        Some(ShellProfile::User),
        TargetOs::Linux,
    )
    .expect_err("clean and profile disagree");
    assert!(message.contains("InvalidWorkspaceInput"));
}

#[test]
fn validate_run_resolved_checks_cwd_before_profile() {
    let files = MemoryFileSystem::new().with_directory("/workspace");
    let context = context(files);
    let input = run_input(Some("missing/subdir"));
    let message = block_on(validate_run_resolved(
        &input,
        CapturedCommandHost::Native,
        Some(Path::new("/bin/bash")),
        TargetOs::Linux,
        &context,
    ))
    .expect_err("a missing cwd is invalid");
    assert!(message.starts_with("shell run cwd is invalid:"));
}
