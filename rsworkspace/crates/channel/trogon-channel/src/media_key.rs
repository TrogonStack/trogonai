#[cfg(test)]
mod tests;

use crate::endpoint::{ChannelAccount, ChannelAccountError, Endpoint, EndpointError};
use crate::event::PlatformRef;

/// Where one attachment's outcome is recorded in `channel_media_{prefix}`, and
/// its bytes stored: `{channel}.{account}.{platform_ref}` (ADR#0044). The
/// account belongs in the key because a handle is issued per bot and means
/// nothing to any other; the peer is left out because the same file reaches the
/// same account under one handle whichever chat it arrived in.
///
/// It is also what an agent is given to open the file with, so it parses back:
/// every part is a token, and a token holds no `.`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaKey {
    account: ChannelAccount,
    handle: PlatformRef,
}

/// Why a string is not a media key.
#[derive(Debug, thiserror::Error)]
pub enum MediaKeyError {
    #[error("a media key has three parts, `channel.account.handle`")]
    Shape,
    #[error(transparent)]
    Account(#[from] ChannelAccountError),
    #[error("a media key's handle is not a token")]
    Handle(#[from] EndpointError),
}

impl MediaKey {
    pub fn new(account: ChannelAccount, handle: PlatformRef) -> Self {
        Self { account, handle }
    }

    /// The key of `handle` as it arrived on `endpoint`.
    pub fn of(endpoint: &Endpoint, handle: &PlatformRef) -> Self {
        Self::new(endpoint.channel_account(), handle.clone())
    }

    pub fn parse(raw: &str) -> Result<Self, MediaKeyError> {
        let (account, handle) = raw.rsplit_once('.').ok_or(MediaKeyError::Shape)?;
        Ok(Self::new(account.parse()?, PlatformRef::new(handle)?))
    }

    /// The bot account that received the file, and the only one that may open
    /// it.
    pub fn account(&self) -> &ChannelAccount {
        &self.account
    }
}

impl std::fmt::Display for MediaKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.account, self.handle)
    }
}

/// Written as the string an agent is handed, which [`MediaKey::parse`] reads.
impl serde::Serialize for MediaKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
