use super::*;

#[test]
fn the_derived_launcher_config_byte_bound_matches_its_contract_formula() {
    assert_eq!(
        crate::limits::MAX_COMMAND_BYTES * 6
            + crate::limits::MAX_AUTHORITY_TEXT_BYTES * 3
            + crate::limits::MAX_SHELL_PATH_BYTES * 2
            + 8192,
        MAX_LAUNCHER_CONFIG_BYTES
    );
}

#[test]
fn the_derived_marker_deadlines_share_one_formula() {
    let derived = MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS - MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS;
    assert_eq!(derived, MARKER_COMMAND_ARRIVAL_DEADLINE_MS);
    assert_eq!(derived, MARKER_CONNECTED_FRAME_DEADLINE_MS);
    assert_eq!(derived, COMMAND_RELEASE_DEADLINE_MS);
}

#[test]
fn the_marker_frame_length_is_the_control_nonce_plus_its_kind_byte() {
    assert_eq!(CONTROL_NONCE_LEN + 1, MARKER_FRAME_LEN);
}

#[test]
fn the_lifecycle_byte_bound_is_eight_frames() {
    assert_eq!(8 * LIFECYCLE_FRAME_BYTES, MAX_LIFECYCLE_BYTES);
}

#[test]
fn launcher_and_capture_mode_flags_are_the_contract_literals() {
    assert_eq!("--trogonai-internal-terminal-tmux-launcher", LAUNCHER_MODE);
    assert_eq!("--trogonai-internal-terminal-tmux-capture", CAPTURE_MODE);
}

#[test]
fn the_namespace_option_marks_a_session_trogonai_owns() {
    assert_eq!("@trogonai_terminal_namespace", NAMESPACE_OPTION);
    assert_eq!("1", NAMESPACE_VALUE);
}

#[test]
fn the_minimum_supported_tmux_version_is_3_2() {
    assert_eq!(3, MINIMUM_TMUX_MAJOR);
    assert_eq!(2, MINIMUM_TMUX_MINOR);
}

#[test]
fn small_fixed_bounds_and_intervals_match_the_contract() {
    assert_eq!(64 * 1024, MAX_COMMAND_OUTPUT_BYTES);
    assert_eq!(32, CONTROL_NONCE_LEN);
    assert_eq!(5 * 1_000_000, POLL_NS);
    assert_eq!(500, CLEANUP_SETTLE_DEADLINE_MS);
    assert_eq!(2_000, CAPTURE_ACCEPT_DEADLINE_MS);
    assert_eq!(15_000, MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS);
    assert_eq!(1_000, MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS);
    assert_eq!(60_000, MARKER_SHELL_START_DEADLINE_MS);
    assert_eq!(50, DEADLINE_POLL_MS);
}
