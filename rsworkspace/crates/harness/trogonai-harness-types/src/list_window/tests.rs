use super::*;

const ROWS: u16 = 6;

#[test]
fn edge_window_start_lets_selection_move_back_up_before_reverse_scrolling() {
    let mut window = Window::scrolled_to(0, 11, 5, ROWS);
    assert_eq!(window.start(), 0);
    assert_eq!(5 - window.start(), 5);

    window = Window::scrolled_to(window.start(), 11, 6, ROWS);
    assert_eq!(window.start(), 1);
    assert_eq!(6 - window.start(), 5);

    window = Window::scrolled_to(window.start(), 11, 5, ROWS);
    assert_eq!(
        window.start(),
        1,
        "the selection is still on screen, so the list has no reason to move"
    );
    assert_eq!(5 - window.start(), 4);
}

#[test]
fn a_list_that_fits_is_shown_whole_however_it_is_windowed() {
    for window in [
        Window::centered(4, 3, ROWS),
        Window::at_selection_edge(4, 3, ROWS),
        Window::from_start(4, 2, ROWS),
        Window::scrolled_to(2, 4, 3, ROWS),
    ] {
        assert_eq!(window.rows(), 0..4);
    }
}

#[test]
fn a_picker_with_no_room_and_a_list_with_no_rows_both_show_nothing() {
    assert!(Window::centered(40, 3, 0).is_empty());
    assert!(Window::at_selection_edge(0, 0, ROWS).is_empty());
    assert!(Window::from_start(0, 0, ROWS).is_empty());
    assert!(Window::scrolled_to(0, 0, 0, ROWS).is_empty());
}

#[test]
fn a_centered_window_stops_at_the_ends_of_the_list_rather_than_past_them() {
    assert_eq!(Window::centered(11, 0, ROWS).rows(), 0..6);
    assert_eq!(Window::centered(11, 5, ROWS).rows(), 2..8);
    assert_eq!(
        Window::centered(11, 10, ROWS).rows(),
        5..11,
        "the last row is on screen and no blank row is below it"
    );
}

#[test]
fn an_edge_window_puts_the_selection_on_its_last_row() {
    assert_eq!(Window::at_selection_edge(11, 0, ROWS).rows(), 0..6);
    assert_eq!(Window::at_selection_edge(11, 5, ROWS).rows(), 0..6);
    assert_eq!(Window::at_selection_edge(11, 6, ROWS).rows(), 1..7);
    assert_eq!(Window::at_selection_edge(11, 10, ROWS).rows(), 5..11);
}

#[test]
fn a_remembered_start_survives_the_list_getting_shorter() {
    assert_eq!(Window::from_start(11, 9, ROWS).rows(), 5..11);
    assert_eq!(Window::scrolled_to(9, 11, 10, ROWS).rows(), 5..11);
}

#[test]
fn a_window_never_shows_more_rows_than_the_picker_has_or_the_list_holds() {
    for count in 0..25usize {
        for selected in 0..count.max(1) {
            for window in [
                Window::centered(count, selected, ROWS),
                Window::at_selection_edge(count, selected, ROWS),
                Window::from_start(count, selected, ROWS),
                Window::scrolled_to(selected, count, selected, ROWS),
            ] {
                assert!(window.len() <= ROWS as usize);
                assert!(window.end() <= count);
                assert!(
                    count == 0 || window.shows(selected),
                    "a window that hides the selected row is a picker that cannot be used"
                );
            }
        }
    }
}

#[test]
fn advancing_a_selection_wraps_and_keeps_the_window_honest() {
    let mut index = 0usize;
    let mut window_start = 0usize;
    Window::advance_selection(&mut index, &mut window_start, 0, 1);
    assert_eq!((index, window_start), (0, 0));

    Window::advance_selection(&mut index, &mut window_start, 11, 1);
    assert_eq!(index, 1);
    assert_eq!(window_start, 0);

    index = 10;
    Window::advance_selection(&mut index, &mut window_start, 11, 1);
    assert_eq!(index, 0);
    assert_eq!(window_start, 0);

    Window::advance_selection(&mut index, &mut window_start, 11, -1);
    assert_eq!(index, 10);
    assert_eq!(
        window_start,
        Window::scrolled_to(0, 11, 10, Window::DEFAULT_MAX_PICKER_ROWS).start()
    );
}
