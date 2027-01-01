use buffa::MessageName as _;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

/// The event type persisted for every tenant default-key stream event.
pub const DEFAULT_KEY_EVENT_TYPE: &str = pb::DefaultKeyEvent::FULL_NAME;
/// The JetStream stream that records every tenant default-key stream.
pub const KEY_CUSTODY_DEFAULT_KEY_STREAM: &str = "KEY_CUSTODY_DEFAULT_KEY_EVENTS";
/// Subject prefix for tenant default-key streams.
pub const KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX: &str = "trogon.key_custody.default_key";
/// KV bucket required by the default-key decider store for snapshots.
pub const KEY_CUSTODY_DEFAULT_KEY_SNAPSHOT_BUCKET: &str = "key_custody_default_key_snapshots";

pub(super) const DEFAULT_KEY_STREAM_ID_PREFIX: &str = "default-key:v1:";
