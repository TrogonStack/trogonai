use super::*;

#[test]
fn bold_conversion() {
    assert_eq!(markdown_to_mrkdwn("**hello**"), "*hello*");
}

#[test]
fn italic_conversion() {
    assert_eq!(markdown_to_mrkdwn("*hello*"), "_hello_");
}

#[test]
fn link_conversion() {
    assert_eq!(
        markdown_to_mrkdwn("[text](https://example.com)"),
        "<https://example.com|text>"
    );
}

#[test]
fn heading_conversion() {
    assert_eq!(markdown_to_mrkdwn("# Hello"), "*Hello*");
    assert_eq!(markdown_to_mrkdwn("## World"), "*World*");
}

#[test]
fn code_preserved() {
    assert_eq!(markdown_to_mrkdwn("`code`"), "`code`");
    assert_eq!(markdown_to_mrkdwn("```block```"), "```block```");
}

#[test]
fn chunk_text_splits_correctly() {
    let text = "line1\nline2\nline3";
    let chunks = chunk_text(text, 12, true);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0], "line1\nline2\n");
    assert_eq!(chunks[1], "line3");
}

#[test]
fn chunk_text_short_text() {
    let chunks = chunk_text("hello", 100, true);
    assert_eq!(chunks, vec!["hello"]);
}

#[test]
fn chunk_text_empty() {
    let chunks = chunk_text("", 100, true);
    assert!(chunks.is_empty());
}

#[test]
fn bold_and_italic_in_same_string() {
    assert_eq!(markdown_to_mrkdwn("**bold** and *italic*"), "*bold* and _italic_");
}

#[test]
fn heading_only_at_start_of_line() {
    assert_eq!(markdown_to_mrkdwn("text\n## Heading\nmore"), "text\n*Heading*\nmore");
}

#[test]
fn heading_h3_converts() {
    assert_eq!(markdown_to_mrkdwn("### Title"), "*Title*");
}

#[test]
fn unmatched_bold_passes_through() {
    assert_eq!(markdown_to_mrkdwn("**no close"), "**no close");
}

#[test]
fn unmatched_italic_passes_through() {
    assert_eq!(markdown_to_mrkdwn("*no close"), "*no close");
}

#[test]
fn code_block_not_converted() {
    assert_eq!(markdown_to_mrkdwn("```**bold**```"), "```**bold**```");
}

#[test]
fn link_with_bold_text() {
    assert_eq!(
        markdown_to_mrkdwn("[**click**](https://example.com)"),
        "<https://example.com|**click**>"
    );
}

#[test]
fn multiple_links() {
    assert_eq!(
        markdown_to_mrkdwn("[a](https://a.com) and [b](https://b.com)"),
        "<https://a.com|a> and <https://b.com|b>"
    );
}

#[test]
fn empty_string_unchanged() {
    assert_eq!(markdown_to_mrkdwn(""), "");
}

#[test]
fn plain_text_unchanged() {
    assert_eq!(markdown_to_mrkdwn("hello world"), "hello world");
}

#[test]
fn chunk_text_zero_limit_returns_empty() {
    let chunks = chunk_text("hello", 0, true);
    assert_eq!(chunks, Vec::<String>::new());
}

#[test]
fn chunk_text_no_newline_hard_split() {
    let chunks = chunk_text("abcdefgh", 4, false);
    assert_eq!(chunks, vec!["abcd", "efgh"]);
}

#[test]
fn chunk_text_prefers_newline_break() {
    // slice is "abc\nde" (6 chars), rfind('\n') = 3, break_pos = 4
    // first chunk = "abc\n", remaining = "defgh"
    let chunks = chunk_text("abc\ndefgh", 6, true);
    assert_eq!(chunks, vec!["abc\n", "defgh"]);
}

#[test]
fn chunk_text_exact_limit_no_split() {
    let chunks = chunk_text("hello", 5, true);
    assert_eq!(chunks, vec!["hello"]);
}

// --- New tests for Change 1: HTML entity escaping ---

#[test]
fn entity_escaping_ampersand() {
    assert_eq!(markdown_to_mrkdwn("a & b"), "a &amp; b");
}

#[test]
fn entity_escaping_less_than() {
    assert_eq!(markdown_to_mrkdwn("a < b"), "a &lt; b");
}

#[test]
fn entity_escaping_greater_than() {
    assert_eq!(markdown_to_mrkdwn("a > b"), "a &gt; b");
}

#[test]
fn entity_escaping_in_bold() {
    assert_eq!(markdown_to_mrkdwn("**a & b**"), "*a &amp; b*");
}

#[test]
fn entity_escaping_in_heading() {
    assert_eq!(markdown_to_mrkdwn("# a > b"), "*a &gt; b*");
}

#[test]
fn code_block_not_escaped() {
    // Raw code should not have entities escaped
    assert_eq!(markdown_to_mrkdwn("```a < b```"), "```a < b```");
}

#[test]
fn inline_code_not_escaped() {
    assert_eq!(markdown_to_mrkdwn("`a < b`"), "`a < b`");
}

// --- New tests for Change 2: Strikethrough support ---

#[test]
fn strikethrough_conversion() {
    assert_eq!(markdown_to_mrkdwn("~~hello~~"), "~hello~");
}

#[test]
fn strikethrough_with_escaping() {
    assert_eq!(markdown_to_mrkdwn("~~a & b~~"), "~a &amp; b~");
}

#[test]
fn unmatched_strikethrough_passes_through() {
    // ~~ with no closing stays as-is (falls through char by char)
    // This behavior: first char is '~' but not ~~, so it passes through.
    // "~~no close" — starts with ~~, no closing ~~, falls through.
    // The fallthrough will output "~~no close" unchanged (each char separately).
    assert_eq!(markdown_to_mrkdwn("~~no close"), "~~no close");
}

// --- New tests for Change 3: Paragraph-aware chunk splitting ---

#[test]
fn chunk_text_prefers_paragraph_break() {
    // "para1\n\npara2abc" with limit 14: slice is "para1\n\npara2ab" (14 chars)
    // rfind("\n\n") at pos 5, break_pos = 7
    // chunk[0] = "para1\n\n", remaining = "para2abc"
    let chunks = chunk_text("para1\n\npara2abc", 14, true);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0], "para1\n\n");
    assert_eq!(chunks[1], "para2abc");
}

#[test]
fn link_url_not_escaped() {
    // URL part of link must NOT have & escaped (it's a URL)
    let result = markdown_to_mrkdwn("[click](https://a.com/q?a=1&b=2)");
    assert_eq!(result, "<https://a.com/q?a=1&b=2|click>");
}
#[test]
fn blockquote_at_line_start_preserved() {
    assert_eq!(markdown_to_mrkdwn("> hello world"), "> hello world");
}

#[test]
fn blockquote_mid_line_still_escaped() {
    // > not at line start must still be escaped
    assert_eq!(markdown_to_mrkdwn("text > more"), "text &gt; more");
}

#[test]
fn blockquote_content_entities_escaped() {
    // Content inside a blockquote gets entity-escaped
    assert_eq!(markdown_to_mrkdwn("> a & b"), "> a &amp; b");
}

#[test]
fn blockquote_after_newline() {
    assert_eq!(markdown_to_mrkdwn("line\n> quote"), "line\n> quote");
}

#[test]
fn blockquote_with_bold_inside() {
    assert_eq!(markdown_to_mrkdwn("> **bold**"), "> *bold*");
}
