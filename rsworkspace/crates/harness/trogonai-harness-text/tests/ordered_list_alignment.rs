//! Ordered-list padding keeps nested content with the item that owns it.

use trogonai_harness_text::markdown_stream::MarkdownProcessor;

fn render(source: &str) -> String {
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    processor.push(source, &mut out).unwrap();
    processor.flush(&mut out).unwrap();
    out
}

#[test]
fn ordered_markers_align_through_three_digits_without_changing_the_number() {
    assert_eq!(
        render("9. nine\n10) ten\n100. hundred\n1000. thousand\n"),
        "  \x1b[2m9.\x1b[22m nine\n \x1b[2m10)\x1b[22m ten\n\x1b[2m100.\x1b[22m hundred\n\x1b[2m1000.\x1b[22m thousand\n"
    );
}

#[test]
fn nested_items_and_continuations_follow_their_parent_padding() {
    let source = "1. parent\n   - child\n   continuation\n\n   1. nested\n      - grandchild\nafter\n   prose\n";
    let expected = "  \x1b[2m1.\x1b[22m parent\n     \x1b[2m• \x1b[22mchild\n     continuation\n\n       \x1b[2m1.\x1b[22m nested\n          \x1b[2m• \x1b[22mgrandchild\nafter\n   prose\n";
    assert_eq!(render(source), expected);
    for split in source.char_indices().map(|(index, _)| index) {
        let mut processor = MarkdownProcessor::default();
        let mut out = String::new();
        processor.push(&source[..split], &mut out).unwrap();
        processor.push(&source[split..], &mut out).unwrap();
        processor.flush(&mut out).unwrap();
        assert_eq!(out, expected, "split at {split}");
    }
}

#[test]
fn quote_markers_keep_their_source_alignment_and_flush_closes_the_list() {
    assert_eq!(
        render("> 9. nine\n> 10. ten\n"),
        "\x1b[2m│ \x1b[22m\x1b[2m9.\x1b[22m nine\n\x1b[2m│ \x1b[22m\x1b[2m10.\x1b[22m ten\n"
    );
    let mut processor = MarkdownProcessor::default();
    let mut out = String::new();
    processor.push("1. item\n", &mut out).unwrap();
    processor.flush(&mut out).unwrap();
    processor.push("   prose\n", &mut out).unwrap();
    processor.flush(&mut out).unwrap();
    assert_eq!(out, "  \x1b[2m1.\x1b[22m item\n   prose\n");
}

#[test]
fn top_level_blocks_close_list_indentation_but_nested_fences_retain_it() {
    for block in ["```\ncode\n```\n", "|a|\n|---|\n|b|\n"] {
        let out = render(&format!("1. item\n{block}   prose\n"));
        assert!(out.contains("\n   prose\n"), "{out:?}");
        assert!(!out.contains("\n     prose\n"), "{out:?}");
    }
    assert_eq!(
        render("1. item\n   ```\n   code\n   ```\n   prose\n"),
        "  \x1b[2m1.\x1b[22m item\n\x1b[2m│ \x1b[22mcode\n     prose\n"
    );
}
