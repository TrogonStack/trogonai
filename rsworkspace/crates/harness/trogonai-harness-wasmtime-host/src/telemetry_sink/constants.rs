//! Admission and record limits for guest telemetry.

use std::time::Duration;

/// Maximum records admitted per sink within one export window, aligned with
/// `otlp_export::BUFFERED_RECORDS`.
pub(super) const DEFAULT_WINDOW_LIMIT: usize = 4096;

/// Export window duration, aligned with `otlp_export::SEND_INTERVAL`.
pub(super) const DEFAULT_WINDOW: Duration = Duration::from_secs(10);

/// Maximum distinct record identities retained for duplicate suppression.
pub(super) const DEFAULT_DEDUPE_CAPACITY: usize = 4096;

/// Upper bound on live sinks tracked concurrently in the host registry.
pub(super) const MAX_TRACKED_SINKS: usize = 1024;

pub(super) const MAX_IDENTIFIER_BYTES: usize = 128;
pub(super) const MAX_SHORT_LABEL_BYTES: usize = 64;
pub(super) const MAX_CONTEXT_PATH_BYTES: usize = 256;
