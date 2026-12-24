/// The JetStream stream that records every registration's events.
pub const KEY_CUSTODY_STREAM: &str = "KEY_CUSTODY_EVENTS";
/// Subject prefix for registration streams.
pub const KEY_CUSTODY_EVENT_SUBJECT_PREFIX: &str = "trogon.key_custody.registration";
/// KV bucket holding the rebuildable admission projection.
pub const KEY_CUSTODY_PROJECTION_BUCKET: &str = "key_custody_projection";
/// KV bucket required by the decider store for snapshots.
pub const KEY_CUSTODY_SNAPSHOT_BUCKET: &str = "key_custody_snapshots";
