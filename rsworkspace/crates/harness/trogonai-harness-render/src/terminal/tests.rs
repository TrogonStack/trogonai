use trogonai_harness_host::terminal_window::{FixedTerminalWindow, NoTerminalWindow};
use trogonai_harness_types::WindowSize;

use super::*;

#[test]
fn moving_the_cursor_names_the_row_before_the_column() {
    assert_eq!(move_cursor_sequence(10, 5), "\x1b[10;5H");
    assert_eq!(move_cursor_sequence(1, 1), "\x1b[1;1H");
}

#[test]
fn leaving_the_alternate_screen_gives_back_mouse_reporting_only_if_a_screen_took_it() {
    assert_eq!(alternate_screen_leave_sequence(false), ALTERNATE_SCREEN_LEAVE_SEQUENCE);
    assert_eq!(
        alternate_screen_leave_sequence(true),
        "\x1b[?1000l\x1b[?1006l\x1b[?1049l"
    );
}

#[test]
fn restoring_the_frame_leaves_the_cursor_hidden_for_the_repaint() {
    assert_eq!(alternate_screen_frame_restore_sequence(false), "\x1b[?1049l\x1b[?25l");
    assert_eq!(
        alternate_screen_frame_restore_sequence(true),
        "\x1b[?1000l\x1b[?1006l\x1b[?1049l\x1b[?25l"
    );
}

#[test]
fn a_terminal_trogonai_talks_to_directly_negotiates_its_own_keyboard_protocol() {
    assert_eq!(interactive_mode_enable_sequence(None), INTERACTIVE_MODE_ENABLE_SEQUENCE);
}

#[test]
fn a_terminal_behind_tmux_leaves_the_keyboard_negotiation_to_tmux() {
    let sequence = interactive_mode_enable_sequence(Some(""));
    assert_eq!(sequence, "\x1b[>4;2m\x1b[?2004h\x1b[?7l");
    assert!(!sequence.contains("\x1b[>1u"));
    assert!(sequence.contains("\x1b[>4;2m"));
    assert!(sequence.contains("\x1b[?2004h"));
    assert!(sequence.contains("\x1b[?7l"));
}

#[test]
fn interactive_mode_never_turns_on_mouse_reporting_and_takes_the_scrollback() {
    for tmux in [None, Some("")] {
        let sequence = interactive_mode_enable_sequence(tmux);
        assert!(!sequence.contains("\x1b[?1000h"));
        assert!(!sequence.contains("\x1b[?1002h"));
        assert!(!sequence.contains("\x1b[?1006h"));
    }
}

#[test]
fn the_background_query_carries_its_own_fence() {
    assert_eq!(
        THEME_BACKGROUND_QUERY_WITH_FENCE,
        format!("{THEME_BACKGROUND_QUERY}{THEME_RESPONSE_FENCE_QUERY}")
    );
}

#[test]
fn a_measured_terminal_lays_out_the_frame_geometry() {
    let window = FixedTerminalWindow::new(WindowSize::new(24, 80).expect("24 by 80 is a size"));
    let layout =
        query_layout(&window, TerminalStream::StandardOutput, 4).expect("a 24 row terminal holds a 4 row footer");
    assert_eq!(layout.rows(), 24);
    assert_eq!(layout.cols(), 80);
    assert_eq!(layout.content_bottom(), 20);
    assert_eq!(layout.divider_top_row(), 21);
    assert_eq!(layout.input_row(), 22);
    assert_eq!(layout.divider_bottom_row(), 23);
    assert_eq!(layout.hint_row(), 24);
}

#[test]
fn a_terminal_with_no_room_above_its_footer_has_no_layout() {
    let window = FixedTerminalWindow::new(WindowSize::new(4, 80).expect("4 by 80 is a size"));
    assert_eq!(
        query_layout(&window, TerminalStream::StandardOutput, 4),
        Err(LayoutError::TerminalTooSmallError)
    );
}

#[test]
fn a_host_that_cannot_measure_a_terminal_reports_the_size_it_could_not_read() {
    assert_eq!(
        query_layout(&NoTerminalWindow, TerminalStream::StandardOutput, 4),
        Err(LayoutError::UnableToReadTerminalSize)
    );
}

#[test]
fn abnormal_exit_restoration_leaves_the_alternate_screen_before_the_newline() {
    assert!(ABNORMAL_EXIT_RESTORE_SEQUENCE.starts_with("\x1b[?2026l"));
    let sync_off = ABNORMAL_EXIT_RESTORE_SEQUENCE.find("\x1b[?2026l").expect("sync off");
    let alt_leave = ABNORMAL_EXIT_RESTORE_SEQUENCE
        .find(ALTERNATE_SCREEN_LEAVE_SEQUENCE)
        .expect("alternate leave");
    assert!(sync_off < alt_leave);
    assert!(ABNORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[?1000l"));
    assert!(ABNORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[?1006l"));
    assert!(ABNORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[?2031l"));
    assert!(NORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[?2031l"));
}

#[test]
fn exit_and_suspend_restoration_clear_only_the_owned_native_record() {
    for restore in [
        NORMAL_EXIT_RESTORE_SEQUENCE,
        TMUX_NORMAL_EXIT_RESTORE_SEQUENCE,
        ABNORMAL_EXIT_RESTORE_SEQUENCE,
        TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE,
    ] {
        assert!(restore.contains(PROGRAM_STATUS_CLEAR_SEQUENCE));
        assert!(!restore.contains("\x1b]7501;state=clear\x1b\\"));
        assert!(restore.find("\x1b[?2026l").unwrap() < restore.find(PROGRAM_STATUS_CLEAR_SEQUENCE).unwrap());
    }
}

#[test]
fn terminal_keyboard_stack_restore_stays_paired_with_enable_policy() {
    assert!(normal_exit_restore_sequence(None).contains("\x1b[<u"));
    assert!(ABNORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[<u"));

    let tmux_restore = normal_exit_restore_sequence(Some(""));
    assert!(!tmux_restore.contains("\x1b[<u"));
    assert!(!TMUX_ABNORMAL_EXIT_RESTORE_SEQUENCE.contains("\x1b[<u"));
    assert!(tmux_restore.contains("\x1b[?2004l"));
    assert!(tmux_restore.contains("\x1b[>4;0m"));
}
