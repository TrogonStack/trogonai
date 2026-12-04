//! Unix SIGINT suppression guard.

use signal_hook::consts::signal::SIGINT;
use signal_hook::flag;
use signal_hook::low_level;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A restored SIGINT disposition after interactive teardown completes.
pub struct GracefulExitSigintGuard {
    registration: Option<signal_hook::SigId>,
}

impl GracefulExitSigintGuard {
    /// Installs suppression when `enabled` is true.
    ///
    /// Uses a consuming `signal-hook` registration so restoring the guard removes only its own watch.
    #[must_use]
    pub fn install(enabled: bool) -> Self {
        if !enabled {
            return Self { registration: None };
        }

        let sink = Arc::new(AtomicBool::new(false));
        Self {
            registration: flag::register(SIGINT, sink).ok(),
        }
    }
}

impl Drop for GracefulExitSigintGuard {
    /// Restores the previous SIGINT handler.
    fn drop(&mut self) {
        if let Some(id) = self.registration.take() {
            let _ = low_level::unregister(id);
        }
    }
}
