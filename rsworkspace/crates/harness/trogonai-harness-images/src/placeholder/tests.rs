use super::*;

#[test]
fn writes_canonical_placeholder_text() {
    assert_eq!(image_placeholder(1), "[Image #1]");
    assert_eq!(image_placeholder(42), "[Image #42]");

    let mut out = String::new();
    write_image_placeholder(&mut out, 42).expect("string writes cannot fail");
    assert_eq!(out, "[Image #42]");
}

#[test]
fn matches_well_formed_and_rejects_malformed() {
    let first = match_image_placeholder("[Image #7]", 0).expect("well formed");
    assert_eq!(first.id, 7);
    assert_eq!(first.length, 10);

    let offset = match_image_placeholder("prefix [Image #3] suffix", 7).expect("well formed");
    assert_eq!(offset.id, 3);
    assert_eq!(offset.length, 10);

    assert_eq!(match_image_placeholder("[Image #]", 0), None);
    assert_eq!(match_image_placeholder("[Image 1]", 0), None);
    assert_eq!(match_image_placeholder("[image #1]", 0), None);
    assert_eq!(match_image_placeholder("[Image #1", 0), None);
}

#[test]
fn rejects_out_of_range_and_overflowing_ids_without_trapping() {
    assert_eq!(match_image_placeholder("[Image #1]", usize::MAX), None);
    assert_eq!(match_image_placeholder("[Image #1]", "[Image #1]".len() - 2), None);
    assert_eq!(
        match_image_placeholder("[Image #999999999999999999999999999999999999999999999999999]", 0),
        None
    );
    assert_eq!(
        match_image_placeholder("[Image #999999999999999999999999999999999999999999999999999] after", 0),
        None
    );
}

#[test]
fn accepts_the_largest_representable_id() {
    assert_eq!(
        match_image_placeholder("[Image #999999999999999999999999999999999999999999]", 0),
        None
    );

    let maximum = image_placeholder(usize::MAX);
    assert_eq!(
        match_image_placeholder(&maximum, 0).map(|found| found.id),
        Some(usize::MAX)
    );
}

#[test]
fn finds_the_placeholder_around_a_cursor() {
    let text = "a [Image #2] b";
    for cursor in 3..=12 {
        assert_eq!(
            enclosing_image_placeholder(text, cursor),
            Some(ImagePlaceholderSpan {
                start: 2,
                end: 12,
                id: 2
            }),
            "cursor {cursor}"
        );
    }
    assert_eq!(enclosing_image_placeholder(text, 13), None);
    assert_eq!(enclosing_image_placeholder(text, 2), None);
    assert_eq!(enclosing_image_placeholder(text, 0), None);
    assert_eq!(enclosing_image_placeholder("no placeholder", 5), None);
}

#[test]
fn steps_over_a_token_in_both_directions() {
    let text = "a [Image #2] b";
    assert_eq!(
        image_placeholder_span_starting_at(text, 2),
        Some(ImagePlaceholderSpan {
            start: 2,
            end: 12,
            id: 2
        })
    );
    assert_eq!(image_placeholder_span_starting_at(text, 3), None);
    assert_eq!(image_placeholder_span_starting_at(text, text.len()), None);

    assert_eq!(
        image_placeholder_span_ending_at(text, 12),
        Some(ImagePlaceholderSpan {
            start: 2,
            end: 12,
            id: 2
        })
    );
    assert_eq!(image_placeholder_span_ending_at(text, 0), None);
    assert_eq!(image_placeholder_span_ending_at(text, 11), None);
    assert_eq!(image_placeholder_span_ending_at(text, text.len() + 1), None);
}

#[test]
fn a_bracket_that_is_not_a_placeholder_does_not_end_a_token() {
    assert_eq!(image_placeholder_span_ending_at("[not one]", 9), None);
}
