use super::ChannelStreamId;

/// Separate stream key for recovery events on a frozen legacy channel history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRecoveryId {
    channel: ChannelStreamId,
    key: String,
}

impl ChannelRecoveryId {
    /// Builds the recovery stream id for an existing channel stream.
    pub fn new(channel: ChannelStreamId) -> Self {
        let key = format!("channel-recovery:{}", channel.as_ref());
        Self { channel, key }
    }

    /// Original channel stream this recovery history extends.
    pub fn channel(&self) -> &ChannelStreamId {
        &self.channel
    }
}

impl AsRef<str> for ChannelRecoveryId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for ChannelRecoveryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}
