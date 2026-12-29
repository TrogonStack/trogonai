//! Limits and defaults for the core component.

pub(crate) const DEFAULT_MODEL: &str = "moonshotai/kimi-k3";
pub(crate) const COMPONENT_CONFIG_ID: &str = "core";
pub(crate) const MAX_STORED_HISTORY_TURNS: usize = 100_000;
pub(crate) const MAX_SESSION_BYTES: usize = 16 * 1024 * 1024;
/// How many raw image bytes one session's envelope will carry in total,
/// across every turn that still names an image. Half of `MAX_SESSION_BYTES`
/// leaves room for the state text itself and for base64's ~4/3 expansion of
/// whatever images fit, so the envelope as a whole still clears the
/// `MAX_SESSION_BYTES` guard rather than failing the commit outright.
pub(crate) const MAX_SESSION_IMAGE_BYTES: usize = 8 * 1024 * 1024;

#[cfg(feature = "embed")]
pub(crate) const MAX_EVENTS: usize = 65_536;
#[cfg(feature = "embed")]
pub(crate) const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "embed")]
pub(crate) const MAX_SUBSCRIPTIONS: usize = 32;

/// Largest raw byte count one embedded image is trusted with, whether it
/// arrives as a host-owned artifact or as bounded inline bytes. Mirrors the
/// order of `trogonai_harness_images::image_data::MAX_ENCODED_IMAGE_BYTES`'s encoded bound
/// without reusing it directly: these are raw bytes, never base64 text.
#[cfg(feature = "embed")]
pub(crate) const MAX_EMBEDDED_IMAGE_BYTES: usize = 5 * 1024 * 1024;

pub(crate) const NOTICE_LIMIT: usize = 16;

/// How many provider events the stream bridge queues before the host stream waits for the reader.
pub(crate) const EVENT_BACKLOG: usize = 1024;

#[cfg(feature = "durable-worker")]
/// How many times the host is asked about a claim while its store cannot decide. Each ask
/// may wait out the store's own lock timeout, so a few of them are already seconds.
pub(crate) const UNDECIDED_ATTEMPTS: usize = 3;

#[cfg(feature = "durable-worker")]
/// The pause before asking again when the host's store could not decide. A closing store
/// stays undecided until its session is gone, so asking at once would spin.
pub(crate) const UNDECIDED_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

pub(crate) const DEFAULT_WINDOW_LIMIT: usize = 4096;
pub(crate) const DEFAULT_WINDOW_NANOS: u64 = 10_000_000_000;
pub(crate) const DEFAULT_DEDUPE_CAPACITY: usize = 4096;
pub(crate) const MAX_IDENTIFIER_BYTES: usize = 128;
pub(crate) const MAX_SHORT_LABEL_BYTES: usize = 64;
pub(crate) const MAX_CONTEXT_PATH_BYTES: usize = 256;
