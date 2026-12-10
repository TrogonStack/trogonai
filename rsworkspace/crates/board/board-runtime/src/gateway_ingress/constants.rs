use std::time::Duration;

use uuid::Uuid;

pub(super) const COMMAND_NAMESPACE: Uuid = Uuid::from_u128(0x8c54b3bc_7f5f_4d5d_9a3c_7f636f6d6d61);
pub(super) const POISON_NAMESPACE: Uuid = Uuid::from_u128(0x9d5a2f1e_6c21_4f5a_bf41_706f69736f6e);
pub(super) const REPLAY_NAMESPACE: Uuid = Uuid::from_u128(0x3e7b6c42_91d4_4a8e_b5f3_7265706c6179);
pub(super) const MIN_POISON_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
/// How often each binding prunes poison records whose retention elapsed.
pub(super) const POISON_SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The longest provider file name an imported attachment keeps.
pub(super) const MAX_PROVIDER_FILE_NAME: usize = 1000;
/// The longest provider URL an imported attachment keeps as a location hint.
pub(super) const MAX_PROVIDER_FILE_URL: usize = 4000;
/// The media type of a provider file whose source event names none.
pub(super) const PROVIDER_FILE_MEDIA_TYPE: &str = "application/octet-stream";
/// The name of a provider file whose source event names none.
pub(super) const PROVIDER_FILE_NAME: &str = "file";
