use super::*;

fn typed(text: &str) -> Draft {
    let mut draft = Draft::new();
    draft.insert(text);
    draft
}

#[test]
fn typing_leaves_the_cursor_after_what_was_typed() {
    let mut draft = typed("ac");
    draft.move_cursor(CursorMove::Left);
    draft.insert("b");

    assert_eq!(draft.text(), "abc");
    assert_eq!(draft.cursor(), 2);
    assert_eq!(draft.len(), 3);
    assert!(!draft.is_empty());
}

#[test]
fn a_draft_at_its_ceiling_takes_all_of_an_insert_or_none_of_it() {
    let mut draft = Draft::new();

    assert!(draft.insert_within("ab", 3));
    assert!(!draft.insert_within("cd", 3));
    assert_eq!(draft.text(), "ab", "half of an insert is not an insert");
    assert!(draft.insert_within("c", 3));
    assert_eq!(draft.text(), "abc");
    assert!(draft.insert_within("", 3), "nothing always fits");
}

#[test]
fn a_ceiling_below_what_is_already_typed_refuses_everything() {
    let mut draft = typed("abcd");

    assert!(!draft.insert_within("e", 2));
    assert_eq!(draft.text(), "abcd");
}

#[test]
fn the_cursor_moves_over_whole_characters_and_stops_at_the_ends() {
    let mut draft = typed("Ae\u{301}B");

    assert!(!draft.move_cursor(CursorMove::End));
    assert!(draft.move_cursor(CursorMove::Left));
    assert_eq!(draft.cursor(), 4);
    assert!(draft.move_cursor(CursorMove::Left));
    assert_eq!(draft.cursor(), 1);
    assert!(draft.move_cursor(CursorMove::Start));
    assert!(
        !draft.move_cursor(CursorMove::Left),
        "there is nothing before the start to move to"
    );
    assert!(draft.move_cursor(CursorMove::Right));
    assert_eq!(draft.cursor(), 1);
}

#[test]
fn word_motion_crosses_words_and_not_characters() {
    let mut draft = typed("alpha beta");

    assert!(draft.move_cursor(CursorMove::WordLeft));
    assert_eq!(draft.cursor(), 6);
    assert!(draft.move_cursor(CursorMove::WordLeft));
    assert_eq!(draft.cursor(), 0);
    assert!(draft.move_cursor(CursorMove::WordRight));
    assert_eq!(draft.cursor(), 5);
}

#[test]
fn backspace_takes_the_whole_character_before_the_cursor() {
    let mut draft = typed("A🙂");

    assert!(draft.delete(Deletion::Backward));
    assert_eq!(draft.text(), "A");
    assert_eq!(draft.cursor(), 1);
    assert!(draft.delete(Deletion::Backward));
    assert!(draft.is_empty());
    assert!(
        !draft.delete(Deletion::Backward),
        "an empty draft has nothing left to take"
    );
}

#[test]
fn deleting_forward_takes_the_character_the_cursor_is_on() {
    let mut draft = typed("a🙂b");
    draft.move_cursor(CursorMove::Start);

    assert!(draft.delete(Deletion::Forward));
    assert_eq!(draft.text(), "🙂b");
    assert!(draft.delete(Deletion::Forward));
    assert_eq!(draft.text(), "b");
    assert_eq!(draft.cursor(), 0);
}

#[test]
fn deleting_a_word_left_and_a_token_left_disagree_over_punctuation() {
    let mut word = typed("cd src/core");
    assert!(word.delete(Deletion::WordLeft));
    assert_eq!(word.text(), "cd src/");

    let mut token = typed("cd src/core");
    assert!(token.delete(Deletion::TokenLeft));
    assert_eq!(token.text(), "cd ");
    assert_eq!(token.cursor(), 3);
}

#[test]
fn a_token_deletion_stops_at_the_start_of_its_own_line() {
    let mut draft = typed("first\n  second");

    assert!(draft.delete(Deletion::TokenLeft));
    assert_eq!(draft.text(), "first\n  ");
    assert!(draft.delete(Deletion::TokenLeft));
    assert_eq!(draft.text(), "first\n", "the line above is not this line");
    assert!(!draft.delete(Deletion::TokenLeft));
}

#[test]
fn deleting_a_word_right_takes_the_separators_after_it() {
    let mut draft = typed("one two\nthree four");
    draft.move_cursor(CursorMove::Start);

    assert!(draft.delete(Deletion::WordRight));
    assert_eq!(draft.text(), "two\nthree four");
    assert_eq!(draft.cursor(), 0);
}

#[test]
fn deleting_to_the_line_start_leaves_the_lines_around_it() {
    let mut draft = typed("one\ntwo three");
    draft.move_cursor(CursorMove::WordLeft);

    assert!(draft.delete(Deletion::ToLineStart));
    assert_eq!(draft.text(), "one\nthree");
    assert_eq!(draft.cursor(), 4);
}

#[test]
fn deleting_to_the_line_end_at_the_line_end_joins_the_next_line() {
    let mut draft = typed("alpha\nbeta");
    draft.move_cursor(CursorMove::Start);
    draft.move_cursor(CursorMove::WordRight);

    assert!(draft.delete(Deletion::ToLineEnd));
    assert_eq!(draft.text(), "alphabeta");
    assert_eq!(draft.cursor(), 5);
    draft.move_cursor(CursorMove::End);
    assert!(
        !draft.delete(Deletion::ToLineEnd),
        "there is no newline past the last line to take"
    );
}

#[test]
fn a_deletion_spanning_the_cursor_leaves_it_where_the_text_went() {
    let mut draft = typed("one two three");
    draft.move_cursor(CursorMove::Start);
    draft.move_cursor(CursorMove::WordRight);
    draft.move_cursor(CursorMove::Right);

    assert!(draft.delete(Deletion::ToLineEnd));
    assert_eq!(draft.text(), "one ");
    assert_eq!(draft.cursor(), 4);
}

#[test]
fn clearing_a_draft_puts_the_cursor_back_at_the_start() {
    let mut draft = typed("something");
    draft.clear();

    assert!(draft.is_empty());
    assert_eq!(draft.cursor(), 0);
    assert_eq!(draft, Draft::new());
}
