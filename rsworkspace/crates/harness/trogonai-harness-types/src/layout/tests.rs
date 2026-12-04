use super::*;

#[test]
fn a_frame_measures_its_footer_up_from_the_bottom_row() {
    let layout = Layout::from_size(24, 80, 4).expect("24 rows hold a 4-row footer");
    assert_eq!(layout.rows(), 24);
    assert_eq!(layout.cols(), 80);
    assert_eq!(layout.content_bottom(), 20);
    assert_eq!(layout.divider_top_row(), 21);
    assert_eq!(layout.input_row(), 22);
    assert_eq!(layout.divider_bottom_row(), 23);
    assert_eq!(layout.hint_row(), 24);
}

#[test]
fn a_terminal_with_no_room_above_its_footer_holds_no_frame() {
    assert_eq!(Layout::from_size(4, 80, 4), Err(TerminalTooSmallError));
    assert_eq!(Layout::from_size(3, 80, 4), Err(TerminalTooSmallError));
}

#[test]
fn a_terminal_too_short_for_the_frame_itself_is_refused_even_with_no_footer() {
    assert_eq!(Layout::from_size(1, 80, 0), Err(TerminalTooSmallError));
    assert_eq!(Layout::from_size(2, 80, 0), Err(TerminalTooSmallError));
    assert_eq!(Layout::from_size(2, 80, 1), Err(TerminalTooSmallError));
}

#[test]
fn the_shortest_terminal_that_holds_a_frame_stacks_it_from_row_zero() {
    let layout = Layout::from_size(3, 80, 0).expect("3 rows are the frame exactly");
    assert_eq!(layout.divider_top_row(), 0);
    assert_eq!(layout.input_row(), 1);
    assert_eq!(layout.divider_bottom_row(), 2);
    assert_eq!(layout.hint_row(), 3);
    assert_eq!(layout.content_bottom(), 3);
}

#[test]
fn a_frame_that_keeps_no_footer_leaves_every_row_to_the_transcript() {
    let layout = Layout::from_size(24, 80, 0).expect("24 rows hold no footer");
    assert_eq!(layout.content_bottom(), 24);
    assert_eq!(layout.hint_row(), 24);
}

#[test]
fn counters_start_at_nothing_and_only_climb() {
    let mut metrics = Metrics::default();
    assert_eq!(metrics.ansi_bytes(), 0);
    assert_eq!(metrics.full_redraws(), 0);
    assert_eq!(metrics.debounced_resizes(), 0);
    metrics.add_ansi_bytes(12);
    metrics.add_ansi_bytes(30);
    metrics.add_full_redraw();
    metrics.add_debounced_resize();
    assert_eq!(metrics.ansi_bytes(), 42);
    assert_eq!(metrics.full_redraws(), 1);
    assert_eq!(metrics.debounced_resizes(), 1);
}

#[test]
fn a_counter_at_its_ceiling_stays_there_rather_than_wrapping() {
    let mut metrics = Metrics::default();
    metrics.add_ansi_bytes(usize::MAX);
    metrics.add_ansi_bytes(1);
    metrics.add_debounced_resize();
    metrics.add_debounced_resize();
    assert_eq!(metrics.ansi_bytes(), usize::MAX);
    assert_eq!(metrics.debounced_resizes(), 2);
}

#[test]
fn a_terminal_reporting_no_rows_or_no_columns_is_not_a_size() {
    assert!(WindowSize::new(0, 80).is_none());
    assert!(WindowSize::new(24, 0).is_none());
    assert!(WindowSize::new(0, 0).is_none());
}

#[test]
fn a_size_lays_out_its_own_frame() {
    let size = WindowSize::new(24, 80).expect("24x80 is a size");
    assert_eq!(size.rows(), 24);
    assert_eq!(size.cols(), 80);
    assert_eq!(size.layout(4), Layout::from_size(24, 80, 4));
    assert_eq!(
        WindowSize::new(2, 80).expect("2x80 is a size").layout(0),
        Err(TerminalTooSmallError)
    );
}
