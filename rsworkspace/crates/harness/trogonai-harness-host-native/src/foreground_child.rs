//! Handing a real child the terminal, on a machine that has one.

use std::os::unix::process::CommandExt as _;
use std::process::{Child, Stdio};
use std::sync::Arc;

use async_trait::async_trait;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitOptions, kill_process, kill_process_group, waitpid};
use trogonai_harness_host::foreground_child::{
    ForegroundChild, ForegroundChildError, ForegroundChildren, ForegroundRace, ForegroundTerm,
};
use trogonai_harness_host::process::Command;
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;

/// Starts commands as native processes, in a group of their own.
pub struct NativeForegroundChildren {
    tracer: Arc<Tracer>,
}

impl NativeForegroundChildren {
    /// Creates a foreground-child launcher using the supplied diagnostic trace.
    #[must_use]
    pub fn new(tracer: Arc<Tracer>) -> Self {
        Self { tracer }
    }
}

#[async_trait]
impl ForegroundChildren for NativeForegroundChildren {
    async fn spawn(&self, command: Command) -> Result<Box<dyn ForegroundChild>, ForegroundChildError> {
        let mut os =
            crate::process::program(&command).map_err(|error| ForegroundChildError::SpawnFailed(error.to_string()))?;
        os.stdin(Stdio::inherit());
        os.stdout(Stdio::inherit());
        os.stderr(Stdio::inherit());
        os.process_group(0);
        let child = crate::process::started(os, &command)
            .map_err(|error| ForegroundChildError::SpawnFailed(error.to_string()))?;
        let pid = process_id(&child).ok_or_else(|| ForegroundChildError::SpawnFailed("no process id".to_owned()))?;
        // The `Child` is not kept: dropping it does not touch the process, and
        // everything past this point reaches it by pid through `rustix`, the
        // only way to pass `WUNTRACED` to `waitpid` at all.
        Ok(Box::new(NativeForegroundChild {
            pid,
            tracer: Arc::clone(&self.tracer),
        }))
    }
}

/// A child started by [`NativeForegroundChildren`].
pub struct NativeForegroundChild {
    pid: ProcessId,
    tracer: Arc<Tracer>,
}

impl NativeForegroundChild {
    /// Wraps a child this process already started by some other route, so
    /// every method past that point reaches it the same way
    /// [`NativeForegroundChildren::spawn`]'s own child does: by pid, through
    /// `rustix`.
    ///
    /// For [`crate::launcher_tail::run_launcher_tail`], whose own spawn has to wire three duplicates of the launcher's terminal descriptor to the child's standard streams rather than inherit this process's own, which is not a shape [`NativeForegroundChildren::spawn`] offers.
    pub(crate) fn from_pid(pid: ProcessId) -> Self {
        Self {
            pid,
            tracer: Arc::new(Tracer::disabled()),
        }
    }
}

#[async_trait]
impl ForegroundChild for NativeForegroundChild {
    fn pid(&self) -> ProcessId {
        self.pid
    }

    async fn hand_terminal(&self) -> Result<(), ForegroundChildError> {
        let target = raw_pid(self.pid).ok_or(ForegroundChildError::HandoffFailed)?;
        rustix::termios::tcsetpgrp(std::io::stdout(), target).map_err(|_| ForegroundChildError::HandoffFailed)
    }

    async fn resume(&self) -> Result<(), ForegroundChildError> {
        signal_group(self.pid, Signal::CONT)
    }

    async fn wait(&mut self, race: ForegroundRace) -> Result<ForegroundTerm, ForegroundChildError> {
        let target = raw_pid(self.pid).ok_or(ForegroundChildError::WaitFailed)?;
        let mut observe_stops = true;
        loop {
            let options = if observe_stops {
                WaitOptions::UNTRACED
            } else {
                WaitOptions::empty()
            };
            let status = match waitpid(Some(target), options) {
                Ok(Some((_, status))) => status,
                Ok(None) => continue,
                Err(Errno::INTR) => continue,
                Err(_) => return Err(ForegroundChildError::WaitFailed),
            };
            if let Some(code) = status.exit_status() {
                return Ok(ForegroundTerm::Exited(code));
            }
            if let Some(signal) = status.terminating_signal() {
                return Ok(ForegroundTerm::Signaled(signal));
            }
            if let Some(stop_signal) = status.stopping_signal() {
                if races(race, stop_signal) {
                    self.resume().await?;
                    let pid = self.pid.get();
                    trace_log!(
                        self.tracer,
                        "terminal_host",
                        "resumed terminal child after foreground race pid={pid}"
                    );
                } else {
                    observe_stops = false;
                }
                continue;
            }
            return Ok(ForegroundTerm::Unknown(status.as_raw()));
        }
    }

    async fn try_wait(&mut self) -> Result<Option<ForegroundTerm>, ForegroundChildError> {
        let target = raw_pid(self.pid).ok_or(ForegroundChildError::WaitFailed)?;
        loop {
            let status = match waitpid(Some(target), WaitOptions::NOHANG) {
                Ok(Some((_, status))) => status,
                Ok(None) => return Ok(None),
                Err(Errno::INTR) => continue,
                Err(_) => return Err(ForegroundChildError::WaitFailed),
            };
            if let Some(code) = status.exit_status() {
                return Ok(Some(ForegroundTerm::Exited(code)));
            }
            if let Some(signal) = status.terminating_signal() {
                return Ok(Some(ForegroundTerm::Signaled(signal)));
            }
            return Ok(Some(ForegroundTerm::Unknown(status.as_raw())));
        }
    }

    async fn terminate(&mut self) {
        if signal_group(self.pid, Signal::KILL).is_err() {
            let direct_kill_succeeded =
                raw_pid(self.pid).is_some_and(|target| kill_process(target, Signal::KILL).is_ok());
            let pid = self.pid.get();
            trace_log!(
                self.tracer,
                "terminal_host",
                "tmux child group termination failed pid={pid} direct_kill_succeeded={direct_kill_succeeded}"
            );
        }
        if let Some(target) = raw_pid(self.pid) {
            while let Err(Errno::INTR) = waitpid(Some(target), WaitOptions::empty()) {}
        }
    }
}

fn process_id(child: &Child) -> Option<ProcessId> {
    i32::try_from(child.id()).ok().and_then(ProcessId::new)
}

fn raw_pid(pid: ProcessId) -> Option<Pid> {
    Pid::from_raw(pid.get())
}

pub(crate) fn signal_group(pid: ProcessId, signal: Signal) -> Result<(), ForegroundChildError> {
    let target = raw_pid(pid).ok_or(ForegroundChildError::SignalFailed)?;
    loop {
        match kill_process_group(target, signal) {
            Ok(()) => return Ok(()),
            Err(Errno::INTR) => continue,
            Err(_) => return Err(ForegroundChildError::SignalFailed),
        }
    }
}

/// Whether `stop_signal` is one `race` treats as a handoff race rather than a
/// stop worth reporting.
fn races(race: ForegroundRace, stop_signal: i32) -> bool {
    match race {
        ForegroundRace::ReadOnly => stop_signal == Signal::TTIN.as_raw(),
        ForegroundRace::ReadOrWrite => stop_signal == Signal::TTIN.as_raw() || stop_signal == Signal::TTOU.as_raw(),
    }
}

#[cfg(test)]
mod tests;
