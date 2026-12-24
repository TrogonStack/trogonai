//! Starting this program again as a foreground-session supervisor.
//!
//! The supervisor-side platform work is [`crate::foreground_supervisor`].
//!
//! Every method blocks the calling thread, on the same terms as
//! [`crate::process::NativeProcessSpawn`]: the traits are async because a host
//! may answer from somewhere that has to be awaited, not because this one does.

use std::io::{self, Read, Write};
use std::pin::Pin;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_channel::mpsc::{Receiver, Sender, channel};
use futures_core::Stream;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, Signal, kill_process};
use trogonai_harness_host::foreground_session::{
    ForegroundSessions, READY_BYTE, RELEASE_BYTE, ReadySignal, SessionPhase, SupervisorError, SupervisorHandle,
};
use trogonai_harness_host::process::{
    Command, ExitStatus, PipelineEvent, PipelineEvents, PipelineStream, ProcessError,
};
use trogonai_harness_host::{Tracer, trace_log};

use crate::bounded::{EVENT_BACKLOG, send_waiting};
use crate::process::{DEFAULT_POLL_INTERVAL, Escalation, ended, program, signal_group, started};

mod constants;
#[cfg(test)]
use constants::SUPERVISOR_WRAPPER;
use constants::{READ_CHUNK_BYTES, READY_POLL, TRACE_SCOPE};

/// Starts supervisors as native processes, with all three of their pipes held.
#[derive(Debug)]
pub struct NativeForegroundSessions {
    tracer: Arc<Tracer>,
}

impl NativeForegroundSessions {
    /// Supervisors that reach the platform directly and log cleanup under
    /// `tracer`.
    #[must_use]
    pub fn new(tracer: Tracer) -> Self {
        Self {
            tracer: Arc::new(tracer),
        }
    }
}

#[async_trait]
impl ForegroundSessions for NativeForegroundSessions {
    fn executable(&self) -> Result<String, SupervisorError> {
        std::env::current_exe()
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|error| SupervisorError::Refused(error.to_string()))
    }

    async fn start(&self, command: Command) -> Result<Box<dyn SupervisorHandle>, ProcessError> {
        let mut os = program(&command)?;
        os.stdin(Stdio::piped());
        os.stdout(Stdio::piped());
        os.stderr(Stdio::piped());
        let mut child = started(os, &command)?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| ProcessError::SpawnFailed("supervisor has no standard error".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ProcessError::SpawnFailed("supervisor has no standard output".to_owned()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ProcessError::SpawnFailed("supervisor has no standard input".to_owned()))?;
        Ok(Box::new(NativeSupervisorHandle {
            child: Some(child),
            stderr: Some(stderr),
            stdout: Some(stdout),
            stdin: Some(stdin),
            events: None,
            tracer: Arc::clone(&self.tracer),
        }))
    }
}

/// A supervisor this process started and is waiting on.
struct NativeSupervisorHandle {
    child: Option<Child>,
    stderr: Option<ChildStderr>,
    stdout: Option<ChildStdout>,
    stdin: Option<ChildStdin>,
    events: Option<PipelineEvents>,
    tracer: Arc<Tracer>,
}

#[async_trait]
impl SupervisorHandle for NativeSupervisorHandle {
    async fn ready(&mut self, within: Duration) -> ReadySignal {
        let Some(stderr) = self.stderr.as_mut() else {
            return ReadySignal::Ended;
        };
        let deadline = Instant::now() + within;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return ReadySignal::Waiting;
            }
            match poll_stderr(stderr, READY_POLL.min(remaining)) {
                PollOutcome::Ready => return ReadySignal::Ready,
                PollOutcome::Malformed => return ReadySignal::Malformed,
                PollOutcome::Ended => return ReadySignal::Ended,
                PollOutcome::Waiting => {}
            }
        }
    }

    async fn release(&mut self, script: &[u8]) -> Result<(), ProcessError> {
        let Some(mut stdin) = self.stdin.take() else {
            return Err(ProcessError::SpawnFailed(
                "supervisor standard input is already closed".to_owned(),
            ));
        };
        stdin
            .write_all(&[RELEASE_BYTE])
            .and_then(|()| stdin.write_all(script))
            .and_then(|()| stdin.flush())
            .map_err(|error| ProcessError::SpawnFailed(error.to_string()))?;
        drop(stdin);
        Ok(())
    }

    fn output(&mut self) -> Option<PipelineEvents> {
        if self.events.is_some() {
            return None;
        }
        let stdout = self.stdout.take()?;
        let stderr = self.stderr.take()?;
        let child = self.child.take()?;
        let (sender, receiver) = channel(EVENT_BACKLOG);
        let readers = vec![
            stream_reader(stdout, 0, PipelineStream::Stdout, sender.clone()),
            stream_reader(stderr, 0, PipelineStream::Stderr, sender.clone()),
        ];
        let dropped = Arc::new(AtomicBool::new(false));
        let supervisor = supervise_child(child, readers, sender, Arc::clone(&dropped));
        self.events = Some(Box::pin(RunningSupervisor {
            events: receiver,
            dropped,
            supervisor: Some(supervisor),
        }));
        self.events.take()
    }

    async fn end(&mut self, phase: SessionPhase) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "foreground session cleanup phase={}",
            phase.as_str()
        );
        self.stdin = None;
        self.stdout = None;
        self.stderr = None;
        let Some(mut child) = self.child.take() else {
            return;
        };
        match phase {
            SessionPhase::BeforeReady => {
                if let Some(target) = raw_pid(child.id()) {
                    let _ = kill_process(target, Signal::KILL);
                }
            }
            SessionPhase::GroupReady => signal_group(&child, Escalation::Told),
        }
        let _ = child.wait();
    }
}

enum PollOutcome {
    Ready,
    Malformed,
    Ended,
    Waiting,
}

fn poll_stderr(stderr: &mut ChildStderr, within: Duration) -> PollOutcome {
    let timeout = Timespec {
        tv_sec: within.as_secs().try_into().unwrap_or(i64::MAX),
        tv_nsec: within.subsec_nanos().into(),
    };
    let mut poll_fds = [PollFd::new(stderr, PollFlags::IN)];
    let polled = match poll(&mut poll_fds, Some(&timeout)) {
        Ok(count) => count,
        Err(_) => return PollOutcome::Ended,
    };
    if polled == 0 {
        return PollOutcome::Waiting;
    }
    let revents = poll_fds[0].revents();
    if revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
        return PollOutcome::Ended;
    }
    if !revents.intersects(PollFlags::IN) {
        return PollOutcome::Waiting;
    }
    let mut byte = [0_u8; 1];
    match stderr.read(&mut byte) {
        Ok(0) => PollOutcome::Ended,
        Ok(1) if byte[0] == READY_BYTE => PollOutcome::Ready,
        Ok(_) => PollOutcome::Malformed,
        Err(_) => PollOutcome::Ended,
    }
}

fn stream_reader<R: Read + Send + 'static>(
    source: R,
    stage: usize,
    stream: PipelineStream,
    mut sender: Sender<Result<PipelineEvent, ProcessError>>,
) -> JoinHandle<Option<ProcessError>> {
    thread::spawn(move || {
        let mut source = source;
        let mut buffer = [0_u8; READ_CHUNK_BYTES];
        loop {
            match source.read(&mut buffer) {
                Ok(0) => return None,
                Ok(count) => {
                    let event = PipelineEvent::Wrote {
                        stage,
                        stream,
                        bytes: buffer[..count].to_vec(),
                    };
                    if send_waiting(&mut sender, Ok(event)).is_err() {
                        return None;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return None,
                Err(error) => {
                    return Some(ProcessError::SpawnFailed(error.to_string()));
                }
            }
        }
    })
}

fn supervise_child(
    mut child: Child,
    readers: Vec<JoinHandle<Option<ProcessError>>>,
    mut sender: Sender<Result<PipelineEvent, ProcessError>>,
    dropped: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while !readers.iter().all(JoinHandle::is_finished) && !dropped.load(Ordering::Acquire) {
            thread::sleep(DEFAULT_POLL_INTERVAL);
        }
        let mut failure = None;
        for reader in readers {
            if let Ok(Some(error)) = reader.join()
                && failure.is_none()
            {
                failure = Some(error);
            }
        }
        let status = match child.wait() {
            Ok(ended_status) => ended(ended_status),
            Err(error) => {
                if failure.is_none() {
                    failure = Some(ProcessError::SpawnFailed(error.to_string()));
                }
                ExitStatus::Code(-1)
            }
        };
        let last = match failure {
            Some(error) => Err(error),
            None => Ok(PipelineEvent::Ended {
                status,
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
            }),
        };
        let _ = send_waiting(&mut sender, last);
    })
}

struct RunningSupervisor {
    events: Receiver<Result<PipelineEvent, ProcessError>>,
    dropped: Arc<AtomicBool>,
    supervisor: Option<JoinHandle<()>>,
}

impl Stream for RunningSupervisor {
    type Item = Result<PipelineEvent, ProcessError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.events).poll_next(context)
    }
}

impl Drop for RunningSupervisor {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
        // Threads waiting for room in the queue stop waiting once it is closed.
        self.events.close();
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

fn raw_pid(id: u32) -> Option<Pid> {
    i32::try_from(id).ok().and_then(Pid::from_raw)
}

#[cfg(test)]
mod tests;
