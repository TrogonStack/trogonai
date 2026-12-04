use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_host::Entropy;
use trogonai_harness_permissions::shell_snapshot::{
    CapturedShellState, CommandStartMarker, NONCE_BYTES, SnapshotNonce,
};

use super::*;
use crate::direct_execution::RunWatcher;
use crate::direct_output::{CallbackProjection, Delivery};
use crate::shell_snapshot::{
    ApprovalEpoch, CaptureFailure, CaptureRequest, DirtyReason, FileStamp, ShellSnapshots, StartupApproval,
    StartupCapture, StartupDirectories, StartupFileStamps,
};

const SHELL: &str = "/bin/zsh";
const START: [u8; NONCE_BYTES] = [9; NONCE_BYTES];

struct Fixed;

impl Entropy for Fixed {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(9);
    }
}

struct NoFiles;

impl StartupFileStamps for NoFiles {
    fn stamp(&self, _: &Path) -> Option<FileStamp> {
        None
    }
}

struct Captured;

impl StartupCapture for Captured {
    fn capture(&self, _: &CaptureRequest<'_>) -> Result<CapturedShellState, CaptureFailure> {
        let nonce = SnapshotNonce::from_bytes([1; NONCE_BYTES]);
        let hex = nonce.as_hex().to_owned();
        let payload = format!(
            "TROGONAISNAP:{hex}:ENV\0TOKEN=sentinel\0TROGONAISNAP:{hex}:NAMES\0TROGONAISNAP:{hex}:REPLAY\0\0TROGONAISNAP:{hex}:END\0"
        );
        CapturedShellState::decode(payload.as_bytes(), &nonce).map_err(|_| CaptureFailure::Incomplete)
    }
}

fn owner() -> ShellSnapshots {
    ShellSnapshots::new(
        Arc::new(Captured),
        Arc::new(NoFiles),
        Arc::new(Fixed),
        StartupDirectories::default(),
    )
}

fn marker() -> Vec<u8> {
    CommandStartMarker::new(&SnapshotNonce::from_bytes(START))
        .as_bytes()
        .to_vec()
}

fn started_command(rest: &[u8]) -> PipelineEvent {
    wrote(PipelineStream::Stdout, &[marker().as_slice(), rest].concat())
}

fn status(status: ExitStatus) -> PipelineEvent {
    PipelineEvent::Ended {
        status,
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
    }
}

fn run_with(
    owner: &ShellSnapshots,
    spawn: &ScriptedPipeline,
    startup: StartupApproval,
    watcher: &mut dyn RunWatcher,
) -> RunCommandResult {
    let clock = FixedClock::new();
    let environment = CommandEnvironment::shell(ShellProfile::User, SHELL);
    block_on(execute_command(
        &CommandRun::of("make", "/w", &environment, TargetOs::Linux)
            .approved_for(startup)
            .showing(CallbackProjection::Raw),
        &Machine {
            spawn,
            clock: &clock,
            snapshots: Some(owner),
        },
        &Tracer::disabled(),
        watcher,
    ))
    .expect("the command produced a result")
}

fn replayed(started: &[Command]) -> bool {
    started[0].args.iter().any(|arg| arg == "-f")
}

#[derive(Default)]
struct Watched {
    accepted: Mutex<Vec<u8>>,
    lines: Mutex<Vec<u8>>,
}

impl Watched {
    fn accepted(self) -> Vec<u8> {
        self.accepted.into_inner().expect("watched")
    }

    fn everything(self) -> String {
        let lines = self.lines.into_inner().expect("watched");
        let accepted = self.accepted.into_inner().expect("watched");
        String::from_utf8([accepted, lines].concat()).expect("utf8")
    }
}

#[async_trait]
impl RunWatcher for &Watched {
    async fn saw(&mut self, delivery: Delivery) {
        if let Some(chunk) = delivery.accepted {
            self.accepted.lock().expect("watched").extend(chunk.bytes);
        }
        for chunk in delivery.watched {
            self.lines.lock().expect("watched").extend(chunk.bytes);
        }
    }
}

#[test]
fn a_replay_that_never_reached_the_command_falls_back_once_with_full_startup() {
    let owner = owner();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stderr, b"replay: parse error"),
        status(ExitStatus::Code(1)),
    ])
    .then_answering(vec![wrote(PipelineStream::Stdout, b"built\n"), ended()]);
    let result = run_with(&owner, &spawn, StartupApproval::Unbound, &mut Unwatched);

    let started = spawn.started();
    assert_eq!(started.len(), 2, "the command ran exactly once");
    assert!(replayed(&started[0]));
    assert!(!replayed(&started[1]));
    assert!(result.output.contains("built"));
    assert!(!result.output.contains("parse error"));
    let notice = owner.take_result_notice().expect("the fallback is noticed");
    assert!(notice.as_str().starts_with("shell snapshot unavailable"));
    assert!(owner.take_result_notice().is_none());
}

#[test]
fn exit_125_from_a_started_command_is_its_own_status_and_never_retried() {
    let owner = owner();
    let spawn = ScriptedPipeline::answering(vec![started_command(b"usage\n"), status(ExitStatus::Code(125))]);
    let result = run_with(&owner, &spawn, StartupApproval::Unbound, &mut Unwatched);

    assert_eq!(spawn.started().len(), 1);
    let command = result.command_result.expect("a command result");
    assert_eq!(command.exit_code, Some(125));
    assert!(owner.take_result_notice().is_none());
}

#[test]
fn a_signal_that_killed_a_started_command_is_reported_and_never_retried() {
    let owner = owner();
    let spawn = ScriptedPipeline::answering(vec![started_command(b""), status(ExitStatus::Signal(15))]);
    let result = run_with(&owner, &spawn, StartupApproval::Unbound, &mut Unwatched);

    assert_eq!(spawn.started().len(), 1);
    assert_eq!(result.command_result.expect("a command result").signal, Some(15));
}

#[test]
fn output_written_before_the_command_starts_never_reaches_a_watcher() {
    let owner = owner();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"READY from startup\n"),
        wrote(PipelineStream::Stderr, b"READY on stderr\n"),
        wrote(PipelineStream::Stderr, &marker()),
        started_command(b"compiling\n"),
        ended(),
    ]);
    let watched = Watched::default();
    let result = run_with(&owner, &spawn, StartupApproval::Unbound, &mut &watched);

    let seen = watched.everything();
    assert!(seen.contains("compiling"), "{seen}");
    assert!(!seen.contains("READY"), "{seen}");
    assert!(!result.output.contains("READY"), "{}", result.output);
}

#[test]
fn a_command_that_prints_a_start_marker_keeps_it_as_output() {
    let owner = owner();
    let spoof = b"\x1etrogonai-command-start:00000000000000000000000000000000\x1e";
    let spawn = ScriptedPipeline::answering(vec![
        started_command(&[spoof.as_slice(), b"after\n"].concat()),
        wrote(PipelineStream::Stdout, &marker()),
        ended(),
    ]);
    let watched = Watched::default();
    run_with(&owner, &spawn, StartupApproval::Unbound, &mut &watched);

    let seen = watched.accepted();
    let expected = [spoof.as_slice(), b"after\n", marker().as_slice()].concat();
    assert_eq!(seen, expected);
}

#[test]
fn an_approval_given_before_the_startup_files_changed_runs_nothing() {
    let owner = owner();
    let first = ScriptedPipeline::answering(vec![started_command(b""), ended()]);
    run_with(&owner, &first, StartupApproval::Unbound, &mut Unwatched);
    let approved = StartupApproval::Epoch(owner.approval_epoch());
    owner.mark_dirty(DirtyReason::StartupFilesChanged);

    let spawn = ScriptedPipeline::answering(vec![started_command(b""), ended()]);
    let result = run_with(&owner, &spawn, approved, &mut Unwatched);

    assert!(spawn.started().is_empty());
    let command = result.command_result.expect("a command result");
    assert_eq!(command.exit_code, Some(126));
    assert!(
        result
            .output
            .contains("the shell startup files changed after it was approved")
    );
    assert_ne!(owner.approval_epoch(), ApprovalEpoch::FIRST);
}

#[test]
fn a_captured_secret_reaches_the_child_and_nothing_else() {
    let owner = owner();
    let spawn = ScriptedPipeline::answering(vec![started_command(b"ok\n"), ended()]);
    let sink = Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
    let tracer = Tracer::new(Arc::new(FixedClock::new())).with_sink(sink.clone());
    let clock = FixedClock::new();
    let environment = CommandEnvironment::shell(ShellProfile::User, SHELL);
    let result = block_on(execute_command(
        &CommandRun::of("make", "/w", &environment, TargetOs::Linux),
        &Machine {
            spawn: &spawn,
            clock: &clock,
            snapshots: Some(&owner),
        },
        &tracer,
        &mut Unwatched,
    ))
    .expect("the command produced a result");

    let stage = &spawn.started()[0][0];
    assert_eq!(stage.env.get("TOKEN").map(String::as_str), Some("sentinel"));
    assert!(!sink.written().is_empty(), "the run was traced");
    assert!(!sink.written().contains("sentinel"));
    assert!(!format!("{result:?}").contains("sentinel"));
    assert!(!format!("{owner:?}").contains("sentinel"));
}
