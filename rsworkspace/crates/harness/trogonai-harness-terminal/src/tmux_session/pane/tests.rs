use trogonai_harness_host::{OperatingSystem, TerminalSupport};

use super::*;

fn sample_status_line() -> String {
    [
        "trogonai-0123456789abcdef0123456789abcdef",
        "terminal",
        "%1",
        "4242",
        "0",
        "",
        "80",
        "24",
        "0",
        "0",
        "1",
        "block",
        "0",
        "0",
        "0",
        "1",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
    ]
    .join("|")
}

#[test]
fn a_well_formed_status_line_parses_into_a_pane() {
    let pane = parse_pane("trogonai-0123456789abcdef0123456789abcdef", &sample_status_line())
        .expect("well-formed status line");
    assert_eq!("%1", pane.pane_id);
    assert_eq!("4242", pane.pane_pid);
    assert!(!pane.dead);
    assert_eq!(None, pane.dead_status);
    assert_eq!(Dimensions::new(24, 80).expect("valid dimensions"), pane.dimensions);
    assert!(pane.autowrap);
}

#[test]
fn a_status_line_is_trimmed_of_only_carriage_returns_and_newlines() {
    let line = format!("\r\n{}\r\n", sample_status_line());
    assert!(parse_pane("trogonai-0123456789abcdef0123456789abcdef", &line).is_ok());
}

#[test]
fn a_status_line_naming_a_different_session_is_rejected() {
    assert_eq!(
        Err(MalformedTmuxPaneError),
        parse_pane("trogonai-someone-else", &sample_status_line())
    );
}

#[test]
fn a_status_line_with_a_foreign_window_name_is_rejected() {
    let status_line = sample_status_line();
    let mut fields: Vec<&str> = status_line.split('|').collect();
    fields[1] = "not-terminal";
    let line = fields.join("|");
    assert_eq!(
        Err(MalformedTmuxPaneError),
        parse_pane("trogonai-0123456789abcdef0123456789abcdef", &line)
    );
}

#[test]
fn a_status_line_with_too_few_fields_is_rejected() {
    assert_eq!(
        Err(MalformedTmuxPaneError),
        parse_pane("trogonai-0123456789abcdef0123456789abcdef", "too|few|fields")
    );
}

#[test]
fn a_status_line_with_too_many_fields_is_rejected() {
    let line = format!("{}|extra", sample_status_line());
    assert_eq!(
        Err(MalformedTmuxPaneError),
        parse_pane("trogonai-0123456789abcdef0123456789abcdef", &line)
    );
}

#[test]
fn mouse_tracking_is_true_when_any_of_the_three_mouse_flags_is_set() {
    let status_line = sample_status_line();
    let mut fields: Vec<&str> = status_line.split('|').collect();
    fields[18] = "1"; // mouse_button_flag
    let line = fields.join("|");
    let pane = parse_pane("trogonai-0123456789abcdef0123456789abcdef", &line).expect("well-formed");
    assert!(pane.mouse_tracking);
}

#[test]
fn a_later_malformed_mouse_flag_is_masked_once_an_earlier_one_is_true() {
    let status_line = sample_status_line();
    let mut fields: Vec<&str> = status_line.split('|').collect();
    fields[17] = "1"; // mouse_standard_flag
    fields[19] = "not-a-bool"; // mouse_any_flag, never reached
    let line = fields.join("|");
    let pane = parse_pane("trogonai-0123456789abcdef0123456789abcdef", &line).expect("short-circuits");
    assert!(pane.mouse_tracking);
}

#[test]
fn older_tmux_cursor_formats_use_compatible_defaults() {
    assert_eq!(CursorShape::Block, parse_tmux_cursor_shape("").expect("default shape"));
    assert!(!parse_tmux_cursor_blinking("").expect("default blinking"));
    assert!(parse_tmux_cursor_blinking("1").expect("explicit blinking"));
}

#[test]
fn tmux_version_parsing_is_bounded_and_accepts_release_suffixes() {
    assert_eq!(Some(Version { major: 3, minor: 6 }), parse_version("tmux 3.6a\n"));
    assert_eq!(Some(Version { major: 3, minor: 2 }), parse_version("tmux 3.2\n"));
    assert_eq!(None, parse_version("tmux next"));
    assert_eq!(None, parse_version("3.6"));
}

#[test]
fn a_version_older_than_the_minimum_major_does_not_meet_it() {
    assert!(!Version { major: 2, minor: 9 }.meets_minimum());
}

#[test]
fn a_version_at_the_minimum_major_but_older_minor_does_not_meet_it() {
    assert!(!Version { major: 3, minor: 1 }.meets_minimum());
}

#[test]
fn a_version_exactly_at_the_minimum_meets_it() {
    assert!(Version { major: 3, minor: 2 }.meets_minimum());
}

#[test]
fn a_version_newer_than_the_minimum_meets_it() {
    assert!(Version { major: 3, minor: 9 }.meets_minimum());
    assert!(Version { major: 4, minor: 0 }.meets_minimum());
}

#[test]
fn operating_system_is_exercised_for_every_platform_this_crate_ports_to() {
    for operating_system in [OperatingSystem::MacOs, OperatingSystem::Linux] {
        let _ = TerminalSupport::for_operating_system(operating_system);
    }
}
