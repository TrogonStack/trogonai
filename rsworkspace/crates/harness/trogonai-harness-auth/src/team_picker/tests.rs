use super::*;

/// A list of three teams, opened on the middle one.
fn cursor() -> TeamCursor {
    TeamCursor::new(NonZeroUsize::new(3).expect("three is not zero"), 1)
}

#[test]
fn an_arrow_key_arrives_as_a_sequence_and_is_read_as_one_press() {
    assert_eq!(TeamPickerKey::of(b"\x1b[A"), TeamPickerKey::Up);
    assert_eq!(TeamPickerKey::of(b"\x1b[B"), TeamPickerKey::Down);
    assert_eq!(TeamPickerKey::of(b"\x1bOA"), TeamPickerKey::Up);
    assert_eq!(TeamPickerKey::of(b"\x1bOB"), TeamPickerKey::Down);
}

#[test]
fn escape_on_its_own_leaves_the_list() {
    assert_eq!(TeamPickerKey::of(b"\x1b"), TeamPickerKey::Cancel);
    assert_eq!(TeamPickerKey::of(b"\x1bX"), TeamPickerKey::Cancel);
}

#[test]
fn a_sequence_naming_no_arrow_changes_nothing() {
    assert_eq!(TeamPickerKey::of(b"\x1b[C"), TeamPickerKey::Ignored);
    assert_eq!(TeamPickerKey::of(b"\x1b[5~"), TeamPickerKey::Ignored);
}

#[test]
fn either_way_of_ending_a_line_takes_the_highlighted_team() {
    assert_eq!(TeamPickerKey::of(b"\r"), TeamPickerKey::Enter);
    assert_eq!(TeamPickerKey::of(b"\n"), TeamPickerKey::Enter);
}

#[test]
fn both_ways_of_interrupting_leave_the_list() {
    assert_eq!(TeamPickerKey::of(&[3]), TeamPickerKey::Cancel);
    assert_eq!(TeamPickerKey::of(&[4]), TeamPickerKey::Cancel);
}

#[test]
fn a_digit_names_a_row_counting_from_one() {
    assert_eq!(TeamPickerKey::of(b"1"), TeamPickerKey::Number(1));
    assert_eq!(TeamPickerKey::of(b"9"), TeamPickerKey::Number(9));
    assert_eq!(TeamPickerKey::of(b"0"), TeamPickerKey::Ignored);
}

#[test]
fn a_read_that_came_back_empty_is_not_a_press() {
    assert_eq!(TeamPickerKey::of(&[]), TeamPickerKey::Ignored);
}

#[test]
fn a_reader_waits_for_the_rest_of_a_sequence_and_no_longer() {
    assert!(!escape_sequence_complete(b"\x1b"));
    assert!(!escape_sequence_complete(b"\x1b["));
    assert!(escape_sequence_complete(b"\x1b[A"));
    assert!(escape_sequence_complete(b"\x1b[5~"));
    assert!(!escape_sequence_complete(b"\x1b[5"));
}

#[test]
fn a_second_byte_that_opens_no_sequence_means_nothing_more_is_coming() {
    assert!(escape_sequence_complete(b"\x1bXY"));
}

#[test]
fn bytes_that_do_not_start_with_escape_are_never_a_sequence() {
    assert!(!escape_sequence_complete(b"abc"));
}

#[test]
fn the_list_opens_on_the_team_the_session_already_names() {
    assert_eq!(cursor().selected(), 1);
}

#[test]
fn a_session_naming_a_team_the_account_no_longer_reaches_opens_at_the_top() {
    let cursor = TeamCursor::new(NonZeroUsize::new(3).expect("three is not zero"), 7);
    assert_eq!(cursor.selected(), 0);
}

#[test]
fn moving_off_either_end_of_the_list_wraps_to_the_other() {
    let mut cursor = TeamCursor::new(NonZeroUsize::new(3).expect("three is not zero"), 0);
    assert_eq!(cursor.press(TeamPickerKey::Up), TeamPress::Moved);
    assert_eq!(cursor.selected(), 2);
    assert_eq!(cursor.press(TeamPickerKey::Down), TeamPress::Moved);
    assert_eq!(cursor.selected(), 0);
}

#[test]
fn ending_the_line_takes_whichever_team_the_highlight_reached() {
    let mut cursor = cursor();
    assert_eq!(cursor.press(TeamPickerKey::Down), TeamPress::Moved);
    assert_eq!(cursor.press(TeamPickerKey::Enter), TeamPress::Chose(2));
}

#[test]
fn a_digit_takes_that_row_without_the_highlight_going_there() {
    let mut cursor = cursor();
    assert_eq!(cursor.press(TeamPickerKey::Number(3)), TeamPress::Chose(2));
    assert_eq!(cursor.selected(), 1);
}

#[test]
fn a_digit_past_the_end_of_the_list_changes_nothing() {
    let mut cursor = cursor();
    assert_eq!(cursor.press(TeamPickerKey::Number(4)), TeamPress::Ignored);
    assert_eq!(cursor.selected(), 1);
}

#[test]
fn interrupting_the_list_chooses_no_team() {
    let mut cursor = cursor();
    assert_eq!(cursor.press(TeamPickerKey::Cancel), TeamPress::Cancelled);
}

#[test]
fn a_press_the_list_has_no_answer_for_leaves_the_highlight_alone() {
    let mut cursor = cursor();
    assert_eq!(cursor.press(TeamPickerKey::Ignored), TeamPress::Ignored);
    assert_eq!(cursor.selected(), 1);
}
