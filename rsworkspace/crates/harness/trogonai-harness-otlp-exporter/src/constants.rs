//! The fixed values the exporter is built around.

use std::time::Duration;

/// The schema the names follow: the registry's own, as its manifest says.
pub const SCHEMA_URL: &str = "https://github.com/TrogonStack/trogonai/schemas/0.1.0";

/// The instrumentation scope every span and metric is reported under.
pub const SCOPE_NAME: &str = "trogonai-harness";

/// The most spans one request carries, well under the collector's body limit.
pub const SPANS_PER_REQUEST: usize = 512;

/// The most events one logs request carries, for the same reason.
pub const EVENTS_PER_REQUEST: usize = 512;

/// `SeverityNumber.SEVERITY_NUMBER_INFO`, the severity of every event.
pub const SEVERITY_INFO: u64 = 9;

/// The most turns kept open at once. A process that opens more without
/// finishing them has lost track of them; the oldest are closed first.
pub const OPEN_TURNS: usize = 256;

/// Wire type of a varint field.
pub(crate) const VARINT: u32 = 0;
/// Wire type of a 64-bit field.
pub(crate) const FIXED64: u32 = 1;
/// Wire type of a length-delimited field.
pub(crate) const LEN: u32 = 2;
/// Wire type of a 32-bit field.
pub(crate) const FIXED32: u32 = 5;

/// The first backoff, doubled on each retry.
pub(crate) const BASE: Duration = Duration::from_millis(500);

/// The longest backoff.
pub(crate) const CAP: Duration = Duration::from_secs(8);

/// The most of a response body read: enough for any partial-success message.
#[cfg(target_arch = "wasm32")]
pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024;
