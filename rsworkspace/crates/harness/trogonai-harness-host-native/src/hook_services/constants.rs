use std::time::Duration;

/// Every import a hosted hook may declare.
pub(super) const IMPORTS: &[&str] = &[
    "trogonstack:trogonai-hook/types@0.3.0",
    "trogonstack:trogonai-hook/multiplexer@0.3.0",
];

/// How many distinct events the hook world defines, and so the most a
/// registration may advertise.
pub(super) const HOOK_EVENTS: usize = trogonai_harness_contracts::hook::HookKind::ALL.len();

/// How often the engine's epoch advances, and so how promptly a deadline
/// stops a guest that is computing rather than waiting.
pub(super) const TICK: Duration = Duration::from_millis(10);

/// Memory the instance may hold.
pub(super) const MEMORY_BYTES: usize = 64 * 1024 * 1024;

/// How long instantiating and one event may run. Long enough for a session
/// start's four bounded sends; short enough that a stuck component is a
/// pause, not a hang.
pub(super) const EVENT_DEADLINE: Duration = Duration::from_secs(2);

/// How long shutting down may take before the thread is left to finish alone.
pub(super) const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
