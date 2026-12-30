/// Maximum durable events for one channel stream. Writes that would exceed it fail.
/// Ordinary activity dynamically reserves exits, catch-up advances, and one archive/rotate slot.
pub const CHANNEL_HISTORY_LIMIT: std::num::NonZeroU64 = std::num::NonZeroU64::MIN.saturating_add(4095);

/// Separate event budget for one final cursor and exit per reader, plus closure.
/// Creation occupies at least one slot in the original history.
pub const CHANNEL_RECOVERY_LIMIT: std::num::NonZeroU64 =
    CHANNEL_HISTORY_LIMIT.saturating_add(CHANNEL_HISTORY_LIMIT.get());

/// Inclusive upper bound of [`super::ChannelPostCapacity::Low`].
///
/// When this many additional posts (or fewer, but at least one) would still fit under the
/// same dynamic leave/cursor/archive reserve used for post admission, capacity is `Low`.
pub const CHANNEL_POST_CAPACITY_LOW_MAX: u64 = 16;
pub(super) const CREATED: &str = "trogonai.teams.channel.v1.ChannelCreated";
pub(super) const JOINED: &str = "trogonai.teams.channel.v1.MemberJoined";
pub(super) const LEFT: &str = "trogonai.teams.channel.v1.MemberLeft";
pub(super) const ARCHIVED: &str = "trogonai.teams.channel.v1.ChannelArchived";
pub(super) const ROTATED: &str = "trogonai.teams.channel.v1.ChannelRotated";
pub(super) const POSTED: &str = "trogonai.teams.channel.v1.MessagePosted";
pub(super) const CURSOR: &str = "trogonai.teams.channel.v1.ReaderCursorAdvanced";
pub(super) const RECOVERY_ARCHIVED: &str = "trogonai.teams.channel.v1.recovery.ChannelArchived";
pub(super) const RECOVERY_ROTATED: &str = "trogonai.teams.channel.v1.recovery.ChannelRotated";
pub(super) const RECOVERY_LEFT: &str = "trogonai.teams.channel.v1.recovery.MemberLeft";
pub(super) const RECOVERY_CURSOR: &str = "trogonai.teams.channel.v1.recovery.ReaderCursorAdvanced";
