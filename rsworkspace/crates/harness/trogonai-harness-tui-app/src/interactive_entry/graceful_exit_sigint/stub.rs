//! No-op SIGINT guard for platforms without Unix signals.

/// A no-op guard on targets without Unix signal delivery.
pub struct GracefulExitSigintGuard;

impl GracefulExitSigintGuard {
    /// Returns a guard that installs nothing.
    #[must_use]
    pub fn install(_enabled: bool) -> Self {
        Self
    }
}
