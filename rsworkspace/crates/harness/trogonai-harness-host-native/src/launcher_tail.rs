//! Platform operations for a foreground launcher after control admission.
//!
//! This crate cannot depend on the higher terminal protocol crate without inverting the dependency
//! graph. [`run_launcher_tail`] therefore returns typed launch failures and the foreground child;
//! the caller owns control-frame encoding, release synchronization, and terminal handoff policy.

use std::os::unix::process::CommandExt as _;
use std::process::Stdio;

use rustix::fd::OwnedFd;
use rustix::io;
use trogonai_harness_host::foreground_child::ForegroundChild;
use trogonai_harness_host::process::Command;
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_host::terminal_session::TerminalSize;

use crate::foreground_child::NativeForegroundChild;
use crate::pty::{LeadSessionError, lead_session_with_terminal};

/// Why [`run_launcher_tail`] could not hand a real command this process's
/// own terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherTailError {
    /// The process could not create its own terminal session.
    SessionCreationFailed,
    /// The `TIOCSCTTY` ioctl failed: standard output was not a terminal, or one was already attached to a different session.
    ControllingTerminalFailed,
    /// Resizing the newly attached terminal failed.
    ResizeFailed,
    /// The command could not be started.
    SpawnFailed(String),
}

/// Makes this process's own standard output its controlling terminal, sizes
/// it, and spawns `command` with that descriptor wired to all three of the
/// new child's standard streams and its own process group.
///
/// # Errors
///
/// Returns [`LauncherTailError`] if `setsid`, the controlling-terminal
/// ioctl, the resize, or the spawn itself fails.
pub fn run_launcher_tail(
    dimensions: TerminalSize,
    command: Command,
) -> Result<Box<dyn ForegroundChild>, LauncherTailError> {
    lead_session_with_terminal(std::io::stdout()).map_err(|error| match error {
        LeadSessionError::Session(_) => LauncherTailError::SessionCreationFailed,
        LeadSessionError::ControllingTerminal(_) => LauncherTailError::ControllingTerminalFailed,
    })?;
    crate::pty::resize_fd(std::io::stdout(), dimensions).map_err(|_| LauncherTailError::ResizeFailed)?;

    let mut os =
        crate::process::program(&command).map_err(|error| LauncherTailError::SpawnFailed(error.to_string()))?;
    os.stdin(Stdio::from(dup_stdout()?));
    os.stdout(Stdio::from(dup_stdout()?));
    os.stderr(Stdio::from(dup_stdout()?));
    os.process_group(0);
    let child =
        crate::process::started(os, &command).map_err(|error| LauncherTailError::SpawnFailed(error.to_string()))?;
    let pid = process_id(&child)
        .ok_or_else(|| LauncherTailError::SpawnFailed("the new child has no process id".to_owned()))?;

    Ok(Box::new(NativeForegroundChild::from_pid(pid)))
}

/// Duplicates this process's own standard output, reporting a duplication
/// failure the same way a failure to start the child at all is reported:
/// nothing has spawned yet, so there is nothing to distinguish a duplication
/// failure from any other reason the command never started.
fn dup_stdout() -> Result<OwnedFd, LauncherTailError> {
    io::dup(std::io::stdout()).map_err(|error| LauncherTailError::SpawnFailed(error.to_string()))
}

/// The process id `child` was started with, the same way
/// [`crate::foreground_child::NativeForegroundChildren`] learns its own.
fn process_id(child: &std::process::Child) -> Option<ProcessId> {
    i32::try_from(child.id()).ok().and_then(ProcessId::new)
}

#[cfg(test)]
mod tests;
