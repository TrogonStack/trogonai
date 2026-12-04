#[cfg(test)]
mod tests;

use std::num::NonZeroU64;

/// The largest file a downloader fetches (`CHANNEL_MEDIA_MAX_BYTES`). A file
/// over it is recorded as failed without being fetched. Each platform picks
/// its own default, the most it serves to a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxBytes(NonZeroU64);

impl MaxBytes {
    pub const fn new(bytes: NonZeroU64) -> Self {
        Self(bytes)
    }

    /// `mib` mebibytes, for a platform's default. Zero, which no platform
    /// means, is the smallest limit there is, one byte.
    pub const fn mebibytes(mib: u64) -> Self {
        match NonZeroU64::new(mib.saturating_mul(1024 * 1024)) {
            Some(bytes) => Self(bytes),
            None => Self(NonZeroU64::MIN),
        }
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

impl std::str::FromStr for MaxBytes {
    type Err = std::num::ParseIntError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        raw.parse().map(Self)
    }
}
