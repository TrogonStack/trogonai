//! Making a sound out loud.

use std::path::Path;

use async_trait::async_trait;

/// Why a sound was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SoundError {
    /// This host cannot play audio at all.
    #[error("this host cannot play audio")]
    Unsupported,
    /// A player is there and did not start.
    #[error("the audio player did not start")]
    Failed,
}

/// Plays an audio file.
///
/// Both halves of that are one job here: a caller asks for a sound and gets on with the turn,
/// and whoever implements this owns the child until it is gone. A player that made the caller
/// wait would hold a turn open for as long as the chime lasts.
#[async_trait]
pub trait SoundPlayer: Send + Sync {
    /// Whether this host can play audio at all.
    ///
    /// Asked before a sound is prepared rather than after, because preparing one writes a file,
    /// and a host with no player would leave that file behind for nothing.
    fn available(&self) -> bool;

    /// Starts playing the audio file at `path`.
    ///
    /// Returns once the sound has been handed over, not once it has finished.
    ///
    /// # Errors
    ///
    /// Returns [`SoundError`] when there is no player, or when there is one and
    /// it would not start.
    async fn play(&self, path: &Path) -> Result<(), SoundError>;
}

/// A player for hosts that cannot make a sound.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSoundPlayer;

#[async_trait]
impl SoundPlayer for NoSoundPlayer {
    fn available(&self) -> bool {
        false
    }

    async fn play(&self, _path: &Path) -> Result<(), SoundError> {
        Err(SoundError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_without_a_player_says_so_rather_than_reporting_a_failure() {
        assert!(!NoSoundPlayer.available());
        assert_eq!(
            futures_executor::block_on(NoSoundPlayer.play(Path::new("/tmp/trogonai-success.m4a"))),
            Err(SoundError::Unsupported),
            "nothing was tried, so nothing failed"
        );
    }
}
