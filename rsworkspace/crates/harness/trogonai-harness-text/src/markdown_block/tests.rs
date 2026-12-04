use super::*;

#[test]
fn a_fence_is_three_of_one_character_and_carries_the_language() {
    let fence = parse_code_fence("```rust extra").expect("three backticks fence a block");

    assert_eq!(fence.marker, FenceMarker::Backtick);
    assert_eq!(fence.run, 3);
    assert_eq!(code_fence_language("```rust extra"), "rust");
    assert_eq!(
        parse_code_fence("~~~").expect("tildes fence too").marker,
        FenceMarker::Tilde
    );
    assert_eq!(code_fence_language("```"), "");
}

#[test]
fn a_fence_may_be_indented_and_longer_than_three() {
    let fence = parse_code_fence("   ````md").expect("indented four-backtick fence");
    assert_eq!(fence.indent, 3);
    assert_eq!(fence.run, 4);
    assert_eq!(code_fence_language("````md"), "md");
    assert_eq!(code_fence_language("```   zig extra"), "zig");
}

#[test]
fn a_closing_fence_needs_matching_marker_length_and_nothing_after_it() {
    let open = CodeFence {
        marker: FenceMarker::Backtick,
        run: 4,
        indent: 0,
    };
    assert!(closes_code_fence("````", open));
    assert!(closes_code_fence("`````  ", open));
    assert!(!closes_code_fence("```", open));
    assert!(!closes_code_fence("~~~~", open));
    assert!(!closes_code_fence("```` trailing", open));
}

#[test]
fn fence_indent_is_stripped_from_code_lines() {
    assert_eq!(strip_fence_indent("   ls -la", 3), "ls -la");
    assert_eq!(strip_fence_indent("\tcode", 1), "code");
}

#[test]
fn two_of_a_character_or_a_mixed_run_fences_nothing() {
    assert!(parse_code_fence("``").is_none());
    assert!(parse_code_fence("``~").is_none());
    assert!(parse_code_fence("---").is_none());
    assert!(parse_code_fence("").is_none());
}

#[test]
fn a_code_line_is_indented_by_one_tab_or_four_spaces() {
    assert_eq!(deindent_code_line("\tcode"), Some("code"));
    assert_eq!(deindent_code_line("    code"), Some("code"));
    assert_eq!(deindent_code_line("     code"), Some(" code"));
    assert_eq!(deindent_code_line("   code"), None);
    assert_eq!(deindent_code_line(""), None);
}

#[test]
fn a_heading_is_up_to_six_markers_and_then_a_space() {
    let heading = parse_atx_heading("### Title").expect("three markers");

    assert_eq!(heading.level, HeadingLevel::Three);
    assert_eq!(heading.level.depth(), 3);
    assert_eq!(heading.content, "Title");
    assert_eq!(
        parse_atx_heading("###### Deep").expect("six markers").level,
        HeadingLevel::Six
    );
}

#[test]
fn a_seventh_marker_is_not_a_heading_and_neither_is_a_marker_with_no_space() {
    assert!(parse_atx_heading("####### Too deep").is_none());
    assert!(parse_atx_heading("#Title").is_none());
    assert!(parse_atx_heading("#").is_none());
    assert!(parse_atx_heading("Title").is_none());
}

#[test]
fn an_underline_of_one_character_says_which_heading_it_makes() {
    assert_eq!(parse_setext_underline("==="), Some(HeadingLevel::One));
    assert_eq!(parse_setext_underline(" -- "), Some(HeadingLevel::Two));
    assert_eq!(parse_setext_underline("=-="), None);
    assert_eq!(parse_setext_underline("   "), None);
    assert_eq!(parse_setext_underline(""), None);
}

#[test]
fn a_line_that_opens_a_block_of_its_own_is_not_underlined_into_a_heading() {
    assert!(is_setext_candidate("Just a paragraph"));
    assert!(!is_setext_candidate("# Heading"));
    assert!(!is_setext_candidate("> quoted"));
    assert!(!is_setext_candidate("- item"));
    assert!(!is_setext_candidate("1. item"));
    assert!(!is_setext_candidate("```"));
    assert!(!is_setext_candidate("a | b"));
    assert!(!is_setext_candidate("---"));
    assert!(!is_setext_candidate(" indented"));
    assert!(!is_setext_candidate(": definition"));
    assert!(!is_setext_candidate(""));
}

#[test]
fn a_definition_needs_a_marker_a_space_and_something_after_it() {
    assert_eq!(definition_body(": what it means"), Some("what it means"));
    assert_eq!(definition_body(":no space"), None);
    assert_eq!(definition_body(":   "), None);
    assert_eq!(definition_body(":"), None);
    assert_eq!(definition_body("not a definition"), None);
}

#[test]
fn a_footnote_definition_is_a_label_a_colon_and_a_body() {
    let footnote = parse_footnote_definition("[^note]: the body").expect("a definition");

    assert_eq!(footnote.label, "note");
    assert_eq!(footnote.body, "the body");
}

#[test]
fn a_footnote_with_no_label_or_no_body_defines_nothing() {
    assert!(parse_footnote_definition("[^]: body").is_none());
    assert!(parse_footnote_definition("[^note]:   ").is_none());
    assert!(parse_footnote_definition("[^note] body").is_none());
    assert!(parse_footnote_definition("[note]: body").is_none());
}

#[test]
fn a_footnote_carries_on_under_a_tab_or_two_spaces() {
    assert_eq!(footnote_continuation_body("\tmore"), Some("more"));
    assert_eq!(footnote_continuation_body("  more"), Some("more"));
    assert_eq!(footnote_continuation_body(" more"), None);
}

#[test]
fn a_quote_counts_the_markers_that_are_followed_by_a_space() {
    let quote = parse_blockquote("  > > deep").expect("two levels");

    assert_eq!(quote.indent, "  ");
    assert_eq!(quote.depth, 2);
    assert_eq!(quote.content, "deep");
    assert_eq!(quote.prefix(), BlockquotePrefix { indent: 2, depth: 2 });
}

#[test]
fn a_marker_with_no_space_after_it_quotes_nothing() {
    assert!(parse_blockquote(">>").is_none());
    assert!(parse_blockquote(">quoted").is_none());
    assert!(parse_blockquote("no marker").is_none());
    assert!(parse_blockquote("   ").is_none());
}

#[test]
fn a_marker_alone_on_its_line_is_an_empty_quote() {
    let quote = parse_blockquote(">").expect("one level");

    assert_eq!(quote.depth, 1);
    assert_eq!(quote.content, "");
}

#[test]
fn a_plain_line_carries_on_the_quote_above_it() {
    assert!(is_lazy_blockquote_continuation("still quoted"));
    assert!(!is_lazy_blockquote_continuation("   "));
    assert!(!is_lazy_blockquote_continuation("> already quoted"));
    assert!(!is_lazy_blockquote_continuation("# heading"));
    assert!(!is_lazy_blockquote_continuation("  ```"));
    assert!(!is_lazy_blockquote_continuation("***"));
}

#[test]
fn a_bulleted_item_keeps_the_indentation_that_says_how_deep_it_is() {
    let item = parse_unordered_item("  - deeper").expect("a bulleted item");

    assert_eq!(item.indent, "  ");
    assert_eq!(item.content, "deeper");
    assert_eq!(
        parse_unordered_item("* starred").expect("a star bullets too").content,
        "starred"
    );
    assert!(parse_unordered_item("-nospace").is_none());
    assert!(parse_unordered_item("-").is_none());
}

#[test]
fn a_numbered_item_keeps_the_number_it_was_written_with() {
    let item = parse_ordered_item(" 7. seventh").expect("a numbered item");

    assert_eq!(item.indent, " ");
    assert_eq!(item.marker, "7.");
    assert_eq!(item.content, "seventh");
    assert!(parse_ordered_item("7.no space").is_none());
    assert!(parse_ordered_item(". no number").is_none());
}

#[test]
fn a_checkbox_says_whether_it_is_ticked() {
    assert_eq!(
        parse_task_item("[x] done"),
        Some(TaskItem {
            completed: true,
            has_separator: true,
            content: "done"
        })
    );
    assert_eq!(
        parse_task_item("[ ] pending"),
        Some(TaskItem {
            completed: false,
            has_separator: true,
            content: "pending"
        })
    );
    assert_eq!(
        parse_task_item("[X]"),
        Some(TaskItem {
            completed: true,
            has_separator: false,
            content: ""
        })
    );
}

#[test]
fn a_box_with_no_space_after_it_is_not_a_checkbox() {
    assert!(parse_task_item("[x]done").is_none());
    assert!(parse_task_item("[?] unknown").is_none());
    assert!(parse_task_item("[x").is_none());
}

#[test]
fn a_rule_is_three_or_more_of_one_character_and_spaces() {
    assert!(is_horizontal_rule("---"));
    assert!(is_horizontal_rule("  * * *  "));
    assert!(is_horizontal_rule("___"));
    assert!(!is_horizontal_rule("--"));
    assert!(!is_horizontal_rule("-*-"));
    assert!(!is_horizontal_rule("--- text"));
}

#[test]
fn an_escaped_pipe_is_not_a_column_boundary() {
    assert!(is_pipe_line("a | b"));
    assert!(!is_pipe_line(r"a \| b"));
    assert!(is_pipe_line(r"a \\| b"));
    assert!(!is_pipe_line("no pipes"));
    assert!(!is_pipe_line(""));
}

#[test]
fn a_table_is_a_header_and_the_separator_under_it() {
    assert!(is_table("a | b\n--- | ---\n1 | 2"));
    assert!(is_table("a | b\n:--- | ---:"));
    assert!(!is_table("a | b\n1 | 2"));
    assert!(!is_table("a | b"));
    assert!(
        !is_table("intro\na | b\n--- | ---"),
        "the separator has to be the second line"
    );
}

#[test]
fn a_separator_needs_both_a_dash_and_a_pipe() {
    assert!(!is_table("a | b\n-----"), "no pipe in the separator");
    assert!(!is_table("a | b\n| | |"), "no dash in the separator");
}
