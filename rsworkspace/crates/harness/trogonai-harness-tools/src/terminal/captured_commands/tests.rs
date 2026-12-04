use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, ScriptedPipeline};
use trogonai_harness_host::{ExitStatus, PipelineEvent, PipelineStream};

use super::*;

fn native(login_shell: Option<&Path>, spawn: ScriptedPipeline) -> ShellCapturedCommands {
    ShellCapturedCommands {
        captured_command_host: CapturedCommandHost::Native,
        login_shell: login_shell.map(Path::to_path_buf),
        target_os: TargetOs::Linux,
        spawn: Arc::new(spawn),
        clock: Arc::new(FixedClock::new()),
    }
}

fn command(text: &str) -> CapturedCommand {
    CapturedCommand {
        command: trogonai_harness_terminal::text::CommandText::new(text).expect("a short command is valid"),
        cwd: PathBuf::from("/workspace"),
        profile: None,
    }
}

#[test]
fn a_native_call_runs_on_the_configured_login_shell() {
    let spawn = ScriptedPipeline::answering(vec![
        PipelineEvent::Wrote {
            stage: 0,
            stream: PipelineStream::Stdout,
            bytes: b"here\n".to_vec(),
        },
        PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
        },
    ]);
    let commands = native(Some(Path::new("/bin/bash")), spawn);
    let outcome = block_on(commands.execute(command("echo here"))).expect("the command ran");
    assert!(outcome.content.contains("here"));
}

#[test]
fn a_native_call_with_no_configured_login_shell_names_the_contract_error() {
    let commands = native(None, ScriptedPipeline::answering(vec![]));
    let error = block_on(commands.execute(command("echo here")))
        .expect_err("nothing is configured to run a login shell command in");
    let ToolError::Failed(body) = error else {
        panic!("an unresolved profile is a failure the model reads");
    };
    assert_eq!(body, "Unable to resolve terminal exec profile: MissingLoginShell");
}

#[test]
fn a_workspace_clean_host_refuses_a_named_profile() {
    let mut commands = native(Some(Path::new("/bin/bash")), ScriptedPipeline::answering(vec![]));
    commands.captured_command_host = CapturedCommandHost::WorkspaceClean;
    let mut with_profile = command("echo here");
    with_profile.profile = Some(ShellProfile::User);
    let error = block_on(commands.execute(with_profile))
        .expect_err("a workspace-clean host has no shell for a profile to select");
    let ToolError::Failed(body) = error else {
        panic!("an unresolved profile is a failure the model reads");
    };
    assert_eq!(body, "Unable to resolve terminal exec profile: InvalidWorkspaceInput");
}

#[test]
fn a_workspace_clean_host_without_a_profile_still_cannot_actually_run_here() {
    let commands = native(Some(Path::new("/bin/bash")), ScriptedPipeline::answering(vec![]));
    let mut commands = commands;
    commands.captured_command_host = CapturedCommandHost::WorkspaceClean;
    let error =
        block_on(commands.execute(command("echo here"))).expect_err("this backend never runs a stripped environment");
    let ToolError::Failed(body) = error else {
        panic!("a command environment this backend cannot start is a failure the model reads");
    };
    assert_eq!(body, "this command environment is not one a command can be started in");
}
