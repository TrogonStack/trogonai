use super::render_markdown;

#[test]
fn preview_escapes_source_html_and_marks_media_without_fetching_it() {
    let rendered = render_markdown("<script>bad()</script>\n\n![Diagram](https://example.com/a?x=1&y=2)\n\n- [x] Done");
    assert!(rendered.contains("&lt;script&gt;bad()&lt;/script&gt;"));
    assert!(rendered.contains("<span data-media-ref=\"https://example.com/a?x=1&amp;y=2\">Diagram</span>"));
    assert!(rendered.contains("type=\"checkbox\""));
    assert!(!rendered.contains("<img"));
}

// The Console renders Markdown in the browser and proves it keeps what the Board page kept of this
// renderer's output over these fixtures, so the fixtures must stay this renderer's exact output.
#[test]
fn rendering_matches_the_console_markdown_parity_fixtures() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../../../tsworkspace/apps/console/src/features/board/markdown/server-parity.json"
    ))
    .expect("parity fixtures are JSON");
    assert!(!fixtures.is_empty());
    for fixture in fixtures {
        let name = fixture["name"].as_str().expect("fixture name");
        let source = fixture["source"].as_str().expect("fixture source");
        let html = fixture["html"].as_str().expect("fixture html");
        assert_eq!(render_markdown(source), html, "fixture {name}");
    }
}
