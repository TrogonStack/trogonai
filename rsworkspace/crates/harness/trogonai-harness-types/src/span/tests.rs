use super::*;

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a forward range")
}

#[test]
fn entity_spans_shift_only_for_edits_outside_their_contents() {
    let entity = span(4, 10);

    assert_eq!(entity.after_insert(4, 2), Some(span(6, 12)));
    assert_eq!(entity.after_insert(10, 2), Some(entity));
    assert_eq!(entity.after_insert(7, 2), None);

    assert_eq!(entity.after_delete(span(1, 3)), Some(span(2, 8)));
    assert_eq!(entity.after_delete(span(10, 12)), Some(entity));
    assert_eq!(entity.after_delete(span(3, 5)), None);
    assert_eq!(entity.after_delete(span(5, 7)), None);
}

#[test]
fn entity_span_relationship_helpers_use_half_open_ranges() {
    let entity = span(4, 10);

    assert!(entity.marks_text_in(10));
    assert!(!entity.marks_text_in(9));
    assert!(!entity.contains(4));
    assert!(entity.contains(5));
    assert!(!entity.contains(10));
    assert!(entity.overlaps(span(9, 12)));
    assert!(!entity.overlaps(span(10, 12)));
    assert!(entity.contains_span(span(5, 9)));
}

#[test]
fn an_edit_that_moves_nothing_leaves_the_entity_exactly_where_it_was() {
    let entity = span(4, 10);

    assert_eq!(
        entity.after_insert(7, 0),
        Some(entity),
        "an insertion of nothing lands inside without disturbing anything"
    );
    assert_eq!(entity.after_delete(span(7, 7)), Some(entity));
    assert_eq!(entity.after_delete(Span::empty()), Some(entity));
}

#[test]
fn an_entity_pushed_past_the_end_of_addressable_text_is_lost_rather_than_wrapped() {
    let entity = span(4, 10);
    assert_eq!(entity.after_insert(0, usize::MAX), None);
}

#[test]
fn a_range_that_ends_before_it_starts_is_not_a_range() {
    assert_eq!(Span::new(10, 4), None);

    let touching = Span::new(4, 4).expect("a range may cover nothing");
    assert!(touching.is_empty());
    assert!(
        !touching.marks_text_in(usize::MAX),
        "it sits in the text without marking any of it"
    );
    assert_eq!(Span::empty(), Span::default());
}

#[test]
fn a_placeholder_knows_which_image_it_stands_for_without_being_a_number() {
    let token = ImageToken {
        span: span(0, "[Image #1]".len()),
        id: ImageId::new(1),
    };
    assert_eq!(token.id.get(), 1);
    assert!(token.span.marks_text_in("[Image #1]".len()));
}
