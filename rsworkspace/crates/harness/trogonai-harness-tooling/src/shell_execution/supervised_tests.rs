use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{
    CancelToken, Command, ExitStatus, ForegroundSessions, OutputCompleteness, PipelineEvent, PipelineEvents,
    PipelineStream, ProcessError, ReadySignal, SessionPhase, SupervisorError, SupervisorHandle, Timer,
};

use super::{ShellInput, ShellRun, ShellRunError, SupervisedError, SupervisedSeams, collect_supervised_shell};
use crate::direct_execution::Unwatched;
use crate::foreground_session::{
    FOREGROUND_SESSION_TOKEN, ForegroundLaunchError, LAUNCH_FAILURE_EXIT_CODE, LAUNCH_FAILURE_PREFIX, SetupError,
};

/// What a supervisor was asked to do, kept where the test can read it.
#[derive(Debug, Default)]
struct Log {
    argv: Mutex<Vec<String>>,
    released: Mutex<Option<Vec<u8>>>,
    ended: Mutex<Vec<SessionPhase>>,
}

/// A machine whose supervisor does exactly what the test wrote down.
struct Sessions {
    ready: Mutex<Vec<ReadySignal>>,
    events: Mutex<Vec<PipelineEvent>>,
    log: Arc<Log>,
    timer: FixedTimer,
}

impl Sessions {
    fn saying(ready: Vec<ReadySignal>, events: Vec<PipelineEvent>, clock: &FixedClock) -> Self {
        Self {
            ready: Mutex::new(ready),
            events: Mutex::new(events),
            log: Arc::new(Log::default()),
            timer: FixedTimer::on(clock.clone()),
        }
    }
}

#[async_trait]
impl ForegroundSessions for Sessions {
    fn executable(&self) -> Result<String, SupervisorError> {
        Ok("/opt/trogonai".to_owned())
    }

    async fn start(&self, command: Command) -> Result<Box<dyn SupervisorHandle>, ProcessError> {
        let mut argv = vec![command.program.clone()];
        argv.extend(command.args.iter().cloned());
        *self.log.argv.lock().expect("nothing panicked here") = argv;
        Ok(Box::new(Handle {
            ready: std::mem::take(&mut *self.ready.lock().expect("nothing panicked here")),
            events: Some(std::mem::take(&mut *self.events.lock().expect("nothing panicked here"))),
            log: Arc::clone(&self.log),
            timer: self.timer.clone(),
        }))
    }
}

struct Handle {
    ready: Vec<ReadySignal>,
    events: Option<Vec<PipelineEvent>>,
    log: Arc<Log>,
    timer: FixedTimer,
}

#[async_trait]
impl SupervisorHandle for Handle {
    async fn ready(&mut self, within: Duration) -> ReadySignal {
        self.timer.sleep(within).await;
        if self.ready.is_empty() {
            ReadySignal::Waiting
        } else {
            self.ready.remove(0)
        }
    }

    async fn release(&mut self, script: &[u8]) -> Result<(), ProcessError> {
        *self.log.released.lock().expect("nothing panicked here") = Some(script.to_vec());
        Ok(())
    }

    fn output(&mut self) -> Option<PipelineEvents> {
        let events = self.events.take()?;
        Some(Box::pin(futures_util::stream::iter(events.into_iter().map(Ok))))
    }

    async fn end(&mut self, phase: SessionPhase) {
        self.log.ended.lock().expect("nothing panicked here").push(phase);
    }
}

fn wrote(stream: PipelineStream, bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage: 0,
        stream,
        bytes: bytes.to_vec(),
    }
}

fn ended(code: i32) -> PipelineEvent {
    PipelineEvent::Ended {
        completeness: OutputCompleteness::Complete,
        status: ExitStatus::Code(code),
    }
}

fn argv() -> Vec<String> {
    vec!["sh".to_owned(), "-lc".to_owned(), "true".to_owned()]
}

#[test]
fn a_supervisor_is_started_as_this_program_and_told_which_run_it_is() {
    let clock = FixedClock::new();
    let sessions = Sessions::saying(
        vec![ReadySignal::Ready],
        vec![wrote(PipelineStream::Stdout, b"hi\n"), ended(0)],
        &clock,
    );
    let entropy = FixedEntropy::zeroed();
    let tracer = Tracer::disabled();
    let argv = argv();
    let run = ShellRun::of("echo hi", "/work", &argv).reading(ShellInput::Script("echo hi"));
    let seams = SupervisedSeams {
        sessions: &sessions,
        clock: &clock,
        entropy: &entropy,
        tracer: &tracer,
    };

    let output = block_on(collect_supervised_shell(&run, &seams, &mut Unwatched)).expect("the command ran");

    assert_eq!(output.stdout, "hi\n");
    let started = sessions.log.argv.lock().expect("nothing panicked here").clone();
    assert_eq!(started[0], "/opt/trogonai");
    assert_eq!(started[1], FOREGROUND_SESSION_TOKEN);
    assert_eq!(started[2].len(), 32);
    assert_eq!(&started[3..], argv.as_slice());
    assert_eq!(
        sessions.log.released.lock().expect("nothing panicked here").clone(),
        Some(b"echo hi".to_vec())
    );
    assert!(sessions.log.ended.lock().expect("nothing panicked here").is_empty());
}

#[test]
fn what_the_supervisor_could_not_do_is_not_the_commands_output() {
    let clock = FixedClock::new();
    let entropy = FixedEntropy::zeroed();
    let nonce = "0".repeat(32);
    let mut complaint = format!("{LAUNCH_FAILURE_PREFIX}{nonce}:").into_bytes();
    complaint.extend_from_slice(b"AccessDenied\n");
    let sessions = Sessions::saying(
        vec![ReadySignal::Ready],
        vec![
            wrote(PipelineStream::Stderr, &complaint),
            ended(i32::from(LAUNCH_FAILURE_EXIT_CODE)),
        ],
        &clock,
    );
    let tracer = Tracer::disabled();
    let argv = argv();
    let run = ShellRun::of("true", "/work", &argv);
    let seams = SupervisedSeams {
        sessions: &sessions,
        clock: &clock,
        entropy: &entropy,
        tracer: &tracer,
    };

    let error = block_on(collect_supervised_shell(&run, &seams, &mut Unwatched))
        .expect_err("the command never replaced its supervisor");

    assert!(matches!(
        error,
        SupervisedError::Launch(ForegroundLaunchError::Named(ref name)) if name == "AccessDenied"
    ));
}

#[test]
fn a_supervisor_that_never_comes_up_is_waited_for_only_so_long() {
    let clock = FixedClock::new();
    let entropy = FixedEntropy::zeroed();
    let sessions = Sessions::saying(Vec::new(), vec![ended(0)], &clock);
    let tracer = Tracer::disabled();
    let argv = argv();
    let run = ShellRun::of("true", "/work", &argv);
    let seams = SupervisedSeams {
        sessions: &sessions,
        clock: &clock,
        entropy: &entropy,
        tracer: &tracer,
    };

    let error =
        block_on(collect_supervised_shell(&run, &seams, &mut Unwatched)).expect_err("the session never came up");

    assert!(matches!(error, SupervisedError::Setup(SetupError::TimedOut)));
    assert_eq!(
        sessions.log.ended.lock().expect("nothing panicked here").clone(),
        vec![SessionPhase::BeforeReady]
    );
}

#[test]
fn a_supervisor_that_dies_before_saying_anything_started_nothing() {
    let clock = FixedClock::new();
    let entropy = FixedEntropy::zeroed();
    let sessions = Sessions::saying(vec![ReadySignal::Ended], vec![ended(0)], &clock);
    let tracer = Tracer::disabled();
    let argv = argv();
    let run = ShellRun::of("true", "/work", &argv);
    let seams = SupervisedSeams {
        sessions: &sessions,
        clock: &clock,
        entropy: &entropy,
        tracer: &tracer,
    };

    let error =
        block_on(collect_supervised_shell(&run, &seams, &mut Unwatched)).expect_err("the session never came up");

    assert!(matches!(error, SupervisedError::Setup(SetupError::Failed)));
}

#[test]
fn a_run_already_called_off_starts_no_supervisor_at_all() {
    let clock = FixedClock::new();
    let entropy = FixedEntropy::zeroed();
    let sessions = Sessions::saying(vec![ReadySignal::Ready], vec![ended(0)], &clock);
    let tracer = Tracer::disabled();
    let argv = argv();
    let cancel = CancelToken::new();
    cancel.cancel();
    let run = ShellRun::of("true", "/work", &argv).stopped_by(cancel);
    let seams = SupervisedSeams {
        sessions: &sessions,
        clock: &clock,
        entropy: &entropy,
        tracer: &tracer,
    };

    let error = block_on(collect_supervised_shell(&run, &seams, &mut Unwatched)).expect_err("the run was called off");

    assert!(matches!(error, SupervisedError::Run(ShellRunError::Cancelled)));
    assert!(sessions.log.argv.lock().expect("nothing panicked here").is_empty());
}
