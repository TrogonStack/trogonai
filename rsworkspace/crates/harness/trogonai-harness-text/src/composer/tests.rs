use super::{Composer, Selection, SelectionEdge};

fn composed(text: &str) -> Composer {
    let mut composer = Composer::new();
    composer.set_text(text);
    composer
}

#[test]
fn a_selection_and_the_cursor_move_over_whole_characters() {
    let mut composer = composed("Ae\u{301}B");

    assert!(composer.move_character_left());
    assert_eq!(composer.cursor(), 4);
    assert!(composer.move_character_left());
    assert_eq!(composer.cursor(), 1);

    assert!(composer.begin_selection(1));
    assert!(composer.extend_selection(4));
    assert_eq!(composer.selected_text(), Some("e\u{301}"));
    assert!(composer.collapse_selection(SelectionEdge::End));
    assert_eq!(composer.cursor(), 4);
    assert_eq!(composer.selection(), None);
}

#[test]
fn an_anchor_that_never_moved_is_forgotten_rather_than_collapsed() {
    let mut composer = composed("abc");

    composer.begin_selection(0);
    assert!(!composer.collapse_selection(SelectionEdge::Start));
    assert!(!composer.is_selecting());

    composer.begin_selection(composer.len());
    assert!(!composer.collapse_selection(SelectionEdge::End));
    assert!(!composer.is_selecting());
}

#[test]
fn dragging_across_the_anchor_leaves_the_anchor_where_it_was() {
    let mut composer = composed("abcd");

    composer.set_cursor(2);
    assert!(composer.move_cursor_to(1, true));
    assert_eq!(composer.selection().map(Selection::start), Some(1));
    assert_eq!(composer.selection().map(Selection::end), Some(2));
    assert!(composer.move_cursor_to(3, true));
    assert_eq!(composer.selection().map(Selection::byte_range), Some(2..3));

    assert!(composer.move_cursor_to(0, false));
    assert!(!composer.is_selecting());
    assert!(composer.select_all());
    assert_eq!(composer.selection().map(Selection::byte_range), Some(0..4));
}

#[test]
fn a_line_is_not_the_whole_text() {
    let mut composer = composed("alpha beta\ngamma");

    assert!(composer.move_line_start());
    assert_eq!(composer.cursor(), 11);
    assert!(composer.move_home());
    assert_eq!(composer.cursor(), 0);
    assert!(composer.move_line_end());
    assert_eq!(composer.cursor(), 10);
}

#[test]
fn a_deletion_inside_a_drag_keeps_the_drag_on_the_text_that_is_left() {
    let mut composer = composed("alpha beta");

    composer.set_cursor(5);
    composer.insert("!");
    assert_eq!(composer.text(), "alpha! beta");
    assert_eq!(composer.cursor(), 6);

    composer.begin_selection(5);
    composer.extend_selection(7);
    assert!(composer.delete_range(5, 7));
    assert_eq!(composer.text(), "alphabeta");
    assert_eq!(composer.cursor(), 5);
    assert!(composer.is_selecting());
    composer.finish_selection();
    assert_eq!(composer.selection(), None);
}

#[test]
fn deleting_clamps_what_it_was_asked_for_and_carries_the_cursor() {
    let mut composer = composed("alpha beta");

    assert!(composer.delete_range(5, 6));
    assert_eq!(composer.text(), "alphabeta");
    assert_eq!(composer.cursor(), 9);

    composer.set_cursor(3);
    assert!(composer.delete_range(1, 5));
    assert_eq!(composer.text(), "abeta");
    assert_eq!(composer.cursor(), 1);

    assert!(!composer.delete_range(99, 100));
    assert_eq!(composer.text(), "abeta");
}

/// Offsets reach a composer from whoever drew the text, measured in columns.
/// One that lands inside a character has to mean the character, because the
/// alternative is text that is no longer text.
#[test]
fn an_offset_inside_a_character_means_that_character() {
    let mut composer = composed("aéb");

    composer.set_cursor(2);
    assert_eq!(composer.cursor(), 1);

    composer.begin_selection(2);
    composer.extend_selection(3);
    assert_eq!(composer.selected_text(), Some("é"));

    composer.set_cursor(2);
    composer.insert("x");
    assert_eq!(composer.text(), "axéb");
}

#[test]
fn a_trailing_continuation_becomes_the_newline_it_asked_for() {
    let mut composer = composed("first \\");

    assert!(composer.replace_character_before_cursor('\\', '\n'));
    assert_eq!(composer.text(), "first \n");
    assert_eq!(composer.cursor(), 7);

    assert!(!composer.replace_character_before_cursor('\\', '\n'));
    assert_eq!(composer.text(), "first \n");
}

#[test]
fn a_recalled_draft_arrives_with_the_cursor_after_it() {
    let mut composer = composed("what is being typed");
    composer.begin_selection(0);
    composer.extend_selection(4);

    let mut recalled = String::from("what was typed before");
    composer.swap_text(&mut recalled);

    assert_eq!(composer.text(), "what was typed before");
    assert_eq!(composer.cursor(), composer.len());
    assert!(!composer.is_selecting());
    assert_eq!(recalled, "what is being typed");
}

#[test]
fn selecting_nothing_in_nothing_is_not_a_selection() {
    let mut composer = Composer::new();

    assert!(!composer.select_all());
    assert_eq!(composer.selection(), None);
    assert_eq!(composer.discard_selection(), None);
    assert!(!composer.extend_selection(3));
}
