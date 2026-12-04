//! The native pty control channel's frame kinds and marker protocol.

pub(crate) use crate::native_session::constants::CONTROL_FRAME_LEN;

/// What a frame on the native pty control channel reports.
///
/// `pub`, along with [`write_control_fd`], [`StartupFailure`],
/// [`ControlPhase`] and [`control_finished`]: `trogonai-harness-cli`'s composition of
/// `runLauncher`'s tail names these to report `.prepared`/`.startup_failed`
/// on the launcher's own standard error and to judge `trusted_term`, and
/// that composition lives outside this crate (see
/// [`super::run_launcher::LauncherControlSeams`]'s doc comment for why).
/// [`ControlFrame`], [`MarkerKind`] and the rest of this file's wire codec
/// stay `pub(crate)`: nothing outside this crate encodes or decodes a raw
/// frame or a marker directly, only reports the two outcomes above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControlKind {
    /// The terminal is set up and the launched command is running in it.
    Prepared = 1,
    /// The shell inside the terminal announced itself interactively ready.
    ShellReady = 2,
    /// A queued command has started inside the shell.
    CommandStarted = 3,
    /// The launched command exited; `value` is its exit code.
    CommandExited = 4,
    /// The launched command was killed by a signal; `value` is the signal
    /// number.
    CommandSignal = 5,
    /// The terminal could not be readied; `value` names a [`StartupFailure`].
    StartupFailed = 6,
    /// The terminal reported an unrecognised termination shape.
    InvalidTerm = 7,
}

impl ControlKind {
    fn from_byte(byte: u8) -> Result<Self, InvalidControlFrameError> {
        match byte {
            1 => Ok(Self::Prepared),
            2 => Ok(Self::ShellReady),
            3 => Ok(Self::CommandStarted),
            4 => Ok(Self::CommandExited),
            5 => Ok(Self::CommandSignal),
            6 => Ok(Self::StartupFailed),
            7 => Ok(Self::InvalidTerm),
            _ => Err(InvalidControlFrameError),
        }
    }
}

/// One frame on the native pty control channel: what happened, and a value
/// that means something different for each [`ControlKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ControlFrame {
    pub(crate) kind: ControlKind,
    pub(crate) value: u32,
}

/// A byte sequence is not [`CONTROL_FRAME_LEN`] bytes of a recognised
/// [`ControlKind`] followed by a little-endian `u32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a valid native control frame")]
pub(crate) struct InvalidControlFrameError;

/// The bytes `writeControlFd` writes for one frame.
pub(crate) fn encode_control_frame(kind: ControlKind, value: u32) -> [u8; CONTROL_FRAME_LEN] {
    let mut bytes = [0u8; CONTROL_FRAME_LEN];
    bytes[0] = kind as u8;
    bytes[1..5].copy_from_slice(&value.to_le_bytes());
    bytes
}

/// The frame `readControlFile` decodes from [`CONTROL_FRAME_LEN`] bytes.
pub(crate) fn decode_control_frame(bytes: &[u8]) -> Result<ControlFrame, InvalidControlFrameError> {
    if bytes.len() != CONTROL_FRAME_LEN {
        return Err(InvalidControlFrameError);
    }
    let kind = ControlKind::from_byte(bytes[0])?;
    let value = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    Ok(ControlFrame { kind, value })
}

/// Reports one control frame on the launcher's own standard error, which the
/// host process that spawned the launcher reads as the native pty control
/// channel.
pub async fn write_control_fd(
    output: &mut dyn trogonai_harness_host::standard_output::StandardOutput,
    kind: ControlKind,
    value: u32,
) -> Result<(), trogonai_harness_host::standard_output::StandardOutputError> {
    output.write(&encode_control_frame(kind, value)).await
}

/// Why a launched shell failed before it could run anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupFailure {
    /// The command could not be started at all.
    ShellUnavailable = 1,
    /// The marker handshake never reached a phase [`control_finished`]
    /// trusts: `trusted_term` came back false.
    ProfileFailed = 2,
    /// The control loop itself failed before the handshake could finish.
    ControlFailed = 3,
}

/// What a marker frame on the native control socket announces.
///
/// A different type from `tmux_session`'s `MarkerKind`: this one
/// authenticates the native pty control socket, not the tmux lifecycle file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MarkerKind {
    ShellReady = 1,
    CommandStarted = 2,
}

/// Where a launched shell is in the native control socket's marker
/// handshake.
///
/// A different type from `tmux_session`'s `ControlPhase`: the two backends
/// authenticate over different transports and do not share state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControlPhase {
    /// No marker has arrived yet.
    AwaitingShell,
    /// The shell announced itself interactively ready.
    ShellReady,
    /// A queued command announced itself started.
    CommandStarted,
}

/// The phase transition one marker frame drives.
///
/// Extracted from `LauncherControl.acceptMarker`, whose shape is `guard clause -> I/O -> phase
/// = next`.
pub(crate) fn accept_marker_transition(
    phase: ControlPhase,
    kind: MarkerKind,
    has_queued_command: bool,
) -> Option<ControlPhase> {
    match (phase, kind) {
        (ControlPhase::AwaitingShell, MarkerKind::ShellReady) => Some(ControlPhase::ShellReady),
        (ControlPhase::ShellReady, MarkerKind::CommandStarted) if has_queued_command => {
            Some(ControlPhase::CommandStarted)
        }
        _ => None,
    }
}

/// Whether the marker handshake is finished at `phase`.
///
/// Extracted from the `finished` computation in `LauncherControl.runInner`.
pub fn control_finished(phase: ControlPhase, has_queued_command: bool) -> bool {
    phase == ControlPhase::CommandStarted || (phase == ControlPhase::ShellReady && !has_queued_command)
}

#[cfg(test)]
mod tests;
