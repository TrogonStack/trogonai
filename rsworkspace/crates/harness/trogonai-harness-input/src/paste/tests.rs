use super::*;

fn block(id: usize, text: &str, start: usize) -> PastedBlock {
    let placed = PastedBlock::new(PasteId::new(id), text, Span::empty());
    let placeholder = placed.placeholder();
    PastedBlock::new(
        PasteId::new(id),
        text,
        Span::new(start, start + placeholder.len()).expect("a forward span"),
    )
}

#[test]
fn a_paste_is_as_many_lines_as_it_has() {
    assert_eq!(count_lines(""), 0);
    assert_eq!(count_lines("foo"), 1);
    assert_eq!(count_lines("foo\n"), 1);
    assert_eq!(count_lines("foo\nbar"), 2);
    assert_eq!(count_lines("foo\nbar\n"), 2);
    assert_eq!(count_lines("a\nb\nc"), 3);
}

#[test]
fn one_line_is_a_line_and_the_rest_are_lines() {
    assert_eq!(
        PastedBlock::new(PasteId::new(1), "only", Span::empty()).placeholder(),
        "[Pasted text #1, 1 line]",
    );
    assert_eq!(
        PastedBlock::new(PasteId::new(42), "x\n".repeat(17), Span::empty()).placeholder(),
        "[Pasted text #42, 17 lines]",
    );
}

#[test]
fn the_threshold_is_counted_in_characters_and_not_in_bytes() {
    assert!(!should_use_placeholder("hello"));
    assert!(!should_use_placeholder(&"x".repeat(LARGE_PASTE_CHARACTER_THRESHOLD)));
    assert!(should_use_placeholder(&"x".repeat(LARGE_PASTE_CHARACTER_THRESHOLD + 1)));
    assert!(!should_use_placeholder(&"é".repeat(LARGE_PASTE_CHARACTER_THRESHOLD)));
    assert!(should_use_placeholder(&"é".repeat(LARGE_PASTE_CHARACTER_THRESHOLD + 1)));
}

#[test]
fn a_placeholder_is_replaced_by_what_it_stands_for() {
    let blocks: PastedBlocks = [block(1, "hello\nworld", "prefix ".len())].into_iter().collect();
    let text = "prefix [Pasted text #1, 2 lines] suffix";

    let expanded = blocks.expand(text);
    assert_eq!(expanded, "prefix hello\nworld suffix");
    assert!(matches!(expanded, Cow::Owned(_)));
    assert_eq!(blocks.expanded_len(text), Some(expanded.len()));
}

#[test]
fn text_with_nothing_to_replace_is_not_copied() {
    let blocks = PastedBlocks::new();
    let expanded = blocks.expand("nothing to replace");

    assert_eq!(expanded, "nothing to replace");
    assert!(matches!(expanded, Cow::Borrowed(_)));
    assert_eq!(blocks.expanded_len("nothing to replace"), Some(18));
}

#[test]
fn a_placeholder_for_a_paste_nobody_holds_is_left_as_written() {
    let text = "before [Pasted text #9, 4 lines] [Pasted text #1, 1 line]";
    let blocks: PastedBlocks = [block(1, "X", "before [Pasted text #9, 4 lines] ".len())]
        .into_iter()
        .collect();

    assert_eq!(blocks.expand(text), "before [Pasted text #9, 4 lines] X",);
}

#[test]
fn the_same_words_typed_by_hand_are_sent_as_typed() {
    let registered = "[Pasted text #1, 1 line]";
    let text = format!("{registered} typed [Pasted text #1, 999 lines]");
    let blocks: PastedBlocks = [block(1, "original", 0)].into_iter().collect();

    assert_eq!(blocks.expand(&text), "original typed [Pasted text #1, 999 lines]",);
}

#[test]
fn a_length_is_counted_without_building_the_text() {
    let placeholder = "[Pasted text #1, 1 line]";
    let text = format!("ab{placeholder}cd");
    let blocks: PastedBlocks = [block(1, "expanded", 2)].into_iter().collect();
    let inside = Span::new(2, 2 + placeholder.len()).expect("a forward span");

    assert_eq!(blocks.expanded_len(&text), Some("abexpandedcd".len()));
    assert_eq!(blocks.expanded_range_len(&text, inside), Some("expanded".len()),);
    assert_eq!(blocks.expand_range(&text, inside).as_deref(), Some("expanded"),);
}

#[test]
fn a_placeholder_reaching_past_the_range_is_left_alone_in_it() {
    let placeholder = "[Pasted text #1, 1 line]";
    let text = format!("ab{placeholder}cd");
    let blocks: PastedBlocks = [block(1, "expanded", 2)].into_iter().collect();
    let cut = Span::new(0, text.len() - 3).expect("a forward span");

    assert_eq!(blocks.expanded_range_len(&text, cut), Some(cut.len()));
    assert_eq!(
        blocks.expand_range(&text, cut).as_deref(),
        Some(&text[..text.len() - 3]),
    );
}

#[test]
fn a_range_that_is_not_there_expands_to_nothing_at_all() {
    let blocks: PastedBlocks = [block(1, "expanded", 2)].into_iter().collect();
    let text = "ab[Pasted text #1, 1 line]cd";
    let past_the_end = Span::new(0, text.len() + 1).expect("a forward span");
    let mid_character = Span::new(0, 1).expect("a forward span");

    assert_eq!(blocks.expand_range(text, past_the_end), None);
    assert_eq!(blocks.expanded_range_len(text, past_the_end), None);
    assert_eq!(blocks.expand_range("é", mid_character), None);
    assert_eq!(blocks.expanded_range_len("é", mid_character), None);
}

#[test]
fn an_offset_inside_a_placeholder_names_nowhere_in_the_expanded_text() {
    let text = "ab[Pasted text #1, 1 line]cd";
    let blocks: PastedBlocks = [block(1, "expanded", 2)].into_iter().collect();

    assert_eq!(blocks.project_offset(text, 0), Some(0));
    assert_eq!(blocks.project_offset(text, 2), Some(2));
    assert_eq!(blocks.project_offset(text, 3), None);
    assert_eq!(blocks.project_offset(text, 25), None);
    assert_eq!(blocks.project_offset(text, 26), Some("abexpanded".len()));
    assert_eq!(blocks.project_offset(text, 28), Some("abexpandedcd".len()));
    assert_eq!(blocks.project_offset(text, 29), None);
}

#[test]
fn a_placeholder_is_found_only_where_it_begins() {
    let text = "ab[Pasted text #1, 1 line]cd";
    let blocks: PastedBlocks = [block(1, "expanded", 2)].into_iter().collect();

    let found = blocks.placeholder_at(text, 2).expect("a placeholder");
    assert_eq!(found.id(), PasteId::new(1));
    assert_eq!(found.span(), Span::new(2, 26).expect("a forward span"));
    assert_eq!(blocks.placeholder_at(text, 3), None);
    assert_eq!(blocks.placeholder_at(text, 0), None);
}

#[test]
fn a_paste_whose_placeholder_was_typed_over_is_not_expanded() {
    let text = "ab[Pasted text #1, 4 lines]cd";
    let blocks: PastedBlocks = [block(1, "expanded", 2)].into_iter().collect();

    assert!(matches!(blocks.expand(text), Cow::Borrowed(_)));
    assert_eq!(blocks.expanded_len(text), Some(text.len()));
    assert_eq!(blocks.project_offset(text, 28), Some(28));
}

#[test]
fn a_paste_that_lost_its_placeholder_does_not_hide_the_one_beside_it() {
    let text = "[Pasted text #2, 1 line]";
    let blocks: PastedBlocks = [
        PastedBlock::new(PasteId::new(1), "wiped", Span::empty()),
        block(2, "still here", 0),
    ]
    .into_iter()
    .collect();

    assert_eq!(blocks.expand(text), "still here");
    assert_eq!(blocks.len(), 2);
}

#[test]
fn the_pastes_stay_in_the_order_their_placeholders_appear() {
    let mut blocks = PastedBlocks::new();
    blocks.register(block(1, "last", 40));
    blocks.register(block(2, "first", 0));
    blocks.register(block(3, "middle", 20));

    let ids: Vec<usize> = blocks.blocks().iter().map(|held| held.id().number()).collect();
    assert_eq!(ids, vec![2, 3, 1]);
    assert!(!blocks.is_empty());

    blocks.clear();
    assert!(blocks.is_empty());
}

#[test]
fn a_placeholder_that_was_pushed_along_is_still_found_where_it_landed() {
    let text = "xy[Pasted text #1, 1 line]";
    let mut blocks: PastedBlocks = [block(1, "expanded", 0)].into_iter().collect();
    assert!(matches!(blocks.expand(text), Cow::Borrowed(_)));

    let moved = blocks.blocks()[0]
        .span()
        .after_insert(0, 2)
        .expect("a span the insert did not destroy");
    blocks.blocks_mut()[0].move_to(moved);

    assert_eq!(blocks.expand(text), "xyexpanded");
}
