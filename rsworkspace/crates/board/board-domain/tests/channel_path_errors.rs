#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use board_domain::board::ChannelPath;

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the message text is the contract under test; the other test proves which channel names are rejected"
    )
)]
fn an_empty_channel_error_states_the_format_and_where_to_find_channels() {
    let error = ChannelPath::try_from(String::new()).unwrap_err().to_string();
    assert!(error.starts_with("invalid channel path"), "{error}");
    assert!(error.contains("`/`-separated") && error.contains("`agents`"), "{error}");
    assert!(error.contains("channel `*`"), "{error}");
}

#[test]
fn the_names_the_error_offers_as_examples_are_valid_channels() {
    for channel in ["agents", "team/backend"] {
        assert!(ChannelPath::try_from(channel.to_owned()).is_ok(), "{channel}");
    }
    for channel in ["", "*", "a//b", "a/", " a", "a/..", "a\u{7}"] {
        assert!(ChannelPath::try_from(channel.to_owned()).is_err(), "{channel:?}");
    }
}
