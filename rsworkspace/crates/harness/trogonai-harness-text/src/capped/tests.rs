use super::*;

#[test]
fn text_that_fits_is_kept_whole_and_says_so() {
    let capped = Capped::new("read_file", 64);
    assert_eq!(capped.text(), "read_file");
    assert_eq!(capped.total_bytes(), 9);
    assert!(!capped.was_clipped());
}

#[test]
fn a_clipped_value_still_reports_the_size_of_the_whole() {
    let capped = Capped::new(&"a".repeat(1400), 1200);
    assert_eq!(capped.text().len(), 1200);
    assert_eq!(capped.total_bytes(), 1400);
    assert_eq!(capped.dropped_bytes(), 200);
}

#[test]
fn a_character_straddling_the_ceiling_is_left_out_rather_than_halved() {
    let capped = Capped::new("aé", 2);
    assert_eq!(
        capped.text(),
        "a",
        "a byte cap must not retain only the first byte of `é`"
    );
    assert_eq!(capped.total_bytes(), 3);
}

#[test]
fn pieces_that_all_fit_come_out_as_the_text_they_spell() {
    let mut capping = Capping::to(64);
    capping.push("read");
    capping.push("_file");
    let capped = capping.finish();
    assert_eq!(capped.text(), "read_file");
    assert_eq!(capped.total_bytes(), 9);
    assert!(!capped.was_clipped());
}

#[test]
fn the_ceiling_holds_across_pieces_while_the_count_keeps_going() {
    let mut capping = Capping::to(4);
    capping.push("abc");
    capping.push("de");
    capping.push("fgh");
    let capped = capping.finish();
    assert_eq!(capped.text(), "abcd");
    assert_eq!(capped.total_bytes(), 8);
    assert_eq!(capped.dropped_bytes(), 4);
}

#[test]
fn a_piece_straddling_the_ceiling_is_left_out_rather_than_halved() {
    let mut capping = Capping::to(4);
    capping.push("abc");
    capping.push("\u{4e8c}xyz");
    let capped = capping.finish();
    assert_eq!(
        capped.text(),
        "abc",
        "a byte cap must keep every retained character complete"
    );
    assert_eq!(capped.total_bytes(), 9);
}

#[test]
fn a_stream_that_said_nothing_is_kept_apart_from_one_clipped_to_nothing() {
    assert!(Capping::to(8).finish().is_empty());
    let mut refused = Capping::to(0);
    refused.push("something");
    assert!(!refused.finish().is_empty());
}

#[test]
fn nothing_kept_is_not_the_same_as_nothing_to_keep() {
    assert!(Capped::empty().is_empty());
    let clipped_to_nothing = Capped::new("something", 0);
    assert!(clipped_to_nothing.text().is_empty());
    assert!(!clipped_to_nothing.is_empty());
}
