use crate::session::usage::MAX_SNAPSHOT_BYTES;

pub(super) const TRACE_SCOPE: &str = "session";

/// What the sidecar is called inside a session's directory.
pub const SIDECAR_FILE: &str = "usage-v2.json";

/// The most a sidecar may weigh.
///
/// The snapshot's own ceiling plus room for the envelope around it, so a
/// snapshot that is exactly as large as it may be still fits in a sidecar.
pub const MAX_SIDECAR_BYTES: usize = MAX_SNAPSHOT_BYTES + 512;
