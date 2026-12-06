use super::render_markdown;

#[test]
fn preview_escapes_source_html_and_marks_media_without_fetching_it() {
    let rendered = render_markdown("<script>bad()</script>\n\n![Diagram](https://example.com/a?x=1&y=2)\n\n- [x] Done");
    assert!(rendered.contains("&lt;script&gt;bad()&lt;/script&gt;"));
    assert!(rendered.contains("<span data-media-ref=\"https://example.com/a?x=1&amp;y=2\">Diagram</span>"));
    assert!(rendered.contains("type=\"checkbox\""));
    assert!(!rendered.contains("<img"));
}
