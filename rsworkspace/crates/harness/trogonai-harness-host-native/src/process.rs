//! Running a program on the machine.
//!
//! The `_blocking` methods block the calling thread. The async [`ProcessSpawn`]
//! methods that capture output wait on a thread of their own instead, so a
//! caller racing a run against a deadline on the same executor still sees the
//! deadline fire, and dropping the run ends the command's process group. Output
//! is drained on threads of its own, so a child that fills its error pipe while
//! nothing reads it cannot deadlock the caller.

#[cfg(unix)]
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, kill_process_group, waitid};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt as _;
use std::pin::{Pin, pin};
use std::process::{Child, ChildStderr, ChildStdout, Command as OsCommand, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_channel::mpsc::{Receiver, Sender, channel};
use futures_core::Stream;
use futures_util::future::{Either, select};
use trogonai_harness_host::{
    CancelToken, Command, ExitStatus, OutputCompleteness, ParentEnvironment, Pipeline, PipelineEvent, PipelineEvents,
    PipelineSpawn, PipelineStream, ProcessError, ProcessOutput, ProcessSpawn, RetainedProcess,
};

pub use trogonai_harness_host::TERMINATION_GRACE;

use crate::bounded::{EVENT_BACKLOG, FULL_QUEUE_RETRY, send_sleeping};

mod constants;
use constants::{CAPTURE_STOP_POLL, READ_CHUNK_BYTES, TERMINATION_SETTLE};
mod leader_wait;
mod marked;
pub use constants::{DEFAULT_POLL_INTERVAL, NATURAL_COMPLETION_DRAIN_MAX_BYTES, NATURAL_COMPLETION_WAIT};
use leader_wait::LeaderWait;
use marked::CommandMark;

/// Commands run as children of this process.
#[derive(Debug, Clone, Copy)]
pub struct NativeProcessSpawn {
    poll_interval: Duration,
}

impl NativeProcessSpawn {
    /// A spawner that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }

    /// The same spawner, asking a deadlined command for its status this often
    /// where the platform cannot wake it when the command exits.
    ///
    /// On Linux a command carrying a deadline or cancellation sleeps until it
    /// exits, is stopped, or runs out of time; elsewhere it is polled. An
    /// ordinary command without either is waited on without periodic wakeups.
    #[must_use]
    pub const fn polling_every(interval: Duration) -> Self {
        Self {
            poll_interval: interval,
        }
    }

    /// Runs a command to completion on the calling thread.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when the program cannot be launched or outlives
    /// its deadline.
    pub fn run_blocking(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.run_with_cancel(command, None)
    }

    fn run_with_cancel(&self, command: Command, stop: Option<&RunStop>) -> Result<ProcessOutput, ProcessError> {
        match self.capture_run(command, stop)? {
            CapturedRun::Finished(output) => Ok(output),
            CapturedRun::TimedOut { timeout, .. } => Err(ProcessError::Timeout(timeout)),
        }
    }

    fn run_retaining_with_cancel(
        &self,
        command: Command,
        stop: Option<&RunStop>,
    ) -> Result<RetainedProcess, ProcessError> {
        match self.capture_run(command, stop)? {
            CapturedRun::Finished(output) => Ok(RetainedProcess::Finished(output)),
            CapturedRun::TimedOut { timeout, output } => Ok(RetainedProcess::TimedOut { timeout, output }),
        }
    }

    fn capture_run(&self, command: Command, stop: Option<&RunStop>) -> Result<CapturedRun, ProcessError> {
        if stop.is_some_and(|stop| stop.token.is_cancelled()) {
            return Err(ProcessError::Cancelled);
        }
        let mark = CommandMark::wanted(command.detached);
        let mut child = spawn(&command, mark.as_ref())?;
        let feeding = feed(&mut child, command.stdin);
        let captures = Captures {
            stdout: Capture::start(child.stdout.take()),
            stderr: Capture::start(child.stderr.take()),
        };

        let ended = self.wait_captured(&mut child, command.timeout, stop, &captures, mark.as_ref());

        // A writer still blocked is feeding a detached process that kept the
        // input open and is not reading it; nothing here waits for that.
        if let Some(writer) = feeding.filter(JoinHandle::is_finished) {
            let _ = writer.join();
        }
        match ended {
            Ok((status, completeness)) => {
                let (stdout, stderr) = captures.take();
                Ok(CapturedRun::Finished(ProcessOutput {
                    status,
                    stdout,
                    stderr,
                    completeness,
                }))
            }
            Err(ProcessError::Timeout(timeout)) => {
                let completeness = if captures.ended() {
                    OutputCompleteness::Complete
                } else {
                    OutputCompleteness::Incomplete
                };
                let (stdout, stderr) = captures.take();
                Ok(CapturedRun::TimedOut {
                    timeout,
                    output: ProcessOutput {
                        status: ExitStatus::Signal(9),
                        stdout,
                        stderr,
                        completeness,
                    },
                })
            }
            Err(error) => Err(error),
        }
    }

    /// Waits for a captured command, stopping it on cancellation or at its
    /// deadline.
    ///
    /// The leader is watched before anything else, so a command that exited on its own is never
    /// signalled or reported late: its exit stands, and its output is drained within bounds
    /// rather than until every descendant holding a pipe lets go.
    fn wait_captured(
        &self,
        child: &mut Child,
        limit: Option<Duration>,
        stop: Option<&RunStop>,
        captures: &Captures,
        mark: Option<&CommandMark>,
    ) -> Result<(ExitStatus, OutputCompleteness), ProcessError> {
        let cancel = stop.map(|stop| &stop.token);
        let deadline = limit.map(|limit| Instant::now() + limit);
        let unbounded = limit.is_none() && cancel.is_none();
        let watch = (!unbounded).then(|| LeaderWait::watch(child));
        loop {
            match leader_exited(child, unbounded) {
                Ok(true) => return self.complete_naturally(child, deadline, cancel, captures, mark),
                Ok(false) => {}
                Err(error) => return Err(ProcessError::SpawnFailed(error.to_string())),
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                self.end_the_group(child, captures, mark);
                return Err(ProcessError::Cancelled);
            }
            if let Some(limit) = limit
                && deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                self.end_the_group(child, captures, mark);
                return Err(ProcessError::Timeout(limit));
            }
            if let Some(watch) = &watch {
                let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
                watch.pause(stop.map(|stop| &stop.woken), left, self.poll_interval);
            }
        }
    }

    /// Finishes a command whose leader exited on its own.
    ///
    /// What is left in the command's process group is a job it owned and did not wait for, so
    /// it goes with the command. A daemon that moved to a session of its own has already left
    /// the group and is kept, unless the command carries a `mark` to end it by. The leader
    /// stays unreaped until then, so the group's number cannot have been handed to anyone else.
    fn complete_naturally(
        &self,
        child: &mut Child,
        deadline: Option<Instant>,
        cancel: Option<&CancelToken>,
        captures: &Captures,
        mark: Option<&CommandMark>,
    ) -> Result<(ExitStatus, OutputCompleteness), ProcessError> {
        signal_group(child, Escalation::Told);
        if let Some(mark) = mark {
            mark.end_all();
        }
        let status = child
            .wait()
            .map_err(|error| ProcessError::SpawnFailed(error.to_string()))?;
        let completeness = self.drain_naturally(captures, deadline, cancel);
        Ok((ended(status), completeness))
    }

    /// Reads what a finished command left in its pipes, within bounds.
    fn drain_naturally(
        &self,
        captures: &Captures,
        deadline: Option<Instant>,
        cancel: Option<&CancelToken>,
    ) -> OutputCompleteness {
        let mut drain = NaturalDrain::default();
        let mut read = captures.len();
        let mut quiet = Duration::ZERO;
        while !captures.ended() {
            let cancelled = cancel.is_some_and(CancelToken::is_cancelled);
            if let Some(reason) = drain.settle(Instant::now(), cancelled, deadline) {
                return drain.completeness(reason);
            }
            let waited = Instant::now();
            thread::sleep(self.poll_interval);
            let now_read = captures.len();
            let fresh = now_read.saturating_sub(read);
            read = now_read;
            quiet = if fresh == 0 {
                quiet + waited.elapsed()
            } else {
                Duration::ZERO
            };
            drain.record(fresh, quiet >= CAPTURE_STOP_POLL, waited.elapsed());
        }
        OutputCompleteness::Complete
    }

    fn wait_until(&self, child: &mut Child, limit: Duration) -> Result<ExitStatus, ProcessError> {
        let deadline = Instant::now() + limit;
        let watch = LeaderWait::watch(child);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(ended(status)),
                Ok(None) => {}
                Err(error) => return Err(ProcessError::SpawnFailed(error.to_string())),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.end_attached_child(child, &watch);
                return Err(ProcessError::Timeout(limit));
            }
            watch.pause(None, Some(left), self.poll_interval);
        }
    }

    fn end_attached_child(&self, child: &mut Child, watch: &LeaderWait) {
        #[cfg(unix)]
        {
            if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                let _ = kill_process(pid, Signal::TERM);
            }
        }
        #[cfg(not(unix))]
        let _ = child.kill();
        let deadline = Instant::now() + TERMINATION_GRACE;
        loop {
            if child.try_wait().is_ok_and(|status| status.is_some()) {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            watch.pause(None, Some(left), self.poll_interval);
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn end_the_group(&self, child: &mut Child, captures: &Captures, mark: Option<&CommandMark>) {
        signal_group(child, Escalation::Asked);
        // Keep the leader unreaped until escalation so its process-group
        // identity cannot be reused while descendants still hold our pipes.
        // What is actually being waited for is every capture pipe reaching
        // EOF, not the grace period itself, so a descendant that releases
        // the pipes promptly after `SIGTERM` is not held past that moment.
        self.wait_for_captures(captures, TERMINATION_GRACE);
        signal_group(child, Escalation::Told);
        let _ = child.wait();
        if let Some(mark) = mark {
            mark.end_all();
        }
        // A process that left the group can still hold a pipe after the group
        // is gone. Its output is not worth waiting forever for.
        self.wait_for_captures(captures, TERMINATION_SETTLE);
    }

    fn wait_for_captures(&self, captures: &Captures, window: Duration) {
        let deadline = Instant::now() + window;
        while !captures.ended() && Instant::now() < deadline {
            thread::sleep(self.poll_interval);
        }
    }

    /// Runs a command holding this process's terminal, on the calling thread.
    ///
    /// Nothing is captured and nothing is fed: the child reads and writes the
    /// same terminal this process does, which is the point. It is also the one
    /// child that is left in this process's group, because a process group that
    /// is not the terminal's foreground group is stopped with `SIGTTIN` the
    /// moment it tries to read, and a prompt that cannot read is not a prompt.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when the program cannot be launched or outlives
    /// a deadline it was given.
    pub fn run_attached_blocking(&self, command: Command) -> Result<ExitStatus, ProcessError> {
        let mut child = spawn_attached(&command)?;
        match command.timeout {
            None => child
                .wait()
                .map(ended)
                .map_err(|error| ProcessError::SpawnFailed(error.to_string())),
            Some(limit) => self.wait_until(&mut child, limit),
        }
    }
}

impl Default for NativeProcessSpawn {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ProcessSpawn for NativeProcessSpawn {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.run_cancellable(command, &CancelToken::new()).await
    }

    /// Runs the command on a thread of its own and waits for its answer.
    ///
    /// The executor stays free while the command runs. Dropping this future
    /// before it answers stops the command the way cancelling it does: its
    /// whole group is ended and reaped on that thread.
    async fn run_cancellable(&self, command: Command, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        let (stop, worker) = stop_pair()?;
        let spawner = *self;
        let (answer, answered) = futures_channel::oneshot::channel();
        thread::Builder::new()
            .name("process-run".to_owned())
            .spawn(move || {
                let _ = answer.send(spawner.run_with_cancel(command, Some(&worker)));
            })
            .map_err(|error| ProcessError::SpawnFailed(error.to_string()))?;
        let answer = match select(answered, pin!(cancel.cancelled())).await {
            Either::Left((answer, _)) => answer,
            Either::Right(((), answered)) => {
                drop(stop);
                answered.await
            }
        };
        answer.unwrap_or_else(|_| {
            Err(ProcessError::SpawnFailed(
                "the process thread ended without an answer".to_owned(),
            ))
        })
    }

    async fn run_cancellable_retaining(
        &self,
        command: Command,
        cancel: &CancelToken,
    ) -> Result<RetainedProcess, ProcessError> {
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        let (stop, worker) = stop_pair()?;
        let spawner = *self;
        let (answer, answered) = futures_channel::oneshot::channel();
        thread::Builder::new()
            .name("process-run".to_owned())
            .spawn(move || {
                let _ = answer.send(spawner.run_retaining_with_cancel(command, Some(&worker)));
            })
            .map_err(|error| ProcessError::SpawnFailed(error.to_string()))?;
        let answer = match select(answered, pin!(cancel.cancelled())).await {
            Either::Left((answer, _)) => answer,
            Either::Right(((), answered)) => {
                drop(stop);
                answered.await
            }
        };
        answer.unwrap_or_else(|_| {
            Err(ProcessError::SpawnFailed(
                "the process thread ended without an answer".to_owned(),
            ))
        })
    }

    async fn run_attached(&self, command: Command) -> Option<Result<ExitStatus, ProcessError>> {
        Some(self.run_attached_blocking(command))
    }
}

/// How a run on a worker thread learns it was stopped: its token is
/// cancelled, then its stop socket turns readable to wake its wait.
struct RunStop {
    token: CancelToken,
    woken: UnixStream,
}

/// Stops a run on another thread when dropped, so the work stops when
/// whoever was waiting for it goes away.
struct StopOnDrop {
    token: CancelToken,
    /// Closed after the token is cancelled, which wakes the worker's wait.
    _wake: UnixStream,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

/// The two ends of a run's stop: the caller's, and the worker's.
fn stop_pair() -> Result<(StopOnDrop, RunStop), ProcessError> {
    let (wake, woken) = UnixStream::pair().map_err(|error| ProcessError::SpawnFailed(error.to_string()))?;
    let token = CancelToken::new();
    Ok((
        StopOnDrop {
            token: token.clone(),
            _wake: wake,
        },
        RunStop { token, woken },
    ))
}

#[async_trait]
impl PipelineSpawn for NativeProcessSpawn {
    async fn start(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        self.start_blocking(pipeline)
    }
}

impl NativeProcessSpawn {
    /// Starts every stage on the calling thread and reports what they produce.
    ///
    /// Each stage's output is wired to the next stage's input by the platform,
    /// so what flows between stages never arrives here and never has to be
    /// copied through this process. Every stage's standard error and the last
    /// stage's standard output are read on threads of their own, which is what
    /// stops a stage that fills a pipe nobody is draining from wedging the run.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when a stage cannot be launched, in which case
    /// every stage that did start is ended before this returns.
    pub fn start_blocking(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        if pipeline.stages.is_empty() {
            return Err(ProcessError::SpawnFailed("a pipeline has to have a stage".to_owned()));
        }

        let mut children: Vec<Child> = Vec::with_capacity(pipeline.stages.len());
        let mut errors: Vec<(usize, ChildStderr)> = Vec::with_capacity(pipeline.stages.len());
        let mut carried: Option<ChildStdout> = None;
        let mut leader: Option<u32> = None;

        let mark = CommandMark::wanted(pipeline.detached());
        let mut feed = pipeline.input.clone();
        let mut writers = Vec::new();
        for (index, stage) in pipeline.stages.iter().enumerate() {
            let fed = index == 0 && feed.is_some();
            let started = match self.stage(stage, carried.take(), leader, fed, mark.as_ref()) {
                Ok(started) => started,
                Err(error) => {
                    end_group(&mut children, leader, mark.as_ref());
                    return Err(error);
                }
            };
            let mut child = started;
            leader.get_or_insert_with(|| child.id());
            if let (Some(input), Some(stdin)) = (feed.take(), child.stdin.take()) {
                writers.push(writer(stdin, input));
            }
            let Some(stderr) = child.stderr.take() else {
                children.push(child);
                end_group(&mut children, leader, mark.as_ref());
                return Err(ProcessError::SpawnFailed(
                    "a stage started without its error pipe".to_owned(),
                ));
            };
            errors.push((index, stderr));
            // What the last stage writes is read here; what an earlier stage
            // writes is the next stage's input and never arrives.
            carried = child.stdout.take();
            children.push(child);
        }

        let (sender, receiver) = channel(EVENT_BACKLOG);
        let outlet = Outlet::new(sender);
        let mut readers = Vec::with_capacity(errors.len() + 1);
        let last = pipeline.stages.len() - 1;
        if let Some(output) = carried {
            readers.push(reader(output, last, PipelineStream::Stdout, outlet.clone()));
        }
        for (index, stream) in errors {
            readers.push(reader(stream, index, PipelineStream::Stderr, outlet.clone()));
        }

        // The writer thread owns the pipe and closes it when it is done, so a
        // stage reading its script to the end does not wait on this one.
        drop(writers);

        let dropped = Arc::new(AtomicBool::new(false));
        let supervisor = self.supervise(pipeline, children, leader, readers, outlet, &dropped, mark);

        Ok(Box::pin(RunningPipeline {
            events: receiver,
            dropped,
            supervisor: Some(supervisor),
        }))
    }

    fn stage(
        &self,
        stage: &Command,
        input: Option<ChildStdout>,
        leader: Option<u32>,
        fed: bool,
        mark: Option<&CommandMark>,
    ) -> Result<Child, ProcessError> {
        let mut os = program(stage)?;
        if let Some(mark) = mark {
            mark.put_on(&mut os);
        }
        match input {
            Some(carried) => os.stdin(Stdio::from(carried)),
            None if fed => os.stdin(Stdio::piped()),
            None => os.stdin(Stdio::null()),
        };
        os.stdout(Stdio::piped());
        os.stderr(Stdio::piped());
        match leader {
            None => own_group(&mut os),
            Some(pid) => join_group(&mut os, pid),
        }
        started(os, stage)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "everything one supervising thread takes over from the caller that started the stages"
    )]
    fn supervise(
        &self,
        pipeline: Pipeline,
        mut children: Vec<Child>,
        leader: Option<u32>,
        readers: Vec<JoinHandle<Option<ProcessError>>>,
        outlet: Outlet,
        dropped: &Arc<AtomicBool>,
        mark: Option<CommandMark>,
    ) -> JoinHandle<()> {
        let poll_interval = self.poll_interval;
        let dropped = Arc::clone(dropped);
        let deadline = pipeline.deadline.map(|window| Instant::now() + window);
        let cancel = pipeline.cancel;
        let force = pipeline.force;
        let window = pipeline.deadline;

        thread::spawn(move || {
            let mut interruption: Option<ProcessError> = None;
            let mut asked = false;
            let mut told: Option<Instant> = None;
            let mut killed: Option<Instant> = None;
            let mut natural: Option<NaturalDrain> = None;
            let mut completeness = OutputCompleteness::Complete;
            let mut read = outlet.read();
            let mut quiet = Duration::ZERO;

            // A run that must leave nothing running is watched until its stages
            // have exited, not only until its pipes have closed: one that closed
            // its own output and ran on would otherwise be waited for with
            // nobody holding it to its deadline.
            let ends_everything = mark.is_some();
            loop {
                let stopped = interruption.is_some() || dropped.load(Ordering::Acquire);
                let running = ends_everything && natural.is_none() && !(stopped && every_stage_exited(&children));
                if readers.iter().all(JoinHandle::is_finished) && !running {
                    break;
                }
                // The stages are watched before any deadline or cancel, so a
                // pipeline that already ended on its own is never signalled or
                // reported late. What is left in its group is a job it owned.
                if natural.is_none()
                    && interruption.is_none()
                    && !dropped.load(Ordering::Acquire)
                    && every_stage_exited(&children)
                {
                    signal_leader(leader, Escalation::Told);
                    if let Some(mark) = &mark {
                        mark.end_all();
                    }
                    natural = Some(NaturalDrain::default());
                    // The drain's byte budget is for what the command left in
                    // its pipes. Everything read while it ran is already
                    // spent, so counting it would end the drain after one
                    // poll for any command that wrote past the budget, and
                    // drop whatever a reader had yet to pick up.
                    read = outlet.read();
                }
                if let Some(drain) = natural.as_mut() {
                    let stopping = cancel.is_cancelled() || dropped.load(Ordering::Acquire);
                    if let Some(reason) = drain.settle(Instant::now(), stopping, deadline) {
                        completeness = drain.completeness(reason);
                        break;
                    }
                    #[cfg(test)]
                    outlet.drain_went_on();
                    let waited = Instant::now();
                    thread::sleep(poll_interval);
                    let now_read = outlet.read();
                    let fresh = now_read.saturating_sub(read);
                    read = now_read;
                    quiet = if fresh == 0 {
                        quiet + waited.elapsed()
                    } else {
                        Duration::ZERO
                    };
                    drain.record(fresh, quiet >= CAPTURE_STOP_POLL, waited.elapsed());
                    continue;
                }

                if interruption.is_none() {
                    if cancel.is_cancelled() {
                        interruption = Some(ProcessError::Cancelled);
                    } else if deadline.is_some_and(|moment| Instant::now() >= moment) {
                        interruption = Some(ProcessError::Timeout(window.unwrap_or(Duration::ZERO)));
                    }
                }
                let stopping = interruption.is_some() || dropped.load(Ordering::Acquire);
                if stopping {
                    // A forced stop skips the grace rather than shortening it:
                    // whoever asked has already decided that waiting for the
                    // chain to end itself is not going to happen.
                    if force.is_cancelled() {
                        signal_leader(leader, Escalation::Told);
                        asked = true;
                        told = None;
                        killed.get_or_insert_with(Instant::now);
                    } else {
                        match told {
                            None if !asked => {
                                signal_leader(leader, Escalation::Asked);
                                asked = true;
                                told = Some(Instant::now());
                            }
                            Some(since) if since.elapsed() >= TERMINATION_GRACE => {
                                signal_leader(leader, Escalation::Told);
                                told = None;
                                killed.get_or_insert_with(Instant::now);
                            }
                            _ => {}
                        }
                    }
                }
                // A process that left the group can hold a pipe after the
                // group is gone, and its output is not worth waiting forever
                // for.
                if killed.is_some_and(|since| since.elapsed() >= TERMINATION_SETTLE) {
                    break;
                }
                thread::sleep(poll_interval);
            }

            let mut failure = if natural.is_some() { None } else { interruption };
            // A reader still blocked is on a pipe a detached process kept; it
            // is abandoned, and the closed outlet keeps it quiet.
            for reader in readers.into_iter().filter(JoinHandle::is_finished) {
                if let Ok(Some(error)) = reader.join()
                    && failure.is_none()
                {
                    failure = Some(error);
                }
            }

            // The last moment the group can be signalled safely: its number is
            // free again once the leader is reaped.
            if ends_everything && natural.is_none() {
                signal_leader(leader, Escalation::Told);
            }
            let mut status = ExitStatus::Code(-1);
            for child in &mut children {
                match child.wait() {
                    Ok(ended_status) => status = ended(ended_status),
                    Err(error) => {
                        if failure.is_none() {
                            failure = Some(ProcessError::SpawnFailed(error.to_string()));
                        }
                    }
                }
            }

            // A run that ended on its own was looked over when it did.
            if let Some(mark) = mark.filter(|_| natural.is_none()) {
                mark.end_all();
            }

            outlet.close(match failure {
                Some(error) => Err(error),
                None => Ok(PipelineEvent::Ended { status, completeness }),
            });
        })
    }
}

/// Whether every stage has exited, leaving each one unreaped.
fn every_stage_exited(children: &[Child]) -> bool {
    children
        .iter()
        .all(|child| leader_exited(child, false).unwrap_or(false))
}

/// Where a running pipeline's events go, until it has ended.
///
/// Closing it is what makes [`PipelineEvent::Ended`] the last event: a reader
/// abandoned on a pipe a detached process still holds can read again later,
/// and finds nowhere to send what it read.
#[derive(Clone)]
struct Outlet {
    shared: Arc<OutletState>,
}

struct OutletState {
    sender: Mutex<Option<Sender<Result<PipelineEvent, ProcessError>>>>,
    read: AtomicUsize,
    /// Tests only: called each time the drain polls and decides to go on.
    #[cfg(test)]
    drain_went_on: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Outlet {
    fn new(sender: Sender<Result<PipelineEvent, ProcessError>>) -> Self {
        Self {
            shared: Arc::new(OutletState {
                sender: Mutex::new(Some(sender)),
                read: AtomicUsize::new(0),
                #[cfg(test)]
                drain_went_on: None,
            }),
        }
    }

    /// An outlet that calls `went_on` each time the drain polls and goes on,
    /// so a test can act between the supervisor's polls without sleeping.
    #[cfg(test)]
    fn watched(
        sender: Sender<Result<PipelineEvent, ProcessError>>,
        went_on: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            shared: Arc::new(OutletState {
                sender: Mutex::new(Some(sender)),
                read: AtomicUsize::new(0),
                drain_went_on: Some(Box::new(went_on)),
            }),
        }
    }

    #[cfg(test)]
    fn drain_went_on(&self) {
        if let Some(went_on) = &self.shared.drain_went_on {
            went_on();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Sender<Result<PipelineEvent, ProcessError>>>> {
        self.shared
            .sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hands on what a stage wrote, waiting for room when the queue is full.
    /// False once nothing is listening.
    fn wrote(&self, stage: usize, stream: PipelineStream, bytes: &[u8]) -> bool {
        let mut event = Ok(PipelineEvent::Wrote {
            stage,
            stream,
            bytes: bytes.to_vec(),
        });
        let mut counted = false;
        loop {
            {
                let mut guard = self.lock();
                let Some(sender) = guard.as_mut() else {
                    return false;
                };
                if !counted {
                    self.shared.read.fetch_add(bytes.len(), Ordering::AcqRel);
                    counted = true;
                }
                match sender.try_send(event) {
                    Ok(()) => return true,
                    Err(error) if error.is_full() => event = error.into_inner(),
                    Err(_) => return false,
                }
            }
            // The lock is not held while waiting, so closing the outlet is
            // never held up by a reader that is.
            thread::sleep(FULL_QUEUE_RETRY);
        }
    }

    /// How many bytes have been handed on so far.
    fn read(&self) -> usize {
        self.shared.read.load(Ordering::Acquire)
    }

    /// Sends the last event, after which nothing else is sent.
    fn close(&self, last: Result<PipelineEvent, ProcessError>) {
        let sender = self.lock().take();
        if let Some(mut sender) = sender {
            let _ = send_sleeping(&mut sender, last);
        }
    }
}

/// A pipeline that is running, and the thread that is keeping it honest.
struct RunningPipeline {
    events: Receiver<Result<PipelineEvent, ProcessError>>,
    dropped: Arc<AtomicBool>,
    supervisor: Option<JoinHandle<()>>,
}

impl Stream for RunningPipeline {
    type Item = Result<PipelineEvent, ProcessError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.events).poll_next(context)
    }
}

impl Drop for RunningPipeline {
    fn drop(&mut self) {
        // A caller that has stopped reading has stopped the run: the group is
        // signalled, every stage is reaped, and nothing is left behind holding a
        // pipe whose other end no longer exists.
        self.dropped.store(true, Ordering::Release);
        // Threads waiting for room in the queue stop waiting once it is closed.
        self.events.close();
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

/// Writes `input` to a stage's standard input and closes it.
///
/// On its own thread because a stage that reads nothing leaves the pipe full,
/// and a run that fed one on the calling thread would wait for a reader that is
/// not going to read. Whatever it could not write, the stage was not going to
/// read.
fn writer(mut stdin: std::process::ChildStdin, input: Vec<u8>) -> JoinHandle<()> {
    thread::spawn(move || {
        let _ = stdin.write_all(&input);
        drop(stdin);
    })
}

/// Reads one stream to its end, reporting what it read as it reads it.
fn reader<R: Read + Send + 'static>(
    mut source: R,
    stage: usize,
    stream: PipelineStream,
    outlet: Outlet,
) -> JoinHandle<Option<ProcessError>> {
    thread::spawn(move || {
        let mut buffer = [0_u8; READ_CHUNK_BYTES];
        loop {
            match source.read(&mut buffer) {
                Ok(0) => return None,
                Ok(count) => {
                    if !outlet.wrote(stage, stream, &buffer[..count]) {
                        return None;
                    }
                }
                // A pipe closed from the other side is how a stage ends, not a
                // failure of the run.
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return None,
                Err(error) => return Some(ProcessError::SpawnFailed(error.to_string())),
            }
        }
    })
}

/// Ends every stage that started before one of them could not.
fn end_group(children: &mut Vec<Child>, leader: Option<u32>, mark: Option<&CommandMark>) {
    signal_leader(leader, Escalation::Told);
    for child in children.iter_mut() {
        let _ = child.wait();
    }
    children.clear();
    if let Some(mark) = mark {
        mark.end_all();
    }
}

#[cfg(unix)]
fn signal_leader(leader: Option<u32>, escalation: Escalation) {
    let signal = match escalation {
        Escalation::Asked => Signal::TERM,
        Escalation::Told => Signal::KILL,
    };
    let Some(raw) = leader.and_then(|id| i32::try_from(id).ok()) else {
        return;
    };
    let Some(pid) = Pid::from_raw(raw) else {
        return;
    };
    let _ = kill_process_group(pid, signal);
}

#[cfg(not(unix))]
fn signal_leader(_leader: Option<u32>, _escalation: Escalation) {}

#[cfg(unix)]
fn join_group(os: &mut OsCommand, leader: u32) {
    if let Ok(pid) = i32::try_from(leader) {
        os.process_group(pid);
    }
}

#[cfg(not(unix))]
fn join_group(_os: &mut OsCommand, _leader: u32) {}

/// Whether a group is being asked to end or told to.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Escalation {
    /// `SIGTERM`, which a child may handle.
    Asked,
    /// `SIGKILL`, which it may not.
    Told,
}

fn spawn_attached(command: &Command) -> Result<Child, ProcessError> {
    let mut os = program(command)?;
    os.stdin(Stdio::inherit());
    os.stdout(Stdio::inherit());
    os.stderr(Stdio::inherit());
    started(os, command)
}

fn spawn(command: &Command, mark: Option<&CommandMark>) -> Result<Child, ProcessError> {
    let mut os = program(command)?;
    if let Some(mark) = mark {
        mark.put_on(&mut os);
    }
    os.stdin(if command.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    os.stdout(Stdio::piped());
    os.stderr(Stdio::piped());
    own_group(&mut os);
    started(os, command)
}

pub(crate) fn program(command: &Command) -> Result<OsCommand, ProcessError> {
    if command.program.is_empty() {
        return Err(ProcessError::SpawnFailed("a command has to name a program".to_owned()));
    }

    let mut os = OsCommand::new(&command.program);
    os.args(&command.args);
    if matches!(command.parent_environment, ParentEnvironment::Cleared) {
        os.env_clear();
    }
    os.envs(&command.env);
    if let Some(cwd) = &command.cwd {
        os.current_dir(cwd);
    }
    Ok(os)
}

pub(crate) fn started(mut os: OsCommand, command: &Command) -> Result<Child, ProcessError> {
    os.spawn().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => ProcessError::NotFound(command.program.clone()),
        _ => ProcessError::SpawnFailed(error.to_string()),
    })
}

#[cfg(unix)]
pub(crate) fn own_group(os: &mut OsCommand) {
    // A group of the child's own is what makes a deadline reach the pipeline the
    // child started rather than only the shell that started it. Every stream is
    // captured here, so nothing is being taken off a terminal it was reading.
    os.process_group(0);
}

#[cfg(not(unix))]
pub(crate) fn own_group(_os: &mut OsCommand) {}

#[cfg(unix)]
pub(crate) fn signal_group(child: &Child, escalation: Escalation) {
    let signal = match escalation {
        Escalation::Asked => Signal::TERM,
        Escalation::Told => Signal::KILL,
    };
    let Ok(raw) = i32::try_from(child.id()) else {
        return;
    };
    let Some(leader) = Pid::from_raw(raw) else {
        return;
    };
    #[cfg(not(test))]
    let _ = kill_process_group(leader, signal);
    #[cfg(test)]
    {
        let observation = crate::terminal_session::group_order_probe::before(child, leader, signal);
        let result = kill_process_group(leader, signal);
        crate::terminal_session::group_order_probe::after(observation, &result);
    }
}

#[cfg(not(unix))]
pub(crate) fn signal_group(child: &mut Child, _escalation: Escalation) {
    let _ = child.kill();
}

fn feed(child: &mut Child, bytes: Option<Vec<u8>>) -> Option<JoinHandle<()>> {
    let mut pipe = child.stdin.take()?;
    let bytes = bytes?;
    Some(thread::spawn(move || {
        // A child that stops reading closes the pipe, which is its answer and
        // not a failure of the call.
        let _ = pipe.write_all(&bytes);
    }))
}

/// Output a thread is reading off one pipe, readable at any moment.
///
/// A blocking join would wait for every process holding the pipe, and a
/// daemon a command started can hold it for as long as it runs. Taking what
/// arrived so far abandons the thread instead: it stops collecting and ends
/// the next time its read returns.
struct Capture {
    shared: Arc<CaptureState>,
}

#[derive(Default)]
struct CaptureState {
    bytes: Mutex<Vec<u8>>,
    ended: AtomicBool,
    abandoned: AtomicBool,
}

impl Capture {
    fn start<R: Read + Send + 'static>(source: Option<R>) -> Self {
        let shared = Arc::new(CaptureState::default());
        match source {
            None => shared.ended.store(true, Ordering::Release),
            Some(source) => {
                let state = Arc::clone(&shared);
                thread::spawn(move || state.read_from(source));
            }
        }
        Self { shared }
    }

    fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }

    fn len(&self) -> usize {
        self.shared.lock().len()
    }

    fn take(&self) -> Vec<u8> {
        let mut bytes = self.shared.lock();
        self.shared.abandoned.store(true, Ordering::Release);
        std::mem::take(&mut *bytes)
    }
}

impl CaptureState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.bytes.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn read_from<R: Read>(&self, mut source: R) {
        let mut buffer = [0_u8; READ_CHUNK_BYTES];
        loop {
            match source.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    let mut bytes = self.lock();
                    if self.abandoned.load(Ordering::Acquire) {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        self.ended.store(true, Ordering::Release);
    }
}

/// A captured run that either finished or hit its deadline with the bytes
/// already read.
enum CapturedRun {
    Finished(ProcessOutput),
    TimedOut { timeout: Duration, output: ProcessOutput },
}

/// Both captured streams of one command.
struct Captures {
    stdout: Capture,
    stderr: Capture,
}

impl Captures {
    fn ended(&self) -> bool {
        self.stdout.ended() && self.stderr.ended()
    }

    fn len(&self) -> usize {
        self.stdout.len().saturating_add(self.stderr.len())
    }

    fn take(&self) -> (Vec<u8>, Vec<u8>) {
        (self.stdout.take(), self.stderr.take())
    }
}

/// Why reading leftover output after a natural completion ended early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainStop {
    WaitLimit,
    Cancelled,
    Deadline,
    ByteLimit,
}

/// Reading what a command left in its pipes after it finished on its own.
#[derive(Debug, Clone, Copy, Default)]
struct NaturalDrain {
    waited: Duration,
    bytes: usize,
    /// A read that found nothing for a whole poll shows the command's own
    /// leftover output has all been read. Later output is a daemon's.
    leftover_read: bool,
    /// One more read is confirming whether a stop would cut command output.
    confirming: bool,
}

impl NaturalDrain {
    /// Records one read. Every wait counts, because leftover output reads
    /// without waiting and only a detached writer makes capture wait.
    fn record(&mut self, read: usize, timed_out: bool, waited: Duration) {
        self.bytes = self.bytes.saturating_add(read);
        self.waited = self.waited.saturating_add(waited);
        if timed_out {
            self.leftover_read = true;
        }
        // A read that returns nothing settles nothing about what is still
        // coming, so confirmation starts over.
        if read == 0 {
            self.confirming = false;
        }
    }

    /// Why reading has to end now, if it has to.
    fn stop(&self, now: Instant, cancelled: bool, deadline: Option<Instant>) -> Option<DrainStop> {
        if cancelled {
            return Some(DrainStop::Cancelled);
        }
        if deadline.is_some_and(|deadline| now >= deadline) {
            return Some(DrainStop::Deadline);
        }
        if self.bytes >= NATURAL_COMPLETION_DRAIN_MAX_BYTES {
            return Some(DrainStop::ByteLimit);
        }
        if self.waited >= NATURAL_COMPLETION_WAIT {
            return Some(DrainStop::WaitLimit);
        }
        None
    }

    /// Whether stopping now can drop the command's own output. The wait limit
    /// and the byte budget are reached only after that output was read.
    const fn cuts_command_output(&self, reason: DrainStop) -> bool {
        match reason {
            DrainStop::Cancelled | DrainStop::Deadline => !self.leftover_read,
            DrainStop::WaitLimit | DrainStop::ByteLimit => false,
        }
    }

    /// How much of the command's output was read, when reading ends for
    /// `reason`.
    const fn completeness(&self, reason: DrainStop) -> OutputCompleteness {
        if self.cuts_command_output(reason) {
            OutputCompleteness::Incomplete
        } else {
            OutputCompleteness::Complete
        }
    }

    /// Why reading ends now, after one more read has shown whether stopping
    /// would cut the command's own output.
    fn settle(&mut self, now: Instant, cancelled: bool, deadline: Option<Instant>) -> Option<DrainStop> {
        let reason = self.stop(now, cancelled, deadline)?;
        if self.cuts_command_output(reason) && !self.confirming {
            self.confirming = true;
            return None;
        }
        Some(reason)
    }
}

/// Whether the leader has exited, without reaping it.
///
/// An unreaped leader keeps its process group's number from being handed to
/// anything else, so the group can still be signalled safely afterwards.
/// `block` allows the wait to block.
#[cfg(unix)]
pub(crate) fn leader_exited(child: &Child, block: bool) -> io::Result<bool> {
    let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
        return Ok(false);
    };
    let mut options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    if !block {
        options |= WaitIdOptions::NOHANG;
    }
    match waitid(WaitId::Pid(pid), options) {
        Ok(status) => {
            let exited = status.is_some_and(|status| status.exited() || status.killed() || status.dumped());
            // Darwin can return a stopped child even for a blocking EXITED wait.
            if block && !exited {
                thread::sleep(DEFAULT_POLL_INTERVAL);
            }
            Ok(exited)
        }
        Err(rustix::io::Errno::INTR) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
fn leader_exited(child: &mut Child, _block: bool) -> io::Result<bool> {
    child.try_wait().map(|status| status.is_some())
}

pub(crate) fn ended(status: std::process::ExitStatus) -> ExitStatus {
    #[cfg(unix)]
    {
        if let Some(signal) = status.signal() {
            return ExitStatus::Signal(signal);
        }
    }
    ExitStatus::Code(status.code().unwrap_or(-1))
}

#[cfg(all(test, unix))]
mod tests;
