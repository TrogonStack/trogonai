use trogonai_harness_types::{ImageId, ImageToken, Span};

use super::*;
use crate::vertical::PreferredColumn;

fn editor(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer.set_text(text);
    editor
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a forward range")
}

fn aim_at(editor: &mut Editor, cells: usize) {
    let at = editor.composer.cursor();
    editor.vertical.apply_target(
        &mut editor.composer,
        &editor.entities,
        Some(at),
        PreferredColumn::new(cells),
    );
}

#[test]
fn a_left_or_right_press_with_something_selected_lands_on_the_matching_end() {
    let mut editor = editor("abcdef");
    aim_at(&mut editor, 4);

    editor.composer.begin_selection(2);
    editor.composer.extend_selection(5);
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::CharacterLeft)));
    assert_eq!(editor.composer.cursor(), 2);
    assert!(editor.composer.selection().is_none());
    assert_eq!(
        editor.vertical.preferred_column(),
        None,
        "a sideways press is the person no longer walking down a column"
    );

    editor.composer.begin_selection(2);
    editor.composer.extend_selection(5);
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::CharacterRight)));
    assert_eq!(editor.composer.cursor(), 5);
    assert!(editor.composer.selection().is_none());
}

#[test]
fn a_press_beside_a_placeholder_steps_over_the_whole_placeholder() {
    let mut editor = editor("Ae\u{301}[Image #2]B");
    let placeholder = span("Ae\u{301}".len(), "Ae\u{301}[Image #2]".len());
    editor.entities.register_image_token(ImageToken {
        span: placeholder,
        id: ImageId::new(2),
    });
    let end = editor.composer.len();
    editor.composer.set_cursor(end);

    assert!(editor.move_cursor(MoveIntent::new(MoveKind::CharacterLeft)));
    assert_eq!(editor.composer.cursor(), placeholder.end());
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::CharacterLeft)));
    assert_eq!(
        editor.composer.cursor(),
        placeholder.start(),
        "the cursor is never inside a placeholder"
    );
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::CharacterLeft)));
    assert_eq!(
        editor.composer.cursor(),
        "A".len(),
        "an accented letter is one character, mark and all"
    );
}

#[test]
fn a_word_press_stops_at_punctuation_and_steps_over_a_placeholder_whole() {
    let mut editor = editor("h\u{e9}llo.a_b [Image #1] next");
    let placeholder = span("h\u{e9}llo.a_b ".len(), "h\u{e9}llo.a_b [Image #1]".len());
    editor.entities.register_image_token(ImageToken {
        span: placeholder,
        id: ImageId::new(1),
    });
    editor.composer.set_cursor(0);

    assert!(editor.move_cursor(MoveIntent::new(MoveKind::WordRight)));
    assert_eq!(editor.composer.cursor(), "h\u{e9}llo".len());
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::WordRight)));
    assert_eq!(editor.composer.cursor(), "h\u{e9}llo.a_b".len());
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::WordRight)));
    assert_eq!(editor.composer.cursor(), placeholder.end());
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::WordLeft)));
    assert_eq!(editor.composer.cursor(), placeholder.start());
}

#[test]
fn the_ends_of_a_line_and_the_ends_of_the_message_are_different_places() {
    let mut editor = editor("FIRST\nSECOND\nTHIRD");
    editor.composer.set_cursor("FIRST\nSEC".len());
    aim_at(&mut editor, 3);

    assert!(editor.move_cursor(MoveIntent::new(MoveKind::LineStart)));
    assert_eq!(editor.composer.cursor(), "FIRST\n".len());
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::LineEnd)));
    assert_eq!(editor.composer.cursor(), "FIRST\nSECOND".len());
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::DraftStart)));
    assert_eq!(editor.composer.cursor(), 0);
    assert!(editor.move_cursor(MoveIntent::new(MoveKind::DraftEnd)));
    assert_eq!(editor.composer.cursor(), editor.composer.len());

    aim_at(&mut editor, 7);
    assert!(!editor.move_cursor(MoveIntent::new(MoveKind::CharacterRight)));
    assert_eq!(
        editor.vertical.preferred_column(),
        None,
        "a press with nowhere to go still ends the walk down a column"
    );
}
