use std::time::Duration;

/// How often the engine's epoch advances, and so how promptly a deadline or a
/// cancellation stops a guest that is computing rather than waiting.
pub(super) const TICK: Duration = Duration::from_millis(10);

/// Memory one instance may hold: digests and check tails, with room to spare.
pub(super) const MEMORY_BYTES: usize = 128 * 1024 * 1024;

/// What a call is allowed beyond the time its checks may take, for digesting
/// protected files and starting each check.
pub(super) const SLACK: Duration = Duration::from_secs(60);

/// The workspace id the guest is told; the host maps it to the root.
pub(super) const WORKSPACE_ID: &str = "w0";
