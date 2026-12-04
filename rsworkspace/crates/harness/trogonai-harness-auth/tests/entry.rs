//! Typing a credential into a field that has to forget it afterwards.

use trogonai_harness_auth::{ApiKeyEntry, Keystroke, MAX_API_KEY_ENTRY_BYTES, MAX_API_KEY_MASK_GLYPHS};

fn typed(text: &str) -> ApiKeyEntry {
    let mut entry = ApiKeyEntry::new();
    for byte in text.bytes() {
        entry.push(byte);
    }
    entry
}

#[test]
fn what_was_typed_is_what_is_handed_over() {
    let mut entry = typed("vck_live_abc");

    assert_eq!(entry.take().expose(), b"vck_live_abc");
}

#[test]
fn a_field_nobody_typed_into_holds_nothing() {
    let entry = ApiKeyEntry::new();

    assert!(entry.is_empty());
    assert_eq!(entry.len(), 0);
    assert_eq!(entry.mask_count(), 0);
}

#[test]
fn a_key_press_the_field_cannot_use_is_still_meant_for_the_field() {
    let mut entry = typed("abc");

    assert_eq!(entry.push(0x1b), Keystroke::Ignored);
    assert_eq!(entry.push(0x7f), Keystroke::Ignored);
    assert_eq!(entry.push(b'\n'), Keystroke::Ignored);
    assert_eq!(entry.take().expose(), b"abc");
}

#[test]
fn a_key_that_is_not_text_is_still_a_key() {
    let mut entry = ApiKeyEntry::new();

    assert_eq!(entry.push(0xc3), Keystroke::Accepted);
    assert_eq!(entry.push(0xa9), Keystroke::Accepted);
    assert_eq!(entry.take().expose(), &[0xc3, 0xa9]);
}

#[test]
fn typing_past_the_ceiling_changes_nothing_and_loses_nothing() {
    let mut entry = typed(&"k".repeat(MAX_API_KEY_ENTRY_BYTES));

    assert_eq!(entry.push(b'k'), Keystroke::Ignored);
    assert_eq!(entry.len(), MAX_API_KEY_ENTRY_BYTES);
}

#[test]
fn a_key_that_arrives_a_byte_at_a_time_never_outgrows_its_buffer() {
    let mut entry = ApiKeyEntry::new();
    entry.push(b'k');
    let key = entry.take();

    assert_eq!(key.capacity(), MAX_API_KEY_ENTRY_BYTES);
    assert_eq!(key.len(), 1);
}

#[test]
fn a_field_nobody_typed_into_holds_no_buffer_to_scrub() {
    let mut entry = ApiKeyEntry::new();

    assert_eq!(entry.take().capacity(), 0);
}

#[test]
fn deleting_undoes_one_press_of_one_key() {
    let mut entry = typed("abc");

    assert_eq!(entry.delete(), Keystroke::Accepted);
    assert_eq!(entry.take().expose(), b"ab");
}

#[test]
fn deleting_a_key_that_was_not_text_undoes_one_press_and_not_one_character() {
    let mut entry = ApiKeyEntry::new();
    entry.push(0xc3);
    entry.push(0xa9);

    entry.delete();

    assert_eq!(entry.take().expose(), &[0xc3]);
}

#[test]
fn deleting_from_an_empty_field_does_nothing() {
    let mut entry = ApiKeyEntry::new();

    assert_eq!(entry.delete(), Keystroke::Ignored);
    assert!(entry.is_empty());
}

#[test]
fn a_short_key_is_masked_by_its_length() {
    assert_eq!(typed("abcd").mask_count(), 4);
}

#[test]
fn a_long_key_is_not_measurable_from_the_screen() {
    let short = typed(&"k".repeat(MAX_API_KEY_MASK_GLYPHS + 1));
    let long = typed(&"k".repeat(MAX_API_KEY_MASK_GLYPHS + 400));

    assert_eq!(short.mask_count(), MAX_API_KEY_MASK_GLYPHS);
    assert_eq!(long.mask_count(), MAX_API_KEY_MASK_GLYPHS);
}

#[test]
fn handing_the_key_over_leaves_the_field_with_nothing_to_hand_over_twice() {
    let mut entry = typed("secret");

    assert_eq!(entry.take().expose(), b"secret");
    assert!(entry.is_empty());
    assert_eq!(entry.take().expose(), b"");
}

#[test]
fn a_field_that_was_cleared_gives_up_its_buffer_and_not_just_its_length() {
    let mut entry = typed("secret");

    entry.clear();

    assert!(entry.is_empty());
    assert_eq!(entry.take().capacity(), 0);
}

#[test]
fn a_field_says_how_much_was_typed_and_none_of_it() {
    let entry = typed("vck_live_abc");

    assert_eq!(
        format!("{entry:?}"),
        "ApiKeyEntry { key: SecretBytes(12 bytes redacted) }"
    );
}
