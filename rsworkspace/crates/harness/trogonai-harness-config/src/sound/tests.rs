use super::*;

#[test]
fn two_switches_off_is_silence() {
    assert_eq!(SoundLevel::from_notifications(false, false, false), SoundLevel::Off);
    assert_eq!(
        SoundLevel::from_notifications(false, false, true),
        SoundLevel::Off,
        "nothing to make louder"
    );
}

#[test]
fn two_switches_on_is_on_or_max() {
    assert_eq!(SoundLevel::from_notifications(true, true, false), SoundLevel::On);
    assert_eq!(SoundLevel::from_notifications(true, true, true), SoundLevel::Max);
}

#[test]
fn switches_that_disagree_have_no_level_of_their_own() {
    assert_eq!(SoundLevel::from_notifications(true, false, false), SoundLevel::Custom);
    assert_eq!(SoundLevel::from_notifications(false, true, true), SoundLevel::Custom);
}

#[test]
fn the_derived_level_is_not_one_a_person_can_pick() {
    assert!(!SoundLevel::CHOICES.contains(&SoundLevel::Custom));
    assert_eq!(SoundLevel::Custom.to_string(), "custom");
}
