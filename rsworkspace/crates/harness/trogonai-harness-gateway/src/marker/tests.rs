use super::*;

#[test]
fn a_wrapped_message_continues_under_its_own_text() {
    let message = "API access denied · HTTP 403 · Provider: wafer · demo account is restricted from provider wafer";
    assert_eq!(
        marked_line("▲ ", message, 72),
        "▲ API access denied · HTTP 403 · Provider: wafer · demo account is\n  restricted from provider wafer"
    );
}

#[test]
fn a_message_that_fits_stays_on_one_line() {
    assert_eq!(marked_line("▲ ", "short", 72), "▲ short");
}

#[test]
fn an_empty_message_is_still_marked() {
    assert_eq!(marked_line("▲ ", "", 72), "▲ ");
}

#[test]
fn a_word_wider_than_the_terminal_is_broken_rather_than_dropped() {
    let line = marked_line("> ", "abcdefghij", 4);
    assert_eq!(line, "> ab\n  cd\n  ef\n  gh\n  ij");
}

#[test]
fn a_terminal_with_no_room_left_still_advances_one_scalar_at_a_time() {
    assert_eq!(marked_line("> ", "áé", 1), "> á\n  é");
}

#[test]
fn no_line_is_ever_wider_than_the_terminal() {
    let message = "one two three four five six seven eight nine ten eleven twelve";
    for columns in 4..40u16 {
        let line = marked_line("▲ ", message, columns);
        for row in line.split('\n') {
            assert!(
                visible_width(row) <= usize::from(columns),
                "row {row:?} overflows {columns} columns"
            );
        }
    }
}
