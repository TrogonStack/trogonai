use super::*;

fn edit(removed: &str, inserted: &str) -> Edit {
    Edit::new(2, removed, inserted, CursorSpan::new(5, 5))
}

#[test]
fn an_edit_moves_between_the_two_directions_and_keeps_both_texts() {
    let mut history = EditHistory::new();
    history.record(edit("old", "new"));
    assert_eq!(history.next_undo().map(Edit::removed), Some("old"));

    assert_eq!(history.undo().map(Edit::inserted), Some("new"));
    assert_eq!(history.next_undo(), None);
    assert_eq!(history.next_redo().map(Edit::inserted), Some("new"));

    assert_eq!(history.redo().map(Edit::removed), Some("old"));
    assert_eq!(history.next_redo(), None);
    assert_eq!(history.undo_depth(), 1);
}

#[test]
fn walking_nowhere_answers_that_there_is_nowhere_to_walk() {
    let mut history = EditHistory::new();
    assert_eq!(history.undo(), None);
    assert_eq!(history.redo(), None);
}

#[test]
fn an_edit_too_large_to_remember_discards_both_directions() {
    let mut history = EditHistory::new();
    history.record(edit("", "a"));
    history.undo();

    history.record(Edit::new(0, "b".repeat(MAX_RETAINED_BYTES), "c", CursorSpan::new(0, 1)));
    assert_eq!(history.next_undo(), None);
    assert_eq!(history.next_redo(), None);
    assert_eq!(history.retained_bytes(), 0);
}

#[test]
fn a_new_edit_is_the_end_of_what_could_be_walked_forward() {
    let mut history = EditHistory::new();
    history.record(edit("", "a"));
    history.record(edit("", "bb"));
    history.undo();
    assert_eq!(history.retained_bytes(), 3);

    history.record(edit("", "ccc"));
    assert_eq!(history.next_redo(), None);
    assert_eq!(history.retained_bytes(), 4);
}

#[test]
fn the_oldest_edits_fall_off_rather_than_the_newest_being_refused() {
    let mut history = EditHistory::new();
    for index in 0..=MAX_ENTRIES {
        history.record(edit("", &index.to_string()));
    }

    assert_eq!(history.undo_depth(), MAX_ENTRIES);
    assert_eq!(
        history.next_undo().map(Edit::inserted),
        Some(MAX_ENTRIES.to_string().as_str()),
    );
    while history.undo().is_some() {}
    assert_eq!(history.next_redo().map(Edit::inserted), Some("1"));
}

#[test]
fn a_run_of_large_edits_drops_what_no_longer_fits() {
    let mut history = EditHistory::new();
    let half = MAX_RETAINED_BYTES / 2;
    history.record(edit("", &"a".repeat(half)));
    history.record(edit("", &"b".repeat(half)));
    assert_eq!(history.undo_depth(), 2);
    assert_eq!(history.retained_bytes(), MAX_RETAINED_BYTES);

    history.record(edit("", "c"));
    assert_eq!(history.undo_depth(), 2);
    assert_eq!(history.retained_bytes(), half + 1);
}

#[test]
fn walking_an_edit_back_means_walking_the_cursor_back() {
    let cursor = CursorSpan::new(3, 7);
    assert_eq!(cursor.reversed(), CursorSpan::new(7, 3));
    assert_eq!(cursor.reversed().reversed(), cursor);

    let recorded = Edit::new(1, "x", "yy", cursor);
    assert_eq!(recorded.start(), 1);
    assert_eq!(recorded.cursor().before(), 3);
    assert_eq!(recorded.retained_bytes(), 3);
}
