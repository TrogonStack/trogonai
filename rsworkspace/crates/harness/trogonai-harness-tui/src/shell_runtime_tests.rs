use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::terminal_output::CapturingTerminalOutput;

use super::*;

#[test]
fn trogonai_sync_override_precedes_fallback_and_dumb_terminal_detection() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_SYNC_UPDATES", "ON")
        .with("FLASH_SYNC_UPDATES", "off")
        .with("TERM", "dumb");
    assert!(detect_sync_updates_enabled(&environment));
}

#[test]
fn fallback_override_is_used_only_when_primary_override_is_absent() {
    let environment = MapEnvironment::new()
        .with("FLASH_SYNC_UPDATES", "FaLsE")
        .with("TERM", "xterm-256color");
    assert!(!detect_sync_updates_enabled(&environment));
}

#[test]
fn unknown_override_falls_through_to_exact_dumb_terminal_check() {
    let dumb = MapEnvironment::new()
        .with("TROGONAI_AGENT_SYNC_UPDATES", "maybe")
        .with("TERM", "dumb");
    let uppercase = MapEnvironment::new().with("TERM", "DUMB");
    assert!(!detect_sync_updates_enabled(&dumb));
    assert!(detect_sync_updates_enabled(&uppercase));
}

#[test]
fn only_direct_apple_terminal_uses_ris_for_history_reset() {
    let direct = MapEnvironment::new().with("TERM_PROGRAM", "Apple_Terminal");
    let tmux = MapEnvironment::new()
        .with("TERM_PROGRAM", "Apple_Terminal")
        .with("TMUX", "/tmp/tmux-1/default,1,0");
    let other = MapEnvironment::new().with("TERM_PROGRAM", "Ghostty");
    assert!(detect_history_reset_uses_ris(&direct));
    assert!(!detect_history_reset_uses_ris(&tmux));
    assert!(!detect_history_reset_uses_ris(&other));
}

#[test]
fn shell_protocol_requests_write_expected_bytes_in_order() {
    let output = CapturingTerminalOutput::new();
    enable_theme_notifications(&output).expect("theme notifications");
    request_theme_color_scheme(&output).expect("color scheme query");
    request_theme_response_fence(&output).expect("response fence");
    request_theme_background(&output).expect("background query");
    request_resize_cursor_position(&output, Protocol::AnsiTagged).expect("resize probe");

    let expected = [
        THEME_NOTIFICATION_ENABLE_SEQUENCE,
        THEME_COLOR_SCHEME_QUERY,
        THEME_RESPONSE_FENCE_QUERY,
        THEME_BACKGROUND_QUERY_WITH_FENCE,
        query_bytes(Protocol::AnsiTagged),
    ]
    .concat();
    assert_eq!(output.written(), expected.as_bytes());
}
