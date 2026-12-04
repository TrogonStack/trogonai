//! Suppresses SIGINT while interactive shutdown persists session state.

#[cfg(unix)]
mod unix;

#[cfg(unix)]
pub use unix::GracefulExitSigintGuard;

#[cfg(not(unix))]
mod stub;

#[cfg(not(unix))]
pub use stub::GracefulExitSigintGuard;
