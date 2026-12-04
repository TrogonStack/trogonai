use futures_executor::block_on;
use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};
use trogonai_harness_host::memory::{FixedClock, ScriptedPipeline};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Command, ExitStatus, PipelineEvent, PipelineStream};
use trogonai_harness_permissions::command_effect::TargetOs;

use super::{
    CommandRun, CommandRunError, Machine, RunDeadline, SCRIPT_FROM_STDIN_LAUNCHER, ShellRunError, execute_command,
};
use crate::command_contract::RunCommandResult;
use crate::direct_execution::Unwatched;

fn wrote(stream: PipelineStream, bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage: 0,
        stream,
        bytes: bytes.to_vec(),
    }
}

fn ended() -> PipelineEvent {
    PipelineEvent::Ended {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
    }
}

fn machine<'a>(spawn: &'a ScriptedPipeline, clock: &'a FixedClock) -> Machine<'a> {
    Machine {
        spawn,
        clock,
        snapshots: None,
    }
}

fn ran(run: &CommandRun<'_>, machine: &Machine<'_>) -> Result<RunCommandResult, CommandRunError> {
    block_on(execute_command(run, machine, &Tracer::disabled(), &mut Unwatched))
}

fn argv(started: &[Command]) -> Vec<String> {
    let stage = started.first().expect("one stage was started");
    std::iter::once(stage.program.clone())
        .chain(stage.args.iter().cloned())
        .collect()
}

#[test]
fn a_command_run_here_is_handed_to_a_login_shell_on_the_shell_s_own_input() {
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"here\n"), ended()]);
    let clock = FixedClock::new();
    let legacy = CommandEnvironment::Legacy;
    let result = ran(
        &CommandRun::of("echo here", "/workspace", &legacy, TargetOs::Linux),
        &machine(&spawn, &clock),
    )
    .expect("the command ran");

    assert_eq!(argv(&spawn.started()[0]), ["sh", "-lc", SCRIPT_FROM_STDIN_LAUNCHER]);
    assert_eq!(spawn.fed(), vec![Some(b"echo here".to_vec())]);
    assert!(result.output.contains("<stdout>\nhere\n</stdout>"));
}

#[test]
fn a_named_shell_is_started_as_itself_with_the_command_in_its_argv() {
    let spawn = ScriptedPipeline::answering(vec![ended()]);
    let clock = FixedClock::new();
    let environment = CommandEnvironment::shell(ShellProfile::User, "/bin/bash");
    ran(
        &CommandRun::of("ls -l", "/workspace", &environment, TargetOs::Linux),
        &machine(&spawn, &clock),
    )
    .expect("the command ran");

    assert_eq!(
        argv(&spawn.started()[0]),
        ["/bin/bash", "--login", "-O", "expand_aliases", "-c", "ls -l"]
    );
    assert_eq!(
        spawn.fed(),
        vec![Some(Vec::new())],
        "a shell carrying its own command reads a pipe that closes at once"
    );
}

#[test]
fn a_workspace_clean_environment_is_not_one_a_command_can_be_started_in() {
    let spawn = ScriptedPipeline::answering(vec![ended()]);
    let clock = FixedClock::new();
    let environment = CommandEnvironment::WorkspaceClean;
    let refused = ran(
        &CommandRun::of("ls", "/workspace", &environment, TargetOs::Linux),
        &machine(&spawn, &clock),
    )
    .expect_err("a command has nowhere to run here");

    assert!(matches!(refused, CommandRunError::InvalidCommandEnvironment));
    assert!(spawn.started().is_empty());
}

#[test]
fn a_command_the_person_had_already_stopped_is_never_started() {
    let spawn = ScriptedPipeline::answering(vec![ended()]);
    let clock = FixedClock::new();
    let legacy = CommandEnvironment::Legacy;
    let cancel = CancelToken::new();
    cancel.cancel();
    let refused = ran(
        &CommandRun::of("ls", "/workspace", &legacy, TargetOs::Linux).stopped_by(cancel),
        &machine(&spawn, &clock),
    )
    .expect_err("a stopped command has nothing to report");

    assert!(matches!(refused, CommandRunError::Run(ShellRunError::Cancelled)));
    assert!(spawn.started().is_empty());
}

#[test]
fn a_command_whose_window_had_already_closed_is_never_started() {
    let spawn = ScriptedPipeline::answering(vec![ended()]);
    let clock = FixedClock::new();
    let legacy = CommandEnvironment::Legacy;
    let refused = ran(
        &CommandRun::of("ls", "/workspace", &legacy, TargetOs::Linux).within(RunDeadline::new(0, 0)),
        &machine(&spawn, &clock),
    )
    .expect_err("a command out of time has nothing to report");

    assert!(matches!(refused, CommandRunError::Run(ShellRunError::TimedOut)));
    assert!(spawn.started().is_empty());
}

mod from_a_snapshot_tests;
