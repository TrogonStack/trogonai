use std::sync::{Arc, Mutex};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, ScriptedPipeline};
use trogonai_harness_host::{
    CancelToken, ExitStatus, OutputCompleteness, ParentEnvironment, PipelineEvent, PipelineStream, ProcessError,
};

use super::{
    ArtifactError, ArtifactFiles, CallbackProjection, CommandArtifact, CommandArtifacts, Delivery, RunDeadline,
    RunWatcher, SCRIPT_FROM_STDIN_LAUNCHER, ShellInput, ShellRun, ShellRunError, execute_shell,
};
use crate::command_contract::RunCommandResult;
use crate::command_output::Stream;
use crate::direct_execution::Unwatched;
use crate::direct_output::LiveChunk;

#[test]
fn suppressing_presentation_clears_pending_chunks_and_stays_quiet() {
    let mut emitter = super::ChunkEmitter::new(CallbackProjection::Raw);
    let first = emitter.append(Stream::Stdout, b"line\n");
    assert_eq!(first.watched.len(), 1);

    emitter.suppress_presentation();
    let second = emitter.append(Stream::Stdout, b"more\n");
    assert!(second.watched.is_empty());
    assert!(emitter.finish().is_empty());
}

fn login_shell() -> Vec<String> {
    vec!["sh".to_owned(), "-lc".to_owned(), SCRIPT_FROM_STDIN_LAUNCHER.to_owned()]
}

fn wrote(stream: PipelineStream, bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage: 0,
        stream,
        bytes: bytes.to_vec(),
    }
}

fn ended() -> PipelineEvent {
    PipelineEvent::Ended {
        completeness: OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
    }
}

fn ran(run: &ShellRun<'_>, spawn: &ScriptedPipeline) -> Result<RunCommandResult, ShellRunError> {
    block_on(execute_shell(run, spawn, &FixedClock::new(), &mut Unwatched))
}

/// Everything one artifact was handed, in the order it arrived.
type Written = Arc<Mutex<Vec<(Stream, Vec<u8>)>>>;

/// An artifact store that keeps everything it was handed in memory.
#[derive(Debug, Default)]
struct Kept {
    written: Written,
}

impl Kept {
    fn bytes(&self) -> Vec<(Stream, Vec<u8>)> {
        self.written.lock().expect("nothing panicked here").clone()
    }
}

#[async_trait::async_trait]
impl CommandArtifacts for Kept {
    async fn create(&self) -> Result<Box<dyn CommandArtifact + '_>, ArtifactError> {
        Ok(Box::new(KeptFile {
            written: Arc::clone(&self.written),
        }))
    }
}

#[derive(Debug)]
struct KeptFile {
    written: Written,
}

#[async_trait::async_trait]
impl CommandArtifact for KeptFile {
    async fn append(&mut self, stream: Stream, bytes: &[u8]) -> Result<(), ArtifactError> {
        self.written
            .lock()
            .expect("nothing panicked here")
            .push((stream, bytes.to_vec()));
        Ok(())
    }

    async fn settle(self: Box<Self>) -> Result<ArtifactFiles, ArtifactError> {
        Ok(ArtifactFiles {
            output_file: "/kept/run.log".to_owned(),
            stdout_file: "/kept/run.stdout.log".to_owned(),
            stderr_file: "/kept/run.stderr.log".to_owned(),
        })
    }
}

/// An artifact store that has nowhere to put anything.
#[derive(Debug)]
struct Nowhere;

#[async_trait::async_trait]
impl CommandArtifacts for Nowhere {
    async fn create(&self) -> Result<Box<dyn CommandArtifact + '_>, ArtifactError> {
        Err(ArtifactError::Unavailable("the disk is full".to_owned()))
    }
}

/// A watcher that keeps everything it was shown.
#[derive(Default)]
struct Watching {
    seen: Vec<LiveChunk>,
}

#[async_trait::async_trait]
impl RunWatcher for Watching {
    async fn saw(&mut self, delivery: Delivery) {
        self.seen.extend(delivery.watched);
    }
}

#[test]
fn what_the_command_wrote_is_what_the_model_is_shown() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"on branch main\n"),
        wrote(PipelineStream::Stderr, b"detached\n"),
        ended(),
    ]);

    let result = ran(
        &ShellRun::of("git status", "/workspace", &argv).reading(ShellInput::Script("git status")),
        &spawn,
    )
    .expect("the run finished");

    assert!(result.output.contains("on branch main"), "{result:?}");
    assert!(result.output.contains("detached"), "{result:?}");
}

#[test]
fn a_run_whose_output_was_cut_while_draining_says_so_and_a_full_drain_does_not() {
    let argv = login_shell();
    let outcome = |completeness| {
        let spawn = ScriptedPipeline::answering(vec![
            wrote(PipelineStream::Stdout, b"served\n"),
            PipelineEvent::Ended {
                status: ExitStatus::Code(0),
                completeness,
            },
        ]);
        ran(&ShellRun::of("serve", "/workspace", &argv), &spawn)
            .expect("the run finished")
            .command_result
            .expect("the run was recorded")
    };

    let cut = outcome(OutputCompleteness::Incomplete);
    assert!(cut.output_incomplete, "{cut:?}");

    let whole = outcome(OutputCompleteness::Complete);
    assert!(!whole.output_incomplete, "{whole:?}");
}

#[test]
fn the_shell_is_handed_the_command_on_its_own_input_rather_than_in_its_argv() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![ended()]);

    ran(
        &ShellRun::of("echo hi", "/workspace", &argv).reading(ShellInput::Script("echo hi")),
        &spawn,
    )
    .expect("the run finished");

    let started = spawn.started();
    let stage = &started[0][0];
    assert_eq!(stage.program, "sh");
    assert_eq!(
        stage.args,
        vec!["-lc".to_owned(), SCRIPT_FROM_STDIN_LAUNCHER.to_owned()]
    );
    assert!(
        !stage.args.iter().any(|arg| arg.contains("echo hi")),
        "the command is not in the argv: {:?}",
        stage.args
    );
    assert_eq!(spawn.fed(), vec![Some(b"echo hi".to_vec())]);
}

#[test]
fn the_shell_is_told_trogonai_is_the_agent_running_it_over_what_it_inherits() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![ended()]);

    ran(&ShellRun::of("date", "/workspace", &argv), &spawn).expect("the run finished");

    let started = spawn.started();
    let stage = &started[0][0];
    assert_eq!(stage.parent_environment, ParentEnvironment::Kept);
    assert_eq!(stage.env.get("AI_AGENT").map(String::as_str), Some("trogonai-agent"));
}

#[test]
fn a_shell_reading_nothing_is_given_no_pipe_and_one_reading_closed_input_is() {
    let argv = login_shell();

    let nothing = ScriptedPipeline::answering(vec![ended()]);
    ran(&ShellRun::of("date", "/workspace", &argv), &nothing).expect("the run finished");
    assert_eq!(nothing.fed(), vec![None]);

    let closed = ScriptedPipeline::answering(vec![ended()]);
    ran(
        &ShellRun::of("date", "/workspace", &argv).reading(ShellInput::Closed),
        &closed,
    )
    .expect("the run finished");
    assert_eq!(closed.fed(), vec![Some(Vec::new())]);
}

#[test]
fn a_run_that_wrote_past_its_allowance_is_reported_by_where_the_rest_went() {
    let argv = login_shell();
    let kept = Kept::default();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"the beginning"),
        wrote(PipelineStream::Stdout, b" and then a great deal more"),
        ended(),
    ]);

    let result = ran(
        &ShellRun::of("build", "/workspace", &argv)
            .keeping_at_most(16)
            .spilling_to(&kept),
        &spawn,
    )
    .expect("the run finished");

    assert!(result.output.contains("truncated=true"), "{result:?}");
    assert!(result.output.contains("output_file=/kept/run.log"), "{result:?}");
    assert!(result.output.contains("stdout_bytes=40"), "{result:?}");
    let written: Vec<u8> = kept.bytes().into_iter().flat_map(|(_, bytes)| bytes).collect();
    assert_eq!(written, b"the beginning and then a great deal more");
}

#[test]
fn a_run_with_nowhere_to_put_the_rest_says_so_rather_than_dropping_it() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"more than there is room for"),
        ended(),
    ]);

    let failure = ran(
        &ShellRun::of("build", "/workspace", &argv)
            .keeping_at_most(4)
            .spilling_to(&Nowhere),
        &spawn,
    )
    .expect_err("there was nowhere to put the output");

    assert!(matches!(failure, ShellRunError::Spill(_)), "{failure:?}");
}

#[test]
fn a_run_with_no_artifact_store_keeps_both_ends_and_its_own_status() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"running 400 tests\n"),
        wrote(PipelineStream::Stdout, &b"test ok\n".repeat(50)),
        wrote(PipelineStream::Stdout, b"VERDICT: 3 failed\n"),
        PipelineEvent::Ended {
            completeness: OutputCompleteness::Complete,
            status: ExitStatus::Code(3),
        },
    ]);

    let result = ran(&ShellRun::of("test", "/workspace", &argv).keeping_at_most(128), &spawn)
        .expect("a run past its allowance still finishes");

    assert!(result.output.contains("running 400 tests"), "{result:?}");
    assert!(result.output.contains("bytes truncated ...]"), "{result:?}");
    assert!(result.output.contains("VERDICT: 3 failed"), "{result:?}");
    let command = result.command_result.expect("a command result");
    assert_eq!(command.exit_code, Some(3));
    assert!(command.truncated);
    assert_eq!(command.stdout_bytes, 436);
}

#[test]
fn a_run_stopped_after_it_had_written_something_still_reports_what_it_wrote() {
    let argv = login_shell();
    let kept = Kept::default();
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"partial")])
        .then_failing(ProcessError::Cancelled);

    let result = ran(&ShellRun::of("build", "/workspace", &argv).spilling_to(&kept), &spawn)
        .expect("a stopped run that said something has a result");

    assert!(result.output.contains("truncated=false"), "{result:?}");
    assert!(result.output.contains("output_file=/kept/run.log"), "{result:?}");
    assert_eq!(kept.bytes(), vec![(Stream::Stdout, b"partial".to_vec())]);
}

#[test]
fn a_run_with_no_artifact_store_stopped_past_its_allowance_reports_both_ends() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"running 400 tests\n"),
        wrote(PipelineStream::Stdout, &b"test ok\n".repeat(50)),
        wrote(PipelineStream::Stdout, b"last line before the stop\n"),
    ])
    .then_failing(ProcessError::Cancelled);

    let result = ran(&ShellRun::of("test", "/workspace", &argv).keeping_at_most(128), &spawn)
        .expect("a stopped run that said something has a result");

    assert!(result.output.contains("running 400 tests"), "{result:?}");
    assert!(result.output.contains("last line before the stop"), "{result:?}");
    assert!(result.cancelled, "{result:?}");
    let command = result.command_result.expect("a command result");
    assert!(command.truncated);
}

#[test]
fn a_run_stopped_before_it_had_written_anything_has_nothing_to_report() {
    let argv = login_shell();
    let kept = Kept::default();
    let spawn = ScriptedPipeline::answering(Vec::new()).then_failing(ProcessError::Cancelled);

    let failure = ran(&ShellRun::of("build", "/workspace", &argv).spilling_to(&kept), &spawn)
        .expect_err("a stopped run that said nothing has nothing to report");

    assert!(matches!(failure, ShellRunError::Cancelled), "{failure:?}");
    assert!(kept.bytes().is_empty(), "nothing was written");
}

#[test]
fn a_run_the_person_had_already_stopped_is_never_started() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![ended()]);
    let cancel = CancelToken::new();
    cancel.cancel();

    let failure = ran(&ShellRun::of("build", "/workspace", &argv).stopped_by(cancel), &spawn)
        .expect_err("a stopped run does not run");

    assert!(matches!(failure, ShellRunError::Cancelled), "{failure:?}");
    assert!(spawn.started().is_empty(), "nothing was spawned");
}

#[test]
fn a_run_that_outlasted_its_window_reports_that_rather_than_what_it_managed() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"some")])
        .then_failing(ProcessError::Timeout(std::time::Duration::from_millis(1)));

    let failure = ran(
        &ShellRun::of("build", "/workspace", &argv).within(RunDeadline::new(0, 1_000)),
        &spawn,
    )
    .expect_err("the run outlasted its window");

    assert!(matches!(failure, ShellRunError::TimedOut), "{failure:?}");
}

#[test]
fn a_watcher_is_shown_the_lines_a_run_completes_while_it_runs() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"first line\nsecond "),
        wrote(PipelineStream::Stdout, b"line\n"),
        wrote(PipelineStream::Stdout, b"no newline"),
        ended(),
    ]);
    let run = ShellRun::of("build", "/workspace", &argv);
    let mut watching = Watching::default();

    block_on(execute_shell(&run, &spawn, &FixedClock::new(), &mut watching)).expect("the run finished");

    let shown: String = watching
        .seen
        .iter()
        .map(|chunk| String::from_utf8_lossy(&chunk.bytes).into_owned())
        .collect();
    assert_eq!(shown, "first line\nsecond line\nno newline");
}

#[test]
fn a_chunk_that_is_not_text_is_kept_but_not_shown_to_a_watcher_asking_for_text() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"readable\n"),
        wrote(PipelineStream::Stdout, b"\xffnot readable\n"),
        ended(),
    ]);
    let run = ShellRun::of("build", "/workspace", &argv);
    let mut watching = Watching::default();

    let result = block_on(execute_shell(&run, &spawn, &FixedClock::new(), &mut watching)).expect("the run finished");

    let shown: String = watching
        .seen
        .iter()
        .map(|chunk| String::from_utf8_lossy(&chunk.bytes).into_owned())
        .collect();
    assert_eq!(shown, "readable\n");
    assert!(result.output.contains("not readable"), "{result:?}");
}

#[test]
fn a_watcher_asking_for_the_bytes_themselves_is_shown_all_of_them() {
    let argv = login_shell();
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"\xffnot readable\n"), ended()]);
    let run = ShellRun::of("build", "/workspace", &argv).showing(CallbackProjection::Raw);
    let mut watching = Watching::default();

    block_on(execute_shell(&run, &spawn, &FixedClock::new(), &mut watching)).expect("the run finished");

    assert_eq!(watching.seen.len(), 1);
    assert_eq!(watching.seen[0].bytes, b"\xffnot readable\n");
}

#[test]
fn a_run_with_nothing_to_run_never_reaches_the_machine() {
    let argv: Vec<String> = Vec::new();
    let spawn = ScriptedPipeline::answering(vec![ended()]);

    let failure = ran(&ShellRun::of("", "/workspace", &argv), &spawn).expect_err("an empty argv is not a command");

    assert!(matches!(failure, ShellRunError::OutputFailure(_)), "{failure:?}");
    assert!(spawn.started().is_empty(), "nothing was spawned");
}
