#[cfg(test)]
mod tests;

use std::num::NonZeroU64;

/// The largest file the downloader fetches (`CHANNEL_MEDIA_MAX_BYTES`). A file
/// over it is recorded as failed without being fetched. By default the most
/// the Bot API serves to a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxBytes(NonZeroU64);

impl MaxBytes {
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

impl Default for MaxBytes {
    fn default() -> Self {
        Self(NonZeroU64::new(20 * 1024 * 1024).unwrap_or(NonZeroU64::MIN))
    }
}

impl std::str::FromStr for MaxBytes {
    type Err = std::num::ParseIntError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        raw.parse().map(Self)
    }
}
