use std::time::Duration;

/// Every import the `otlp-exporter` world declares.
pub(super) const EXPORTER_IMPORTS: &[&str] = &[
    "wasi:clocks/types@0.3.0",
    "wasi:clocks/monotonic-clock@0.3.0",
    "wasi:clocks/system-clock@0.3.0",
    "wasi:random/random@0.3.0",
    "wasi:http/types@0.3.0",
    "wasi:http/client@0.3.0",
    "trogonstack:trogonai-telemetry/types@0.1.0",
];

/// The one interface the world exports.
pub(super) const EXPORTER_EXPORT: &str = "trogonstack:trogonai-telemetry/exporter@0.1.0";

/// Time a call is allowed beyond the export timeout the guest enforces on
/// itself, so the guest's own `timed-out` is what a slow collector produces
/// rather than a trap.
pub(super) const SLACK: Duration = Duration::from_secs(5);

/// How often the engine's epoch advances, and so how promptly a deadline
/// stops a guest that is computing rather than waiting.
pub(super) const TICK: Duration = Duration::from_millis(10);

/// Memory the instance may hold: a batch, its encoding and the counts.
pub(super) const MEMORY_BYTES: usize = 64 * 1024 * 1024;

/// How many records wait for the next send before more are dropped.
pub const BUFFERED_RECORDS: usize = 4096;

/// How many buffered records send at once, without waiting for the interval.
pub(super) const BATCH_RECORDS: usize = 512;

/// How often buffered records and the metrics are sent.
pub const SEND_INTERVAL: Duration = Duration::from_secs(10);

/// The diagnostic trace scope export events are written under.
pub(super) const TRACE_SCOPE: &str = "telemetry";
