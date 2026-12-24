//! Where records leave the harness.

use std::sync::Mutex;

use crate::record::TelemetryRecord;

/// A destination for finished-operation records.
///
/// Deliberately synchronous and infallible, like a trace sink: the caller is
/// the agent loop, and nothing it could do about a full queue or an unreachable
/// collector would be worth delaying a turn for. An implementation that
/// exports buffers the record and returns; one that cannot keep up drops it.
pub trait TelemetrySink: Send + Sync {
    /// Takes one record.
    fn record(&self, record: TelemetryRecord);
}

/// The sink an application gets until it installs another: every record is dropped.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTelemetry;

impl TelemetrySink for NoTelemetry {
    fn record(&self, _record: TelemetryRecord) {}
}

/// A sink that keeps its records in memory.
///
/// For tests, and for an embedder that would rather read records than install
/// an exporter.
#[derive(Debug, Default)]
pub struct CapturingTelemetrySink {
    records: Mutex<Vec<TelemetryRecord>>,
}

impl CapturingTelemetrySink {
    /// A sink holding nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything recorded so far, oldest first.
    #[must_use]
    pub fn records(&self) -> Vec<TelemetryRecord> {
        self.lock().clone()
    }

    /// Takes everything recorded so far, leaving the sink empty.
    #[must_use]
    pub fn drain(&self) -> Vec<TelemetryRecord> {
        std::mem::take(&mut *self.lock())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<TelemetryRecord>> {
        // A test that panicked while holding the lock has already failed; the
        // records it left are still the best account of what happened.
        self.records.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl TelemetrySink for CapturingTelemetrySink {
    fn record(&self, record: TelemetryRecord) {
        self.lock().push(record);
    }
}
