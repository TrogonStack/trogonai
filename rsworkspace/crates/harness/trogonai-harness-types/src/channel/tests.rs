use super::*;

#[test]
fn a_channel_written_any_way_a_person_might_write_it_is_still_that_channel() {
    assert_eq!(Channel::parse("stable"), Some(Channel::Stable));
    assert_eq!(Channel::parse("Dev"), Some(Channel::Dev));
    assert_eq!(Channel::parse("DEV"), Some(Channel::Dev));
}

#[test]
fn a_channel_trogonai_does_not_know_is_refused_rather_than_rounded_to_one_it_does() {
    assert_eq!(Channel::parse("nightly"), None);
    assert_eq!(Channel::parse(""), None);
    assert_eq!(Channel::parse(" dev"), None);
}

#[test]
fn the_name_a_channel_is_reported_as_is_the_name_it_parses_from() {
    for channel in [Channel::Stable, Channel::Dev] {
        assert_eq!(Channel::parse(channel.label()), Some(channel));
    }
}

#[test]
fn a_build_nobody_said_anything_about_is_a_released_one() {
    assert_eq!(Channel::default(), Channel::Stable);
}
