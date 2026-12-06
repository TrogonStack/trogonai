use super::*;

#[test]
fn launcher_and_control_mode_flags_are_the_contract_literals() {
    assert_eq!("--trogonai-internal-terminal-launcher", LAUNCHER_MODE);
    assert_eq!("--trogonai-internal-terminal-control", CONTROL_MODE);
}

#[test]
fn the_derived_launcher_config_byte_bound_matches_its_contract_formula() {
    assert_eq!(
        crate::limits::MAX_COMMAND_BYTES * 6
            + crate::limits::MAX_AUTHORITY_TEXT_BYTES * 2
            + crate::limits::MAX_SHELL_PATH_BYTES * 2
            + 4096,
        MAX_LAUNCHER_CONFIG_BYTES
    );
}

#[test]
fn the_marker_frame_length_is_the_control_nonce_plus_its_kind_byte() {
    assert_eq!(CONTROL_NONCE_LEN + 1, MARKER_FRAME_LEN);
}

#[test]
fn the_marker_acknowledgement_timeout_is_shared_with_tmux_session() {
    assert_eq!(
        crate::tmux_session::MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS,
        MARKER_ACK_TIMEOUT_MS
    );
}

#[test]
fn small_fixed_bounds_and_intervals_match_the_contract() {
    assert_eq!(16, MAX_SESSIONS);
    assert_eq!(64 * 1024, MAX_READ_BYTES);
    assert_eq!(5 * 1_000_000, WAIT_POLL_NS);
    assert_eq!(800, GRACEFUL_CLOSE_MS);
    assert_eq!(50, CONTROL_POLL_MS);
    assert_eq!(5_000, MARKER_FRAME_TIMEOUT_MS);
    assert_eq!(2, COMMAND_RELEASE_BYTE);
    assert_eq!(32, CONTROL_NONCE_LEN);
}

#[test]
fn the_command_release_byte_is_distinct_from_trogonai_hosts_release_byte() {
    assert_ne!(0x06, COMMAND_RELEASE_BYTE);
}

#[test]
fn the_default_dimensions_are_twenty_four_rows_by_eighty_columns() {
    assert_eq!(24, DEFAULT_DIMENSIONS.rows());
    assert_eq!(80, DEFAULT_DIMENSIONS.columns());
}
