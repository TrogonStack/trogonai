//! Staying connected to a program on the machine.
//!
//! [`crate::process::NativeProcessSpawn`] runs a command and hands back what it
//! produced, which is the wrong shape for an MCP server: the conversation is
//! the point, it goes both ways, and it lasts as long as the session does. This
//! keeps the child's standard input open to be written to and turns its
//! standard output into a stream that arrives as the server writes it.
//!
//! Standard error is kept rather than discarded, bounded to a head and a tail
//! so a crash's opening line and a chatty child's last words both survive
//! without the capture growing with the child: a server's own diagnostics are
//! still the server's business, but a startup failure with nothing to show for
//! it is not a diagnosis.
//!
//! The child gets a process group of its own for the same reason a run does:
//! ending an MCP server that started helpers of its own has to reach them too.
//! Reading happens on a thread, because a blocking read is the only kind the
//! standard library has and the stream has to stay pollable while the read is
//! outstanding. Writing happens on a thread of its own as well, so a server
//! that stops reading holds up only the write that reached it and the caller
//! is free to give up on it. Output waits in a bounded queue: a server that
//! writes faster than it is read ends up blocked on its own pipe rather than
//! growing this process.
//!
//! The stderr reader gets a bounded opportunity to finish before stdout EOF
//! or a reaped exit is published. They share a deadline, so a descendant that
//! holds stderr open cannot extend the wait each time cleanup is requested.

use std::io::{Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Instant;

use async_trait::async_trait;
use bytes::Bytes;
use futures_channel::mpsc::{Sender as OutputSender, channel as output_channel};
use futures_channel::oneshot;
use trogonai_harness_host::{
    Attached, AttachedProcess, ChildDiagnostics, Command, ExitStatus, ProcessAttach, ProcessError,
    STDERR_HEAD_CAPACITY, STDERR_TAIL_CAPACITY, StderrCapture,
};

use crate::process::{
    DEFAULT_POLL_INTERVAL, Escalation, TERMINATION_GRACE, ended, own_group, program, signal_group, started,
};

mod constants;
use constants::{INPUT_BACKLOG, LIFECYCLE_BACKLOG, OUTPUT_BACKLOG, READ_CHUNK, STDERR_DRAIN_BUDGET};

#[derive(Default)]
struct StderrDrain {
    state: Mutex<StderrDrainState>,
    changed: Condvar,
}

#[derive(Default)]
struct StderrDrainState {
    complete: bool,
    deadline: Option<Instant>,
}

impl StderrDrain {
    fn complete(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.complete = true;
            self.changed.notify_all();
        }
    }

    fn wait(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let deadline = *state
            .deadline
            .get_or_insert_with(|| Instant::now() + STDERR_DRAIN_BUDGET);
        while !state.complete {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            let Ok((updated, _)) = self.changed.wait_timeout(state, remaining) else {
                return;
            };
            state = updated;
        }
    }
}

/// Starts programs on the machine and stays connected to them.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeProcessAttach;

impl NativeProcessAttach {
    /// The attacher.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ProcessAttach for NativeProcessAttach {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        let mut os = program(&command)?;
        os.stdin(Stdio::piped());
        os.stdout(Stdio::piped());
        os.stderr(Stdio::piped());
        own_group(&mut os);
        #[cfg(unix)]
        let mut child = crate::exit_reaper::watched(os, |os| started(os, &command))?;
        #[cfg(not(unix))]
        let mut child = started(os, &command)?;

        let input = child
            .stdin
            .take()
            .ok_or_else(|| ProcessError::SpawnFailed(format!("{} has no standard input", command.program)))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| ProcessError::SpawnFailed(format!("{} has no standard output", command.program)))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| ProcessError::SpawnFailed(format!("{} has no standard error", command.program)))?;

        let (sender, receiver) = output_channel(OUTPUT_BACKLOG);
        let stderr_drain = Arc::new(StderrDrain::default());
        let output_drain = Arc::clone(&stderr_drain);
        thread::spawn(move || carry(output, sender, &output_drain));

        let diagnostics = Arc::new(Mutex::new(ChildDiagnostics {
            stderr: StderrCapture::new(STDERR_HEAD_CAPACITY, STDERR_TAIL_CAPACITY),
            exit: None,
        }));
        let drained = Arc::clone(&diagnostics);
        let reader_drain = Arc::clone(&stderr_drain);
        #[cfg(test)]
        let reader_gate = STDERR_READER_GATE.take();
        thread::spawn(move || {
            #[cfg(test)]
            if let Some(gate) = reader_gate {
                let _ = gate.recv();
            }
            drain_stderr(stderr, &drained);
            reader_drain.complete();
        });

        let (jobs, queued) = sync_channel(INPUT_BACKLOG);
        thread::spawn(move || feed_input(input, &queued));

        // Dropping an awaiting future must not abandon child cleanup.
        let (lifecycle, requests) = sync_channel(LIFECYCLE_BACKLOG);
        let observed = Arc::clone(&diagnostics);
        thread::spawn(move || own_child(child, &requests, &observed, &stderr_drain));

        Ok(Attached {
            process: Box::new(NativeAttachedProcess {
                lifecycle,
                input: Some(jobs),
                diagnostics,
            }),
            output: Box::pin(receiver),
        })
    }
}

/// Bytes waiting to go into a child's standard input, and where to say how it
/// went.
struct InputWrite {
    bytes: Vec<u8>,
    done: oneshot::Sender<std::io::Result<()>>,
}

/// Writes what it is handed into the child's standard input, in order.
///
/// A write nobody is waiting for any more is not started, and the pipe closes
/// when the last sender goes.
fn feed_input(mut input: ChildStdin, jobs: &Receiver<InputWrite>) {
    while let Ok(job) = jobs.recv() {
        if job.done.is_canceled() {
            continue;
        }
        let outcome = input.write_all(&job.bytes).and_then(|()| input.flush());
        let failed = outcome.is_err();
        let _ = job.done.send(outcome);
        if failed {
            return;
        }
    }
}

/// A child this process is still talking to.
struct NativeAttachedProcess {
    lifecycle: SyncSender<LifecycleRequest>,
    input: Option<SyncSender<InputWrite>>,
    diagnostics: Arc<Mutex<ChildDiagnostics>>,
}

#[async_trait]
impl AttachedProcess for NativeAttachedProcess {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), ProcessError> {
        let Some(input) = self.input.as_mut() else {
            return Err(ProcessError::SpawnFailed(
                "the child's standard input is closed".to_owned(),
            ));
        };
        let (done, written) = oneshot::channel();
        input
            .try_send(InputWrite {
                bytes: bytes.to_vec(),
                done,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => {
                    ProcessError::SpawnFailed("the child's standard input has too many writes waiting".to_owned())
                }
                TrySendError::Disconnected(_) => {
                    ProcessError::SpawnFailed("the child's standard input is closed".to_owned())
                }
            })?;
        match written.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(ProcessError::SpawnFailed(error.to_string())),
            Err(_) => Err(ProcessError::SpawnFailed(
                "the child's standard input is closed".to_owned(),
            )),
        }
    }

    async fn close_input(&mut self) {
        self.input = None;
    }

    async fn terminate(&mut self) {
        self.input = None;
        let (done, terminated) = oneshot::channel();
        if self.lifecycle.try_send(LifecycleRequest::Terminate(done)).is_ok() {
            let _ = terminated.await;
        }
    }

    async fn reap(&mut self) -> Option<ExitStatus> {
        self.input = None;
        let (done, reaped) = oneshot::channel();
        self.lifecycle.try_send(LifecycleRequest::Reap(done)).ok()?;
        reaped.await.ok().flatten()
    }

    fn diagnostics(&self) -> ChildDiagnostics {
        self.diagnostics
            .lock()
            .map(|diagnostics| diagnostics.clone())
            .unwrap_or_default()
    }
}

enum LifecycleRequest {
    Terminate(oneshot::Sender<()>),
    Reap(oneshot::Sender<Option<ExitStatus>>),
}

fn own_child(
    mut child: Child,
    requests: &Receiver<LifecycleRequest>,
    diagnostics: &Arc<Mutex<ChildDiagnostics>>,
    stderr_drain: &StderrDrain,
) {
    let mut termination = None;
    let mut terminating = None;
    let mut reaping = None;
    let mut exit = None;
    let mut reaped = false;
    let mut crash_cleanup = Some(AttachedGroupRegistration(child.id()));
    loop {
        let request = if reaped || (termination.is_none() && reaping.is_none()) {
            requests.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            requests.recv_timeout(DEFAULT_POLL_INTERVAL)
        };
        match request {
            Ok(LifecycleRequest::Terminate(done)) => {
                if reaped {
                    signal_attached(&mut child, Escalation::Asked);
                    let _ = done.send(());
                } else {
                    if termination.is_none() {
                        signal_attached(&mut child, Escalation::Asked);
                        termination = Some(Instant::now() + TERMINATION_GRACE);
                    }
                    terminating = Some(done);
                }
            }
            Ok(LifecycleRequest::Reap(done)) => {
                if reaped {
                    if let Some(registration) = crash_cleanup.take() {
                        registration.release();
                    }
                    let _ = done.send(exit);
                } else {
                    reaping = Some(done);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                if !reaped {
                    signal_attached(&mut child, Escalation::Told);
                    let exit = child.wait().ok().map(ended);
                    stderr_drain.wait();
                    record_exit(exit, diagnostics);
                }
                if let Some(registration) = crash_cleanup.take() {
                    registration.release();
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if reaped {
            continue;
        }
        match child.try_wait() {
            Ok(None) => {}
            outcome => {
                exit = match outcome {
                    Ok(status) => status.map(ended),
                    Err(_) => {
                        signal_attached(&mut child, Escalation::Told);
                        child.wait().ok().map(ended)
                    }
                };
                stderr_drain.wait();
                record_exit(exit, diagnostics);
                reaped = true;
                if let Some(done) = terminating.take() {
                    let _ = done.send(());
                }
                if let Some(done) = reaping.take() {
                    if let Some(registration) = crash_cleanup.take() {
                        registration.release();
                    }
                    let _ = done.send(exit);
                }
                continue;
            }
        }
        if termination.is_some_and(|deadline| Instant::now() >= deadline) {
            signal_attached(&mut child, Escalation::Told);
            termination = None;
            if let Some(done) = terminating.take() {
                let _ = done.send(());
            }
        }
    }
}

fn signal_attached(child: &mut Child, escalation: Escalation) {
    signal_group(child, escalation);
}

struct AttachedGroupRegistration(u32);

impl AttachedGroupRegistration {
    fn release(self) {
        let leader = self.0;
        #[cfg(unix)]
        crate::exit_reaper::reaped(leader);
        #[cfg(not(unix))]
        let _ = leader;
    }
}

fn record_exit(exit: Option<ExitStatus>, diagnostics: &Arc<Mutex<ChildDiagnostics>>) {
    if let Ok(mut diagnostics) = diagnostics.lock() {
        diagnostics.exit = exit;
    }
}

/// Reads the child's output until it stops or nobody is listening.
///
/// Waits for room in the queue before it reads again, so a reader that has
/// fallen behind leaves the rest in the pipe, where the server feels it.
fn carry(mut output: ChildStdout, mut sender: OutputSender<Result<Bytes, ProcessError>>, stderr_drain: &StderrDrain) {
    let mut buffer = vec![0_u8; READ_CHUNK];
    loop {
        match output.read(&mut buffer) {
            Ok(0) => {
                stderr_drain.wait();
                return;
            }
            Ok(read) => {
                let chunk = Bytes::copy_from_slice(&buffer[..read]);
                if hand_over(&mut sender, Ok(chunk)).is_err() {
                    return;
                }
            }
            Err(error) => {
                let failure = ProcessError::SpawnFailed(error.to_string());
                let _ = hand_over(&mut sender, Err(failure));
                return;
            }
        }
    }
}

/// Waits for room in `sender`, then puts `item` in it.
fn hand_over(
    sender: &mut OutputSender<Result<Bytes, ProcessError>>,
    item: Result<Bytes, ProcessError>,
) -> Result<(), ()> {
    futures_executor::block_on(std::future::poll_fn(|context| sender.poll_ready(context))).map_err(|_| ())?;
    sender.try_send(item).map_err(|_| ())
}

/// Reads the child's standard error into `diagnostics` until it stops.
///
/// EOF and lifecycle owners wait on a separate bounded completion signal,
/// because joining this thread would let inherited pipes stall cleanup.
fn drain_stderr(mut stderr: ChildStderr, diagnostics: &Arc<Mutex<ChildDiagnostics>>) {
    let mut buffer = vec![0_u8; READ_CHUNK];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                let Ok(mut diagnostics) = diagnostics.lock() else {
                    return;
                };
                diagnostics.stderr.push(&buffer[..read]);
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static STDERR_READER_GATE: std::cell::RefCell<Option<Receiver<()>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(all(test, unix))]
mod tests;
