use super::*;

fn at(text: &str, index: usize) -> TextCursor<'_> {
    TextCursor::new(text, index)
}

fn find(text: &str, needle: &str) -> usize {
    text.find(needle).expect("the fixture contains the needle")
}

#[test]
fn a_cursor_steps_over_a_whole_drawn_character() {
    for (text, character) in [
        ("Ae\u{301}B", "e\u{301}"),
        ("A🇺🇸B", "🇺🇸"),
        ("A👍🏽B", "👍🏽"),
        ("A👨‍👩‍👧‍👦B", "👨‍👩‍👧‍👦"),
    ] {
        let past = 1 + character.len();
        assert_eq!(at(text, 1).next_character().at(), past, "{text}");
        assert_eq!(at(text, past).previous_character().at(), 1, "{text}");
    }
}

#[test]
fn a_cursor_steps_over_ascii_and_precomposed_text_one_character_at_a_time() {
    let text = "AéB";

    assert_eq!(at(text, 0).next_character().at(), 1);
    assert_eq!(at(text, 1).next_character().at(), 3);
    assert_eq!(at(text, 3).previous_character().at(), 1);
    assert_eq!(at(text, text.len()).previous_character().at(), 3);
    assert_eq!(at(text, 0).previous_character().at(), 0);
    assert_eq!(at(text, text.len() + 10).at(), text.len());
}

#[test]
fn a_control_byte_is_a_character_of_its_own() {
    let text = "A\n\u{301}\tB";

    assert_eq!(at(text, 0).next_character().at(), 1);
    assert_eq!(at(text, 1).next_character().at(), 2);
    assert_eq!(
        at(text, 2).next_character().at(),
        4,
        "a combining mark after a newline joins nothing, so it stands alone"
    );
    assert_eq!(at(text, 4).next_character().at(), 5);
    assert_eq!(at(text, 5).previous_character().at(), 4);
    assert_eq!(at(text, 4).previous_character().at(), 2);
    assert_eq!(at(text, 2).previous_character().at(), 1);
}

#[test]
fn word_motion_moves_over_whole_characters() {
    let text = "alpha beta gamma";

    assert_eq!(at(text, text.len()).previous_word().at(), 11);
    assert_eq!(at(text, 11).previous_word().at(), 6);
    assert_eq!(at(text, 0).next_word().at(), 5);
    assert_eq!(at(text, 5).next_word().at(), 10);
    assert_eq!(at(text, 11).next_word().at(), text.len());

    let unicode = "one e\u{301}lan 🇺🇸 flag";
    let flag = find(unicode, "🇺🇸");
    assert_eq!(
        at(unicode, "one e\u{301}lan".len()).next_word().at(),
        flag + "🇺🇸".len(),
        "a flag is a word character, and the whole flag is one character"
    );
    assert_eq!(at(unicode, flag).previous_word().at(), 4);
}

#[test]
fn deleting_a_word_forward_takes_the_separators_after_it() {
    let text = "alpha  beta gamma";

    assert_eq!(at(text, 0).word_deletion_end().at(), 7);
    assert_eq!(at(text, 5).word_deletion_end().at(), 7);
    assert_eq!(at(text, 7).word_deletion_end().at(), 12);
    assert_eq!(at(text, 12).word_deletion_end().at(), text.len());
    assert_eq!(at("alpha, beta", 0).word_deletion_end().at(), 7);
    assert_eq!(
        at("élan 🙂 next", 0).word_deletion_end().at(),
        "élan ".len(),
        "the separators stop at the emoji, which counts as a word character"
    );
}

#[test]
fn a_line_is_bounded_by_its_newlines() {
    let text = "alpha\nbeta\ngamma";

    assert_eq!(at(text, 5).line_start().at(), 0);
    assert_eq!(at(text, 8).line_start().at(), 6);
    assert_eq!(at(text, 6).line_end().at(), 10);
    assert_eq!(at(text, text.len() + 10).line_end().at(), text.len());
}

#[test]
fn paragraph_motion_crosses_blank_line_delimited_blocks() {
    let text = "alpha\nbeta\n \t\ngamma\ndelta\n\nlast";
    let gamma = find(text, "gamma");
    let last = find(text, "last");

    assert_eq!(at(text, "alpha\nbeta".len()).previous_paragraph().at(), 0);
    assert_eq!(at(text, gamma).previous_paragraph().at(), 0);
    assert_eq!(at(text, 0).next_paragraph().at(), gamma);
    assert_eq!(at(text, gamma).next_paragraph().at(), last);
    assert_eq!(at(text, last).next_paragraph().at(), text.len());
}

#[test]
fn a_token_never_reaches_past_the_start_of_its_line() {
    let text = "alpha\n  beta gamma";

    assert_eq!(at(text, text.len()).previous_token_in_line().at(), 13);
    assert_eq!(at(text, 13).previous_token_in_line().at(), 8);
    assert_eq!(
        at(text, 8).previous_token_in_line().at(),
        6,
        "the indentation is whitespace, and the line start is where it stops"
    );
    assert_eq!(
        at("one\te\u{301}lan", "one\te\u{301}lan".len())
            .previous_token_in_line()
            .at(),
        4
    );
}

#[test]
fn a_token_and_a_word_disagree_about_punctuation() {
    let text = "cd src/core/main.rs";

    assert_eq!(at(text, text.len()).previous_word().at(), find(text, "rs"));
    assert_eq!(
        at(text, text.len()).previous_token_in_line().at(),
        find(text, "src"),
        "a path is one thing to delete, not one thing per slash"
    );
}

#[test]
fn every_step_forward_lands_where_a_step_back_returns_from() {
    for text in ["", "ascii", "e\u{301}", "🇺🇸", "👍🏽", "👨‍👩‍👧‍👦", "\u{301}\u{302}x"] {
        let mut cursor = at(text, 0);
        while !cursor.is_at_end() {
            let next = cursor.next_character();
            assert!(next.at() > cursor.at(), "{text:?} made no progress");
            assert!(next.at() <= text.len());
            assert_eq!(next.previous_character().at(), cursor.at(), "{text:?}");
            cursor = next;
        }
        assert_eq!(cursor.at(), text.len());
    }
}

#[test]
fn an_offset_inside_a_character_sits_at_its_start() {
    let text = "aé";

    assert_eq!(at(text, 2).at(), 1);
    assert_eq!(at(text, 1).before(), "a");
    assert_eq!(at(text, 1).after(), "é");
}

#[test]
fn a_word_character_is_anything_a_name_can_hold() {
    for scalar in ['_', 'a', 'Z', '4', 'é', '書', '🙂'] {
        assert!(
            is_word_character(scalar),
            "{scalar} is past Latin-1, and everything past Latin-1 counts"
        );
    }
    for scalar in [' ', '-', '/', '.', '\n', '\u{a0}'] {
        assert!(!is_word_character(scalar), "{scalar:?}");
    }
}
