use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;

use super::*;
use crate::env::MapEnvironment;
use crate::process::{ExitStatus, ProcessOutput};
use crate::terminal_output::TerminalFrameWriteError;

#[derive(Default)]
struct ScriptedProcess {
    replies: Mutex<VecDeque<Result<ProcessOutput, ProcessError>>>,
    commands: Mutex<Vec<Command>>,
}

impl ScriptedProcess {
    fn queued(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            commands: Mutex::new(Vec::new()),
        }
    }

    fn words(&self) -> Vec<String> {
        self.commands
            .lock()
            .expect("a test lock")
            .iter()
            .map(|command| {
                let mut words = vec![command.program.clone()];
                words.extend(command.args.clone());
                words.join(" ")
            })
            .collect()
    }
}

#[async_trait]
impl ProcessSpawn for ScriptedProcess {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.commands.lock().expect("a test lock").push(command);
        self.replies
            .lock()
            .expect("a test lock")
            .pop_front()
            .unwrap_or_else(|| Err(ProcessError::SpawnFailed("asked too many times".to_owned())))
    }
}

#[derive(Default)]
struct InstantTimer {
    slept: Mutex<Vec<Duration>>,
}

impl InstantTimer {
    fn slept(&self) -> Vec<Duration> {
        self.slept.lock().expect("a test lock").clone()
    }
}

#[async_trait]
impl Timer for InstantTimer {
    async fn sleep(&self, duration: Duration) {
        self.slept.lock().expect("a test lock").push(duration);
    }
}

#[derive(Default)]
struct RecordingOutput {
    written: Mutex<Vec<u8>>,
    fails: bool,
}

impl TerminalOutput for RecordingOutput {
    fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
        if self.fails {
            return Err(TerminalFrameWriteError::new(
                0,
                crate::terminal_output::TerminalOutputError::Failed("no pty".to_owned()),
            ));
        }
        self.written.lock().expect("a test lock").extend_from_slice(bytes);
        Ok(())
    }
}

fn cleared() -> Result<ProcessOutput, ProcessError> {
    Ok(ProcessOutput {
        completeness: crate::process::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
        stdout: b"  \n\t\r\n".to_vec(),
        stderr: Vec::new(),
    })
}

fn still_painted() -> Result<ProcessOutput, ProcessError> {
    Ok(ProcessOutput {
        completeness: crate::process::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
        stdout: b"$ still here\n".to_vec(),
        stderr: Vec::new(),
    })
}

fn refused() -> Result<ProcessOutput, ProcessError> {
    Ok(ProcessOutput {
        completeness: crate::process::OutputCompleteness::Complete,
        status: ExitStatus::Code(1),
        stdout: Vec::new(),
        stderr: b"no such pane".to_vec(),
    })
}

fn environment_with_pane() -> MapEnvironment {
    MapEnvironment::new()
        .with(TMUX_ENV, "/tmp/tmux-501/default,1234,0")
        .with(TMUX_PANE_ENV, "%1")
}

#[test]
fn an_environment_outside_tmux_runs_nothing() {
    let output = RecordingOutput::default();
    let process = ScriptedProcess::default();
    let timer = InstantTimer::default();
    let environment = MapEnvironment::new();

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment,
        &Tracer::disabled(),
    ));

    assert!(output.written.lock().expect("a test lock").is_empty());
    assert!(process.words().is_empty());
}

#[test]
fn a_tmux_session_with_no_pane_variable_runs_nothing() {
    let output = RecordingOutput::default();
    let process = ScriptedProcess::default();
    let timer = InstantTimer::default();
    let environment = MapEnvironment::new().with(TMUX_ENV, "/tmp/tmux-501/default,1234,0");

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment,
        &Tracer::disabled(),
    ));

    assert!(output.written.lock().expect("a test lock").is_empty());
    assert!(process.words().is_empty());
}

#[test]
fn a_failing_terminal_write_still_lets_the_reset_complete() {
    let output = RecordingOutput {
        fails: true,
        ..RecordingOutput::default()
    };
    let process = ScriptedProcess::default();
    let timer = InstantTimer::default();

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment_with_pane(),
        &Tracer::disabled(),
    ));

    assert!(process.words().is_empty(), "a failed write never reaches tmux");
}

#[test]
fn a_failing_screen_capture_still_attempts_the_independent_history_clear() {
    let output = RecordingOutput::default();
    let process = ScriptedProcess::queued(vec![Err(ProcessError::NotFound("tmux".to_owned()))]);
    let timer = InstantTimer::default();

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment_with_pane(),
        &Tracer::disabled(),
    ));

    assert_eq!(
        process.words(),
        vec![
            "tmux capture-pane -p -t %1",
            "tmux run-shell -C -t %1 #{?pane_in_mode,,clear-history -t #{pane_id}}",
        ]
    );
}

#[test]
fn a_pane_that_is_already_blank_is_not_polled_twice() {
    let output = RecordingOutput::default();
    let process = ScriptedProcess::queued(vec![cleared(), cleared()]);
    let timer = InstantTimer::default();

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment_with_pane(),
        &Tracer::disabled(),
    ));

    assert_eq!(
        process.words(),
        vec![
            "tmux capture-pane -p -t %1",
            "tmux run-shell -C -t %1 #{?pane_in_mode,,clear-history -t #{pane_id}}",
        ]
    );
    assert!(timer.slept().is_empty());
}

#[test]
fn a_pane_that_stays_painted_is_polled_five_times_with_no_sleep_after_the_last() {
    let output = RecordingOutput::default();
    let process = ScriptedProcess::queued(vec![
        still_painted(),
        still_painted(),
        still_painted(),
        still_painted(),
        still_painted(),
        cleared(),
    ]);
    let timer = InstantTimer::default();

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment_with_pane(),
        &Tracer::disabled(),
    ));

    let words = process.words();
    assert_eq!(words.len(), 6, "five capture polls plus the history clear");
    assert_eq!(
        timer.slept(),
        vec![SCREEN_CLEAR_POLL_INTERVAL; 4],
        "four sleeps between five polls, none trailing"
    );
    assert_eq!(
        words[5],
        "tmux run-shell -C -t %1 #{?pane_in_mode,,clear-history -t #{pane_id}}"
    );
}

#[test]
fn a_failing_clear_history_still_lets_the_reset_complete() {
    let output = RecordingOutput::default();
    let process = ScriptedProcess::queued(vec![cleared(), refused()]);
    let timer = InstantTimer::default();

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment_with_pane(),
        &Tracer::disabled(),
    ));

    assert_eq!(process.words().len(), 2);
}

#[test]
fn a_full_reset_writes_the_sequence_then_clears_screen_and_history() {
    let output = RecordingOutput::default();
    let process = ScriptedProcess::queued(vec![cleared(), cleared()]);
    let timer = InstantTimer::default();

    block_on(clear_tmux_screen_and_history(
        &output,
        &process,
        &timer,
        &environment_with_pane(),
        &Tracer::disabled(),
    ));

    assert_eq!(
        output.written.lock().expect("a test lock").as_slice(),
        TMUX_RESET_SEQUENCE
    );
}

#[test]
fn the_history_clear_is_decided_by_the_tmux_server_for_the_target_pane() {
    let process = ScriptedProcess::queued(vec![cleared()]);

    block_on(run_tmux_history_clear(&process, "%42")).expect("tmux accepted the clear");

    let commands = process.commands.lock().expect("a test lock");
    assert_eq!(commands.len(), 1, "no separate mode query is made");
    assert_eq!(commands[0].program, "tmux");
    assert_eq!(
        commands[0].args,
        [
            "run-shell",
            "-C",
            "-t",
            "%42",
            "#{?pane_in_mode,,clear-history -t #{pane_id}}",
        ]
    );
}

#[test]
fn trimming_a_capture_strips_only_ascii_blank_and_treats_unicode_space_as_content() {
    assert!(trim_tmux_capture(b"  \t\r\n").is_empty());
    assert_eq!(trim_tmux_capture(b"  hi  ").to_vec(), b"hi".to_vec());
    assert!(!trim_tmux_capture("\u{a0}".as_bytes()).is_empty());
}
