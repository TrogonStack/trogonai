use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
    routing::post,
};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};

pub(super) fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route(
            "/board/markdown",
            post(async |source: String| {
                (
                    [
                        (CACHE_CONTROL, "no-store"),
                        (CONTENT_TYPE, "text/plain; charset=utf-8"),
                        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    ],
                    render_markdown(&source),
                )
            }),
        )
        .layer(DefaultBodyLimit::max(256 * 1024))
}

fn render_markdown(source: &str) -> String {
    let flags = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let events = Parser::new_ext(source, flags).map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        Event::Start(Tag::Image { dest_url, .. }) => {
            // The browser resolves only authorized attachments into media elements.
            let destination = dest_url
                .replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            Event::InlineHtml(format!("<span data-media-ref=\"{destination}\">").into())
        }
        Event::End(TagEnd::Image) => Event::InlineHtml("</span>".into()),
        other => other,
    });
    let mut rendered = String::new();
    html::push_html(&mut rendered, events);
    rendered
}

#[cfg(test)]
mod tests {
    use super::render_markdown;

    #[test]
    fn preview_escapes_source_html_and_marks_media_without_fetching_it() {
        let rendered =
            render_markdown("<script>bad()</script>\n\n![Diagram](https://example.com/a?x=1&y=2)\n\n- [x] Done");
        assert!(rendered.contains("&lt;script&gt;bad()&lt;/script&gt;"));
        assert!(rendered.contains("<span data-media-ref=\"https://example.com/a?x=1&amp;y=2\">Diagram</span>"));
        assert!(rendered.contains("type=\"checkbox\""));
        assert!(!rendered.contains("<img"));
    }
}
