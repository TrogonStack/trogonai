//! The on-disk lifecycle history a launched shell appends frames to.

pub(crate) use crate::tmux_session::constants::LIFECYCLE_FRAME_BYTES;

/// A lifecycle history is not a well-formed sequence of frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a tmux lifecycle history")]
pub struct MalformedTmuxLifecycleError;

/// What a lifecycle frame records about a launched shell.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleKind {
    /// The launcher has prepared the session but not yet started a shell.
    Prepared = 1,
    /// The shell reported itself ready.
    ShellReady = 2,
    /// A command started running in the shell.
    CommandStarted = 3,
    /// A command exited normally; the value carries its exit status.
    CommandExited = 4,
    /// A command was killed by a signal; the value carries the signal number.
    CommandSignal = 5,
    /// The launcher could not start the shell at all.
    StartupFailed = 6,
    /// The shell's reported `$TERM` was not one the runtime recognises.
    InvalidTerm = 7,
}

impl LifecycleKind {
    fn from_byte(byte: u8) -> Result<Self, MalformedTmuxLifecycleError> {
        match byte {
            1 => Ok(Self::Prepared),
            2 => Ok(Self::ShellReady),
            3 => Ok(Self::CommandStarted),
            4 => Ok(Self::CommandExited),
            5 => Ok(Self::CommandSignal),
            6 => Ok(Self::StartupFailed),
            7 => Ok(Self::InvalidTerm),
            _ => Err(MalformedTmuxLifecycleError),
        }
    }

    /// Whether this kind ends the lifecycle: no frame may follow it.
    pub(crate) fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::CommandExited | Self::CommandSignal | Self::StartupFailed | Self::InvalidTerm
        )
    }
}

/// One decoded entry from a lifecycle history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleFrame {
    /// What happened.
    pub kind: LifecycleKind,
    /// The exit status, signal number, or `0` when `kind` carries none.
    pub value: u32,
}

/// The marker kinds a launched shell reports over the marker socket.
///
/// A subset of [`LifecycleKind`]: only the two phases a running shell can
/// report about itself, as opposed to the phases the launcher records for it.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MarkerKind {
    ShellReady = 1,
    CommandStarted = 2,
}

/// The 5-byte encoding of one frame: `writeLifecycle`'s wire layout.
pub(crate) fn encode_lifecycle_frame(kind: LifecycleKind, value: u32) -> [u8; LIFECYCLE_FRAME_BYTES] {
    let mut bytes = [0u8; LIFECYCLE_FRAME_BYTES];
    bytes[0] = kind as u8;
    bytes[1..5].copy_from_slice(&value.to_le_bytes());
    bytes
}

/// Whether one more frame can be appended without exceeding
/// [`super::MAX_LIFECYCLE_BYTES`].
pub(crate) fn lifecycle_append_fits(current_size: usize) -> bool {
    current_size + LIFECYCLE_FRAME_BYTES <= super::MAX_LIFECYCLE_BYTES
}

/// Decodes and validates a whole lifecycle history: `readLifecycle`'s rules.
///
/// The bytes must be a non-empty, exact multiple of
/// [`LIFECYCLE_FRAME_BYTES`], the first frame must be
/// [`LifecycleKind::Prepared`], and every later frame must be a legal
/// successor of the one before it: `ShellReady` after `Prepared`,
/// `CommandStarted` after `ShellReady`, and a terminal frame ending the
/// history. Which terminal frames are legal depends on how far the launch got:
/// only `StartupFailed` and `InvalidTerm` may follow `Prepared`, because a
/// command cannot exit or be signalled in a shell that never became ready.
pub(crate) fn decode_lifecycle_frames(bytes: &[u8]) -> Result<Vec<LifecycleFrame>, MalformedTmuxLifecycleError> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(LIFECYCLE_FRAME_BYTES) {
        return Err(MalformedTmuxLifecycleError);
    }

    let mut frames = Vec::with_capacity(bytes.len() / LIFECYCLE_FRAME_BYTES);
    for chunk in bytes.as_chunks::<LIFECYCLE_FRAME_BYTES>().0 {
        let kind = LifecycleKind::from_byte(chunk[0])?;
        let value_bytes: [u8; 4] = chunk[1..5].try_into().expect("chunk is exactly 5 bytes");
        frames.push(LifecycleFrame {
            kind,
            value: u32::from_le_bytes(value_bytes),
        });
    }

    if frames[0].kind != LifecycleKind::Prepared {
        return Err(MalformedTmuxLifecycleError);
    }

    let last_index = frames.len() - 1;
    let mut previous = LifecycleKind::Prepared;
    for (index, frame) in frames.iter().enumerate().skip(1) {
        let legal = match previous {
            LifecycleKind::Prepared => matches!(
                frame.kind,
                LifecycleKind::ShellReady | LifecycleKind::StartupFailed | LifecycleKind::InvalidTerm
            ),
            LifecycleKind::ShellReady => frame.kind == LifecycleKind::CommandStarted || frame.kind.is_terminal(),
            LifecycleKind::CommandStarted => frame.kind.is_terminal(),
            LifecycleKind::CommandExited
            | LifecycleKind::CommandSignal
            | LifecycleKind::StartupFailed
            | LifecycleKind::InvalidTerm => false,
        };
        if !legal {
            return Err(MalformedTmuxLifecycleError);
        }
        if frame.kind.is_terminal() && index != last_index {
            return Err(MalformedTmuxLifecycleError);
        }
        previous = frame.kind;
    }

    Ok(frames)
}

#[cfg(test)]
mod tests;
