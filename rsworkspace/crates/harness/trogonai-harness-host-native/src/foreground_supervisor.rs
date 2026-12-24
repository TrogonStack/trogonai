//! Being the second copy of trogonai that watches a foreground command.
//!
//! On Linux, [`NativeForegroundSupervisor::bind_lifetime_to_parent`] asks the kernel to deliver `SIGKILL` when the process that spawned this one dies.

use std::io::{Read, Write};

use async_trait::async_trait;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};
use signal_hook::consts::signal::SIGTERM;
use trogonai_harness_host::foreground_session::{
    ForegroundSupervisor, READY_BYTE, RELEASE_BYTE, SupervisedTarget, SupervisorError, SupervisorExit, TargetStart,
    TerminationWatch,
};
use trogonai_harness_host::process::{Command, ExitStatus, ProcessError};
use trogonai_harness_host::process_lineage::ProcessId;

/// Runs a foreground command's supervisor on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeForegroundSupervisor;

impl NativeForegroundSupervisor {
    /// A supervisor that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Asks the kernel to end this process when the process that spawned it dies.
    ///
    /// Linux only, and a no-op everywhere else. `PR_SET_PDEATHSIG` is cleared by `fork`, so the command this supervisor starts is not covered, and `pre_exec` is not available in this crate.
    ///
    /// If the parent is already gone, this process exits. The signal will not
    /// be delivered for a death that already happened, and starting the command
    /// after that would leave it with nobody watching.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] when the kernel refuses the request.
    pub fn bind_lifetime_to_parent(&self) -> Result<(), SupervisorError> {
        bind_lifetime_to_parent()
    }
}

#[async_trait]
impl ForegroundSupervisor for NativeForegroundSupervisor {
    fn detach(&self) -> Result<(), SupervisorError> {
        rustix::process::setsid()
            .map(|_| ())
            .map_err(|error| SupervisorError::Refused(error.to_string()))
    }

    fn watch_termination(&self) -> Result<TerminationWatch, SupervisorError> {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        signal_hook::flag::register(SIGTERM, std::sync::Arc::clone(&flag))
            .map(|_id| TerminationWatch::over(flag))
            .map_err(|error| SupervisorError::Refused(error.to_string()))
    }

    fn adopt_orphans(&self) -> Result<(), SupervisorError> {
        adopt_orphans()
    }

    async fn announce_ready(&self) -> Result<(), SupervisorError> {
        let mut stderr = std::io::stderr().lock();
        stderr
            .write_all(&[READY_BYTE])
            .and_then(|()| stderr.flush())
            .map_err(|error| SupervisorError::Refused(error.to_string()))
    }

    async fn await_release(&self) -> Result<(), SupervisorError> {
        let mut byte = [0_u8; 1];
        std::io::stdin()
            .lock()
            .read_exact(&mut byte)
            .map_err(|_error| SupervisorError::NotReleased)?;
        if byte[0] == RELEASE_BYTE {
            Ok(())
        } else {
            Err(SupervisorError::NotReleased)
        }
    }

    async fn report_launch_failure(&self, marker: &str) {
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(marker.as_bytes());
        let _ = stderr.flush();
    }

    /// Starting a process atomically suspended requires `pre_exec`, which is unsafe. This workspace forbids unsafe code, so [`TargetStart::Suspended`] sends `SIGSTOP` after spawn; the child can briefly run before that stop arrives.
    async fn start_target(
        &self,
        command: Command,
        start: TargetStart,
    ) -> Result<Box<dyn SupervisedTarget>, ProcessError> {
        let mut os = crate::process::program(&command)?;
        os.stdin(std::process::Stdio::inherit());
        os.stdout(std::process::Stdio::inherit());
        os.stderr(std::process::Stdio::inherit());
        // No process group of its own: the target inherits this session's
        // group, the one `detach`'s `setsid` made, so a `SIGTERM` sent to the
        // foreground process group reaches the supervisor and the target
        // together, which is what `watch_termination`'s doc promises.
        let child = crate::process::started(os, &command)?;
        let pid = process_id(&child).ok_or_else(|| ProcessError::SpawnFailed("no process id".to_owned()))?;
        if start == TargetStart::Suspended
            && let Some(target) = raw_pid(pid)
        {
            let _ = kill_process(target, Signal::STOP);
        }
        Ok(Box::new(NativeSupervisedTarget { pid, status: None }))
    }

    fn end(&self, exit: SupervisorExit) {
        if let SupervisorExit::Reraise(signal) = exit {
            let _ = signal_hook::low_level::emulate_default_handler(signal);
        }
        std::process::exit(i32::from(exit.code()));
    }
}

#[cfg(target_os = "linux")]
fn bind_lifetime_to_parent() -> Result<(), SupervisorError> {
    let parent = rustix::process::getppid();
    rustix::process::set_parent_process_death_signal(Some(Signal::KILL))
        .map_err(|error| SupervisorError::Refused(error.to_string()))?;
    if rustix::process::getppid() != parent {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn bind_lifetime_to_parent() -> Result<(), SupervisorError> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn adopt_orphans() -> Result<(), SupervisorError> {
    rustix::process::set_child_subreaper(Some(rustix::process::getpid()))
        .map_err(|error| SupervisorError::Refused(error.to_string()))
}

#[cfg(not(target_os = "linux"))]
fn adopt_orphans() -> Result<(), SupervisorError> {
    Ok(())
}

/// The target a [`NativeForegroundSupervisor`] started.
pub struct NativeSupervisedTarget {
    pid: ProcessId,
    status: Option<ExitStatus>,
}

#[async_trait]
impl SupervisedTarget for NativeSupervisedTarget {
    fn pid(&self) -> Option<ProcessId> {
        Some(self.pid)
    }

    async fn ended(&mut self) -> Option<ExitStatus> {
        if let Some(status) = self.status {
            return Some(status);
        }
        let target = raw_pid(self.pid)?;
        loop {
            // No `WUNTRACED`: a target this process has just `SIGSTOP`'d for
            // `TargetStart::Suspended` must keep reading as "still running"
            // until it actually exits or dies of a signal.
            match waitpid(Some(target), WaitOptions::NOHANG) {
                Ok(Some((_, wait_status))) => {
                    let status = exit_status(wait_status);
                    self.status = status;
                    return status;
                }
                Ok(None) => return None,
                Err(Errno::INTR) => continue,
                Err(_) => return None,
            }
        }
    }

    async fn kill(&mut self) {
        if self.status.is_some() {
            return;
        }
        if let Some(target) = raw_pid(self.pid) {
            let _ = kill_process(target, Signal::KILL);
        }
    }

    async fn reap(&mut self) -> Option<ExitStatus> {
        if let Some(status) = self.status {
            return Some(status);
        }
        let target = raw_pid(self.pid)?;
        loop {
            match waitpid(Some(target), WaitOptions::empty()) {
                Ok(Some((_, wait_status))) => {
                    let status = exit_status(wait_status);
                    self.status = status;
                    return status;
                }
                Ok(None) => continue,
                Err(Errno::INTR) => continue,
                Err(_) => return None,
            }
        }
    }
}

fn process_id(child: &std::process::Child) -> Option<ProcessId> {
    i32::try_from(child.id()).ok().and_then(ProcessId::new)
}

fn raw_pid(pid: ProcessId) -> Option<Pid> {
    Pid::from_raw(pid.get())
}

fn exit_status(status: rustix::process::WaitStatus) -> Option<ExitStatus> {
    if let Some(code) = status.exit_status() {
        return Some(ExitStatus::Code(code));
    }
    if let Some(signal) = status.terminating_signal() {
        return Some(ExitStatus::Signal(signal));
    }
    None
}

#[cfg(test)]
mod tests;
