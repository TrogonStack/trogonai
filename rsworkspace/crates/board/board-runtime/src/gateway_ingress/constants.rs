use std::time::Duration;

use uuid::Uuid;

pub(super) const COMMAND_NAMESPACE: Uuid = Uuid::from_u128(0x8c54b3bc_7f5f_4d5d_9a3c_7f636f6d6d61);
pub(super) const BINDING_NAMESPACE: Uuid = Uuid::from_u128(0xb10e0a1c_2b61_4f2c_a8b4_626f61726431);
pub(super) const POISON_NAMESPACE: Uuid = Uuid::from_u128(0x9d5a2f1e_6c21_4f5a_bf41_706f69736f6e);
pub(super) const REPLAY_NAMESPACE: Uuid = Uuid::from_u128(0x3e7b6c42_91d4_4a8e_b5f3_7265706c6179);
pub(super) const MIN_POISON_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
/// How often each binding prunes poison records whose retention elapsed.
pub(super) const POISON_SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
