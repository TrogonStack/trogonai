use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::sound::SoundError;

use super::*;

#[derive(Default)]
struct CountingBell(Mutex<usize>);

impl CountingBell {
    fn count(&self) -> usize {
        *self.0.lock().expect("a bell that is not poisoned")
    }
}

impl Bell for CountingBell {
    fn ring(&self) {
        *self.0.lock().expect("a bell that is not poisoned") += 1;
    }
}

#[derive(Default)]
struct RecordingPlayer {
    available: bool,
    refuses: bool,
    played: Mutex<Vec<PathBuf>>,
}

impl RecordingPlayer {
    fn working() -> Self {
        Self {
            available: true,
            ..Self::default()
        }
    }

    fn refusing() -> Self {
        Self {
            available: true,
            refuses: true,
            ..Self::default()
        }
    }

    fn played(&self) -> Vec<PathBuf> {
        self.played.lock().expect("a player that is not poisoned").clone()
    }
}

#[async_trait]
impl SoundPlayer for RecordingPlayer {
    fn available(&self) -> bool {
        self.available
    }

    async fn play(&self, path: &Path) -> Result<(), SoundError> {
        self.played
            .lock()
            .expect("a player that is not poisoned")
            .push(path.to_path_buf());
        if self.refuses {
            return Err(SoundError::Failed);
        }
        Ok(())
    }
}

struct FixedEntropy;

impl Entropy for FixedEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(0xab);
    }
}

/// Where a chime lands on its way in, given [`FixedEntropy`].
const STAGED_SUCCESS: &str = "/tmp/trogonai-test/trogonai-success.m4a.abababababababab";

fn temporary() -> MapEnvironment {
    MapEnvironment::new().with(TEMP_DIR_VARIABLE, "/tmp/trogonai-test")
}

fn surroundings<'a>(
    bell: &'a CountingBell,
    files: &'a MemoryFileSystem,
    environment: &'a MapEnvironment,
    player: &'a RecordingPlayer,
) -> Surroundings<'a> {
    Surroundings {
        bell,
        files,
        environment,
        entropy: &FixedEntropy,
        player,
    }
}

#[test]
fn a_cue_is_written_out_once_and_then_played_from_where_it_was_put() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new().with_directory("/tmp/trogonai-test");
    let environment = temporary();
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Error));
    block_on(sounds.play(Cue::Error));

    assert_eq!(
        player.played(),
        vec![
            PathBuf::from("/tmp/trogonai-test/trogonai-error.m4a"),
            PathBuf::from("/tmp/trogonai-test/trogonai-error.m4a"),
        ]
    );
    assert_eq!(bell.count(), 0);
    assert_eq!(
        block_on(files.read(Path::new("/tmp/trogonai-test/trogonai-error.m4a"))).expect("a written chime"),
        chime(Cue::Error)
    );
}

#[test]
fn a_host_that_cannot_play_audio_rings_the_bell_and_writes_nothing() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new();
    let environment = temporary();
    let player = RecordingPlayer::default();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Success));

    assert_eq!(bell.count(), 1);
    assert!(player.played().is_empty());
    assert!(files.paths().is_empty(), "nothing was worth writing out");
}

#[test]
fn attention_rings_once_and_also_plays_the_chime_when_available() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new().with_directory("/tmp/trogonai-test");
    let environment = temporary();
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play_attention(Cue::Success));

    assert_eq!(bell.count(), 1);
    assert_eq!(player.played().len(), 1);
}

#[test]
fn unavailable_attention_audio_does_not_ring_twice() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new();
    let environment = temporary();
    let player = RecordingPlayer::default();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play_attention(Cue::Success));

    assert_eq!(bell.count(), 1);
    assert!(player.played().is_empty());
}

#[test]
fn a_chime_that_cannot_be_written_rings_the_bell_instead() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new().with_refused(STAGED_SUCCESS);
    let environment = temporary();
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Success));

    assert_eq!(bell.count(), 1);
    assert!(player.played().is_empty());
}

#[test]
fn a_player_that_will_not_start_rings_the_bell_instead() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new().with_directory("/tmp/trogonai-test");
    let environment = temporary();
    let player = RecordingPlayer::refusing();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Success));

    assert_eq!(bell.count(), 1);
    assert_eq!(player.played().len(), 1, "it was tried before it was given up on");
}

#[test]
fn a_chime_already_written_out_is_not_written_again() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new().with_bytes("/tmp/trogonai-test/trogonai-click.caf", chime(Cue::Click).to_vec());
    let environment = temporary();
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Click));

    assert_eq!(
        files.paths(),
        vec![PathBuf::from("/tmp/trogonai-test/trogonai-click.caf")],
        "no staging file was ever needed"
    );
}

#[test]
fn a_cached_chime_is_matched_on_its_bytes_and_not_only_on_its_length() {
    let bell = CountingBell::default();
    let mut wrong = chime(Cue::Toggle).to_vec();
    wrong[0] ^= 0xff;
    let files = MemoryFileSystem::new().with_bytes("/tmp/trogonai-test/trogonai-toggle.m4a", wrong);
    let environment = temporary();
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Toggle));

    assert_eq!(
        block_on(files.read(Path::new("/tmp/trogonai-test/trogonai-toggle.m4a"))).expect("a written chime"),
        chime(Cue::Toggle),
        "the same length was not enough to reuse it"
    );
}

#[test]
fn writing_a_chime_over_a_link_leaves_what_the_link_pointed_at_alone() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new()
        .with_bytes("/tmp/trogonai-test/victim", b"original".to_vec())
        .with_link("/tmp/trogonai-test/trogonai-bloom.m4a", "/tmp/trogonai-test/victim");
    let environment = temporary();
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Bloom));

    assert_eq!(
        block_on(files.read(Path::new("/tmp/trogonai-test/victim"))).expect("the file behind a link"),
        b"original",
        "the chime went to the name, not through it"
    );
}

#[test]
fn a_missing_temporary_directory_variable_falls_back_to_the_usual_one() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new().with_directory("/tmp");
    let environment = MapEnvironment::new();
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Press));

    assert_eq!(player.played(), vec![PathBuf::from("/tmp/trogonai-press.m4a")]);
}

#[test]
fn a_temporary_directory_that_already_ends_in_a_separator_does_not_get_a_second_one() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new().with_directory("/var/tmp");
    let environment = MapEnvironment::new().with(TEMP_DIR_VARIABLE, "/var/tmp/");
    let player = RecordingPlayer::working();

    let mut sounds = Player::new(surroundings(&bell, &files, &environment, &player));
    block_on(sounds.play(Cue::Release));

    assert_eq!(player.played(), vec![PathBuf::from("/var/tmp/trogonai-release.m4a")]);
}

#[test]
fn every_cue_ships_with_its_own_sound() {
    let cues = [
        Cue::Success,
        Cue::Error,
        Cue::Bloom,
        Cue::Press,
        Cue::Click,
        Cue::Release,
        Cue::Toggle,
    ];

    for cue in cues {
        assert!(!chime(cue).is_empty(), "{} has no sound", cue.label());
        for other in cues {
            if cue != other {
                assert_ne!(chime(cue), chime(other));
                assert_ne!(materialized_name(cue), materialized_name(other));
            }
        }
    }
}

#[test]
fn whether_sounds_default_on_is_the_hosts_answer() {
    let bell = CountingBell::default();
    let files = MemoryFileSystem::new();
    let environment = temporary();
    let silent = RecordingPlayer::default();
    let audible = RecordingPlayer::working();

    assert!(!Player::new(surroundings(&bell, &files, &environment, &silent)).sounds_are_worth_defaulting_on());
    assert!(Player::new(surroundings(&bell, &files, &environment, &audible)).sounds_are_worth_defaulting_on());
}
