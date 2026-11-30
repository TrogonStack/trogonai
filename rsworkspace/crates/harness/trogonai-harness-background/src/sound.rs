//! Making the sound that says the runtime wants somebody.
//!
//! Every way this can fail lands on the same fallback, which is one terminal
//! bell. That is deliberate. A person who asked to be told when a turn ends
//! wants to be told, and a host with no audio, a temporary directory that
//! refuses writes, and a player that will not start are all the same event from
//! where they sit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use trogonai_harness_host::entropy::Entropy;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_host::sound::SoundPlayer;

use crate::notification::Cue;

use crate::constants::{DEFAULT_TEMP_DIR, TEMP_DIR_VARIABLE};

/// The bytes of one cue, as they ship inside trogonai.
///
/// The chimes are derived from cuelume's MIT-licensed recipes by Daniel Belyi,
/// rendered at 48kHz and encoded as AAC. `click` has no recipe to re-render
/// from, so it stays the original IMA4 CAF, which is why it is the one cue
/// whose name does not end in `.m4a`. The cuelume copyright and license
/// notice is kept in `assets/LICENSE-cuelume`.
#[must_use]
pub const fn chime(cue: Cue) -> &'static [u8] {
    match cue {
        Cue::Success => include_bytes!("../assets/success.m4a"),
        Cue::Error => include_bytes!("../assets/error.m4a"),
        Cue::Bloom => include_bytes!("../assets/bloom.m4a"),
        Cue::Press => include_bytes!("../assets/press.m4a"),
        Cue::Click => include_bytes!("../assets/click.caf"),
        Cue::Release => include_bytes!("../assets/release.m4a"),
        Cue::Toggle => include_bytes!("../assets/toggle.m4a"),
    }
}

/// What a cue is called once it has been written out.
///
/// Every cue the runtime writes is named for the runtime, so a temporary directory shared with
/// the rest of the machine says which files are ours.
#[must_use]
pub const fn materialized_name(cue: Cue) -> &'static str {
    match cue {
        Cue::Success => "trogonai-success.m4a",
        Cue::Error => "trogonai-error.m4a",
        Cue::Bloom => "trogonai-bloom.m4a",
        Cue::Press => "trogonai-press.m4a",
        Cue::Click => "trogonai-click.caf",
        Cue::Release => "trogonai-release.m4a",
        Cue::Toggle => "trogonai-toggle.m4a",
    }
}

/// The terminal bell, or whatever else stands in for a sound the runtime cannot make.
///
/// It is the same seam here, and it stays outside the host: ringing the bell is writing a byte
/// to whatever the runtime is being shown in, which the surface owns and the platform does not.
pub trait Bell: Send + Sync {
    /// Rings once.
    fn ring(&self);
}

/// Everything making a sound needs from outside trogonai.
///
/// They travel together here because a player given some of them and not others cannot do
/// anything except ring the bell.
pub struct Surroundings<'a> {
    /// Where the bell rings when no chime can be played.
    pub bell: &'a dyn Bell,
    /// Where a chime is written and read back.
    pub files: &'a dyn FileSystem,
    /// Where the temporary directory is named.
    pub environment: &'a dyn Environment,
    /// Where the name of a half-written chime comes from.
    pub entropy: &'a dyn Entropy,
    /// Whatever actually makes the sound.
    pub player: &'a dyn SoundPlayer,
}

/// Plays one cue, and remembers where it put the last one.
///
/// Here the cache belongs to the player, which is what `&mut self` already serialises.
pub struct Player<'a> {
    surroundings: Surroundings<'a>,
    materialized: HashMap<Cue, PathBuf>,
}

impl<'a> Player<'a> {
    /// A player that has written nothing out yet.
    #[must_use]
    pub fn new(surroundings: Surroundings<'a>) -> Self {
        Self {
            surroundings,
            materialized: HashMap::new(),
        }
    }

    /// Whether notification sounds are worth having on by default.
    ///
    /// Here the host answers it, which is the same question asked of the thing that would have
    /// to do the work.
    #[must_use]
    pub fn sounds_are_worth_defaulting_on(&self) -> bool {
        self.surroundings.player.available()
    }

    /// Makes the sound for `cue`, or rings the bell instead.
    pub async fn play(&mut self, cue: Cue) {
        if !self.surroundings.player.available() {
            self.surroundings.bell.ring();
            return;
        }
        let Some(path) = self.sound_path(cue).await else {
            self.surroundings.bell.ring();
            return;
        };
        if self.surroundings.player.play(&path).await.is_err() {
            self.surroundings.bell.ring();
        }
    }

    /// Rings the terminal bell and also plays the configured chime when available.
    ///
    /// Attention always rings first so terminal multiplexers can mark the pane.
    /// Failures do not ring again because the notification was already emitted.
    pub async fn play_attention(&mut self, cue: Cue) {
        self.surroundings.bell.ring();
        if !self.surroundings.player.available() {
            return;
        }
        let Some(path) = self.sound_path(cue).await else {
            return;
        };
        let _ = self.surroundings.player.play(&path).await;
    }

    /// Where the chime for `cue` is, writing it out if it is not there yet.
    async fn sound_path(&mut self, cue: Cue) -> Option<PathBuf> {
        if let Some(path) = self.materialized.get(&cue) {
            return Some(path.clone());
        }

        let path = self.cue_path(cue);
        let bytes = chime(cue);
        if !self.cue_file_matches(&path, bytes).await {
            self.write_cue_file(&path, bytes).await.ok()?;
        }
        self.materialized.insert(cue, path.clone());
        Some(path)
    }

    /// Where the chime for `cue` belongs.
    fn cue_path(&self, cue: Cue) -> PathBuf {
        let directory = self
            .surroundings
            .environment
            .var(TEMP_DIR_VARIABLE)
            .unwrap_or_else(|| DEFAULT_TEMP_DIR.to_owned());
        let separator = if directory.ends_with('/') { "" } else { "/" };
        PathBuf::from(format!("{directory}{separator}{}", materialized_name(cue)))
    }

    /// Whether what is already at `path` is exactly the chime.
    ///
    /// The length is checked before the bytes and the bytes are checked anyway.
    /// A chime truncated by a full disk is the same length as nothing and a
    /// different length from itself, but a chime a previous runtime wrote at a
    /// different encoding can be the same length and a different sound, and
    /// playing that is worse than writing the file again.
    ///
    /// A name that is a symbolic link is not the chime whatever it points at,
    /// because reading through it would report on a file the runtime does not own and
    /// then hand its path to a player.
    async fn cue_file_matches(&self, path: &Path, expected: &[u8]) -> bool {
        let files = self.surroundings.files;
        if files.read_link(path).await.unwrap_or(None).is_some() {
            return false;
        }
        let Ok(metadata) = files.metadata(path).await else {
            return false;
        };
        if !metadata.is_file || metadata.len != expected.len() as u64 {
            return false;
        }
        files
            .read_prefix(path, expected.len())
            .await
            .is_ok_and(|found| found == expected)
    }

    /// Puts the chime at `path`, all of it or none of it.
    ///
    /// The bytes go to a name nothing else holds and are then renamed over the
    /// one they belong at, which is what makes this safe to run while another
    /// The runtime is playing the same cue, and what stops it writing through a symbolic
    /// link somebody left in the temporary directory: renaming replaces the
    /// name, so the link goes and whatever it pointed at does not.
    async fn write_cue_file(&self, path: &Path, bytes: &[u8]) -> Result<(), trogonai_harness_host::FsError> {
        let staging = self.staging_path(path);
        let files = self.surroundings.files;
        files.write(&staging, bytes).await?;
        if let Err(failure) = files.rename(&staging, path).await {
            let _ = files.remove(&staging).await;
            return Err(failure);
        }
        Ok(())
    }

    /// A name beside `path` that nothing else is using.
    fn staging_path(&self, path: &Path) -> PathBuf {
        let mut suffix = [0_u8; 8];
        self.surroundings.entropy.fill(&mut suffix);
        let mut name = path.as_os_str().to_string_lossy().into_owned();
        name.push('.');
        name.push_str(&trogonai_harness_types::hex::encode(&suffix));
        PathBuf::from(name)
    }
}

#[cfg(test)]
mod tests;
