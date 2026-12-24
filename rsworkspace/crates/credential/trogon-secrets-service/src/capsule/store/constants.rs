use crate::capsule::CAPSULE_MAX_LIFETIME;
use std::time::Duration;

/// The operator-managed bucket that holds sealed capsules. It is never
/// created by the service: an operator must provision it with the durability
/// and history rules [`JetStreamCapsuleStore::open`] checks.
pub const CAPSULE_BUCKET: &str = "SECRETS_TRANSACTION_CAPSULES";

/// The shortest bucket `max_age` accepted for capsules. It is the ten-minute
/// capsule lifetime plus one minute of clock/cleanup slack, so the bucket
/// cannot expire a capsule before its own exact expiry.
pub const CAPSULE_BUCKET_MIN_MAX_AGE: Duration = CAPSULE_MAX_LIFETIME.saturating_add(Duration::from_secs(60));
