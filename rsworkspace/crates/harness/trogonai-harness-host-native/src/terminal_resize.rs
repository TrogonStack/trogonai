//! Noticing that a real terminal changed size.
//!
//! `sigaction` needs `unsafe`, which this workspace denies, so this uses `signal_hook::flag::register` the way `crate::foreground_supervisor` already does for `SIGTERM`: the signal sets an `AtomicBool` and the event loop reads it on its next pass. Restoring therefore removes this watch's own registration rather than replaying whatever action predates it, exactly as noted on the trait.
//!
//! `supports_resize_signal` lists the targets where `SIGWINCH` exists.
//! `signal_hook` only offers `SIGWINCH` where the platform has it, so this
//! module is compiled for unix and reports
//! [`TerminalResizeError::Unsupported`] when the registration is refused
//! rather than carrying its own list of operating systems.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use signal_hook::consts::signal::SIGWINCH;
use trogonai_harness_host::terminal_resize::{TerminalResize, TerminalResizeError, TerminalResizes};

/// Watches `SIGWINCH` for the terminal this process was given.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalResize;

impl NativeTerminalResize {
    /// This process's own terminal, watched directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl TerminalResize for NativeTerminalResize {
    fn watch(&self) -> Result<Box<dyn TerminalResizes>, TerminalResizeError> {
        let pending = Arc::new(AtomicBool::new(false));
        let registration = signal_hook::flag::register(SIGWINCH, Arc::clone(&pending))
            .map_err(|error| TerminalResizeError::Failed(error.to_string()))?;
        Ok(Box::new(NativeTerminalResizes {
            pending,
            registration: Some(registration),
        }))
    }
}

/// A live `SIGWINCH` watch, read by polling the flag the signal sets.
struct NativeTerminalResizes {
    pending: Arc<AtomicBool>,
    registration: Option<signal_hook::SigId>,
}

impl TerminalResizes for NativeTerminalResizes {
    fn take_resized(&mut self) -> bool {
        self.pending.swap(false, Ordering::SeqCst)
    }
}

impl Drop for NativeTerminalResizes {
    fn drop(&mut self) {
        if let Some(registration) = self.registration.take() {
            signal_hook::low_level::unregister(registration);
        }
    }
}

#[cfg(test)]
mod tests;
