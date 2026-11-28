//! Running a terminal-attached command and reading everything it does off one
//! stream.
//!
//! `trogonai-harness-terminal` is in the wasm32 build set and cannot name a pty, a
//! `setsid`, or a `tcsetpgrp`; `trogonai-harness-host-native` cannot be reached from above
//! `trogonai-harness-host`. This is the only layer left for the operating-system half of
//! either reference file, so it is a trait rather than a call.
//!
//! A scripted double for this trait, `ScriptedTerminalSessions` and
//! `ScriptedTerminalHandle`, lives in [`crate::memory`] behind the `memory`
//! feature, alongside every other in-memory double this crate hands its
//! callers.

use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;

use crate::process::{Command, ExitStatus};
use crate::process_lineage::ProcessId;

/// Why a terminal session could not be opened, written to, resized, or
/// signalled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalSessionError {
    /// This host has no terminals to open.
    #[error("this host cannot open a terminal session")]
    Unsupported,
    /// The host could have opened one, and did not.
    #[error("the terminal session could not be started: {0}")]
    Refused(String),
    /// The session had already ended when this was asked of it.
    #[error("the terminal session has already ended")]
    Ended,
}

/// How big a terminal is, in the two units a screen is ever measured in.
///
/// Not `trogonai_harness_terminal::render::Dimensions`: that type is a layer above this
/// crate, and naming it here would put an `trogonai-harness-terminal` edge on a crate the
/// wasm32 build depends on. This is the plain pair a resize call needs, with
/// nothing this seam does not use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    /// How many rows the terminal has.
    pub rows: u16,
    /// How many columns the terminal has.
    pub columns: u16,
}

impl TerminalSize {
    /// A terminal `rows` tall and `columns` wide.
    #[must_use]
    pub const fn new(rows: u16, columns: u16) -> Self {
        Self { rows, columns }
    }
}

/// A signal aimed at a terminal's foreground process group.
///
/// Mirrors `contracts.Signal`, which lives in `trogonai-harness-terminal` above this crate
/// and so cannot be named from here. `process_lineage::Signal` was not reused
/// in its place: its variants answer a different question, descendant-tree
/// bookkeeping for a process table, and do not line up one-to-one with this
/// one (no `Continue` here, an extra `Quit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalSignal {
    /// The terminal hung up.
    Hangup,
    /// The person asked the foreground command to stop (`Ctrl-C`).
    Interrupt,
    /// The person asked the foreground command to quit and dump core.
    Quit,
    /// Asked to end, with a chance to clean up.
    Terminate,
    /// Ended outright.
    Kill,
}

/// Why a terminal could not be readied for the command it was about to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalStartupFailure {
    /// The shell named in the launch could not be started at all.
    ShellUnavailable,
    /// The control channel that reports readiness never came up.
    ControlFailed,
    /// The shell started, but never reported itself ready.
    ProfileFailed,
}

/// What a terminal session reported becoming ready, mid-run, or unable to
/// start.
///
/// Mirrors `ControlKind`, minus `command_exited` and `command_signal`, which are
/// [`TerminalEvent::Ended`] here rather than a lifecycle of their own: this seam already has
/// one event for how a run ended, reusing [`ExitStatus`] from [`crate::process`], and a second
/// one saying the same thing would be two ways to ask what a run's outcome was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalLifecycle {
    /// The terminal exists and the command has been started inside it.
    Prepared,
    /// Reported only when [`TerminalLaunch::bootstrap`] was given a script:
    /// this is the marker that script writes, not something the pty itself
    /// can observe on its own.
    ShellReady(ProcessId),
    /// The target command named in the launch has started, inside the shell
    /// the bootstrap script prepared, naming that command's process id the
    /// same way [`Self::ShellReady`] does.
    CommandStarted(ProcessId),
    /// The terminal could not be readied for the command it was about to run.
    StartupFailed(TerminalStartupFailure),
}

/// What a terminal session is asked to run, and how.
#[derive(Debug, Clone)]
pub struct TerminalLaunch {
    /// The shell, or other command, to run inside the terminal.
    pub command: Command,
    /// The terminal's size when the command starts.
    pub size: TerminalSize,
    /// A script run before the session can report
    /// [`TerminalLifecycle::ShellReady`] or [`TerminalLifecycle::CommandStarted`].
    ///
    /// `None` when the caller only wants a bare pty: [`TerminalLifecycle::Prepared`]
    /// and [`TerminalEvent::Ended`] are still reported, and the two markers
    /// that depend on a script never are.
    pub bootstrap: Option<Vec<u8>>,
    /// Whether `command` is a distinct command to run inside the shell,
    /// rather than the interactive shell itself.
    ///
    /// `true` by default: most launches name a command. A plain interactive shell, with nothing
    /// of its own to report starting once [`TerminalLifecycle::ShellReady`] already named the
    /// same process, sets this `false` through [`Self::shell_only`].
    pub names_a_distinct_command: bool,
}

impl TerminalLaunch {
    /// Runs `command` in a terminal `size` big, with no readiness script.
    #[must_use]
    pub const fn bare(command: Command, size: TerminalSize) -> Self {
        Self {
            command,
            size,
            bootstrap: None,
            names_a_distinct_command: true,
        }
    }

    /// The same launch, with `script` run first for its readiness markers.
    #[must_use]
    pub fn with_bootstrap(mut self, script: Vec<u8>) -> Self {
        self.bootstrap = Some(script);
        self
    }

    /// The same launch, naming no command beyond the interactive shell
    /// itself: [`TerminalLifecycle::CommandStarted`] is never reported for
    /// it.
    #[must_use]
    pub const fn shell_only(mut self) -> Self {
        self.names_a_distinct_command = false;
        self
    }
}

/// Something a running terminal session did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// The command wrote these bytes.
    Output(Vec<u8>),
    /// The session reached a point in its lifecycle worth reporting on its
    /// own, distinct from output and from ending.
    Lifecycle(TerminalLifecycle),
    /// The command ended, and so did the session.
    Ended(ExitStatus),
}

/// A running terminal session, read one event at a time.
///
/// Dropping the handle does not end the session; call
/// [`TerminalHandle::close`] for that. A caller that only wants to stop
/// reading can simply stop polling the stream.
pub type TerminalEvents = Pin<Box<dyn Stream<Item = Result<TerminalEvent, TerminalSessionError>> + Send>>;

/// Something that can put a command in a terminal of its own.
#[async_trait]
pub trait TerminalSessions: Send + Sync {
    /// Opens a terminal and starts `launch` inside it.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalSessionError::Unsupported`] on a host with no
    /// terminals, and [`TerminalSessionError::Refused`] when this host has
    /// terminals and still could not open one.
    async fn open(&self, launch: TerminalLaunch) -> Result<Box<dyn TerminalHandle>, TerminalSessionError>;
}

/// A terminal session this process is running or attached to.
#[async_trait]
pub trait TerminalHandle: Send {
    /// Reads what this session does, one event at a time, in the order it
    /// happened.
    ///
    /// Answers `None` after the first call: the events go to one reader, and
    /// a second one would be reading the ones the first left.
    fn events(&mut self) -> Option<TerminalEvents>;

    /// Writes `bytes` to the command's standard input, as if typed.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalSessionError::Ended`] once the session has ended.
    async fn write(&self, bytes: &[u8]) -> Result<(), TerminalSessionError>;

    /// Delivers terminal end-of-input while leaving output available.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalSessionError::Ended`] once the session has ended.
    async fn close_input(&self) -> Result<(), TerminalSessionError>;

    /// Tells the terminal, and the command inside it, that it is now `size`.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalSessionError::Ended`] once the session has ended.
    async fn resize(&self, size: TerminalSize) -> Result<(), TerminalSessionError>;

    /// Sends `signal` to the terminal's foreground process group.
    ///
    /// From here, signalling reaches only the group the terminal itself is in charge of.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalSessionError::Ended`] once the session has ended.
    async fn signal(&self, signal: TerminalSignal) -> Result<(), TerminalSessionError>;

    /// Ends the session, waiting up to `grace` for the command to leave on
    /// its own before it is ended outright.
    async fn close(&self, grace: Duration);

    /// Kills the terminal's foreground process group at once, without
    /// waiting, for a caller whose shutdown budget ran out before
    /// [`Self::close`] could confirm the command ended.
    fn force_kill(&self) {}
}

/// A terminal seam for hosts with none to open.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalSessions;

#[async_trait]
impl TerminalSessions for NoTerminalSessions {
    async fn open(&self, _launch: TerminalLaunch) -> Result<Box<dyn TerminalHandle>, TerminalSessionError> {
        Err(TerminalSessionError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_terminals_says_so_rather_than_failing_obscurely() {
        let opened = futures_executor::block_on(
            NoTerminalSessions.open(TerminalLaunch::bare(Command::new("bash"), TerminalSize::new(24, 80))),
        );
        assert_eq!(opened.err(), Some(TerminalSessionError::Unsupported));
    }
}
