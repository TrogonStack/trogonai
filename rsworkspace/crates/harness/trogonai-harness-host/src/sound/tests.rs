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
