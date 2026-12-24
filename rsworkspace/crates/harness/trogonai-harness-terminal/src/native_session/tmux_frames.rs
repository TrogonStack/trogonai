//! Reading a shell's tmux lifecycle history from the native backend's side.

use crate::tmux_session::{LifecycleFrame, LifecycleKind};

/// The shell's process ID, from the first [`LifecycleKind::ShellReady`] frame
/// in the history, or `None` if the shell never reported itself ready.
pub(crate) fn tmux_shell_pid(frames: &[LifecycleFrame]) -> Option<u32> {
    frames
        .iter()
        .find(|frame| frame.kind == LifecycleKind::ShellReady)
        .map(|frame| frame.value)
}

/// The first frame in `frames` that ends the lifecycle, or `None` if the
/// shell is still running as far as this history shows.
pub(crate) fn tmux_terminal_frame(frames: &[LifecycleFrame]) -> Option<LifecycleFrame> {
    frames.iter().copied().find(|frame| frame.kind.is_terminal())
}

/// How many frames at the start of `frames` describe startup, before the
/// first frame that ends the lifecycle (or all of them, if none does).
pub(crate) fn tmux_startup_frame_count(frames: &[LifecycleFrame]) -> usize {
    frames
        .iter()
        .position(|frame| frame.kind.is_terminal())
        .unwrap_or(frames.len())
}

#[cfg(test)]
mod tests;
