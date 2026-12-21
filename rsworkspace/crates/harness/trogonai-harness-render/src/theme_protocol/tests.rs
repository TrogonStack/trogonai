use super::*;

#[test]
fn colorterm_settles_it_even_for_the_one_terminal_that_quantizes() {
    assert!(truecolor_supported_for_values(
        Some("truecolor"),
        Some("Apple_Terminal")
    ));
    assert!(truecolor_supported_for_values(Some("24bit"), Some("Apple_Terminal")));
}

#[test]
fn the_one_terminal_that_quantizes_is_degraded_when_it_says_nothing_else() {
    assert!(!truecolor_supported_for_values(None, Some("Apple_Terminal")));
}

#[test]
fn a_terminal_nobody_recognizes_is_taken_at_truecolor() {
    assert!(truecolor_supported_for_values(None, None));
    assert!(truecolor_supported_for_values(None, Some("ghostty")));
}

#[test]
fn colorfgbg_names_its_background_last_however_many_fields_come_first() {
    assert!(parse_color_fg_bg_light("0;15"));
    assert!(parse_color_fg_bg_light("0;8"));
    assert!(parse_color_fg_bg_light("1;3;15"));
    assert!(!parse_color_fg_bg_light("15;0"));
    assert!(!parse_color_fg_bg_light("0;7"));
    assert!(!parse_color_fg_bg_light(""));
    assert!(!parse_color_fg_bg_light("garbage"));
}

#[test]
fn an_osc_11_reply_says_light_or_dark_and_the_color_it_read_that_from() {
    let white = parse_osc11_response(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\").expect("white is a background");
    assert!(white.is_light());
    assert_eq!(white.rgb().red(), 0xff);

    let near_white = parse_osc11_response(b"\x1b]11;rgb:f0f0/f0f0/f0f0\x07").expect("near white too");
    assert!(near_white.is_light());

    let black = parse_osc11_response(b"\x1b]11;rgb:0000/0000/0000\x1b\\").expect("black is one too");
    assert!(!black.is_light());
    assert_eq!(black.rgb().red(), 0x00);

    let dark = parse_osc11_response(b"\x1b]11;rgb:1c1c/1c1c/1c1c\x1b\\").expect("so is dark");
    assert!(!dark.is_light());
    assert_eq!(dark.rgb().red(), 0x1c);

    assert_eq!(parse_osc11_response(b"garbage"), None);
}

#[test]
fn every_channel_width_a_terminal_may_answer_with_means_the_same_color() {
    for sample in [
        b"\x1b]11;rgb:f/f/f\x07".as_slice(),
        b"\x1b]11;rgb:ff/ff/ff\x07",
        b"\x1b]11;rgb:fff/fff/fff\x07",
        b"\x1b]11;rgb:ffff/ffff/ffff\x07",
    ] {
        let parsed = parse_osc11_response(sample).expect("white at every width");
        assert!(parsed.is_light());
        assert_eq!(parsed.rgb(), Rgb::new(0xff, 0xff, 0xff));
    }
    for sample in [
        b"\x1b]11;rgb:4/4/4\x07".as_slice(),
        b"\x1b]11;rgb:44/44/44\x07",
        b"\x1b]11;rgb:444/444/444\x07",
        b"\x1b]11;rgb:4444/4444/4444\x07",
    ] {
        let parsed = parse_osc11_response(sample).expect("dark at every width");
        assert!(!parsed.is_light());
        assert_eq!(parsed.rgb().red(), 0x44);
    }
}

#[test]
fn anything_that_is_not_an_osc_11_reply_is_not_read_as_one() {
    for sample in [
        b"rgb:ffff/ffff/ffff".as_slice(),
        b"\x1b]10;rgb:ffff/ffff/ffff\x07",
        b"\x1b]11;rgb:ffff/ffff/ffff",
        b"\x1b]11;rgb:ffff/ffff/ffff/ffff\x07",
        b"\x1b]11;rgb:ffff/ffff\x07",
        b"\x1b]11;rgb:ffff/ffff/zzzz\x07",
        b"\x1b]11;rgb:fffff/ffff/ffff\x07",
        b"\x1b]11;rgb:ffff/ffff/ffff\x07tail",
    ] {
        assert_eq!(parse_osc11_response(sample), None);
    }
}

#[test]
fn a_complete_device_attributes_reply_is_found_at_the_end_of_the_bytes() {
    assert_eq!(
        trailing_primary_device_attributes(b"\x1b]11;rgb:1c1c/1c1c/1c1c\x1b\\\x1b[?62;22c"),
        Some(25)
    );
    assert_eq!(
        trailing_primary_device_attributes(b"\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[?1;2c"),
        Some(24)
    );
}

#[test]
fn a_terminal_without_osc_11_still_answers_the_fence_alone() {
    assert_eq!(trailing_primary_device_attributes(b"\x1b[?62;22c"), Some(0));
}

#[test]
fn hex_digits_ending_in_c_are_not_mistaken_for_the_fence() {
    assert_eq!(trailing_primary_device_attributes(b"\x1b]11;rgb:cccc/cccc/cc"), None);
    assert_eq!(
        trailing_primary_device_attributes(b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\"),
        None
    );
    assert_eq!(
        trailing_primary_device_attributes(b"\x1b]11;rgb:cccc/cccc/cccc\x1b\\\x1b[?62;2"),
        None
    );
    assert_eq!(trailing_primary_device_attributes(b""), None);
}
