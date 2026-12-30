//! team-channel CLI configuration values.

pub(super) const DIRECTORY_LIMIT: usize = 4096;
pub(super) const PAGE_SIZE: u32 = 128;
/// Inclusive logical ceiling for recovery revisions on a frozen legacy channel.
pub(super) const RECOVERY_REVISION_MAX: u64 =
    trogon_team::CHANNEL_HISTORY_LIMIT.get() + trogon_team::CHANNEL_RECOVERY_LIMIT.get();
