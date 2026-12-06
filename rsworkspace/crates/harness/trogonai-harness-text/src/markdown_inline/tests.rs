use super::*;

#[derive(Default)]
struct Numbering {
    labels: Vec<String>,
}

impl FootnoteSink for Numbering {
    fn register(&mut self, label: &str) -> Result<FootnoteNumber, SinkFailureError> {
        if let Some(position) = self.labels.iter().position(|known| known == label) {
            return Ok(FootnoteNumber::new(position + 1));
        }
        self.labels.push(label.to_owned());
        Ok(FootnoteNumber::new(self.labels.len()))
    }
}

struct Deaf;

impl FootnoteSink for Deaf {
    fn register(&mut self, _label: &str) -> Result<FootnoteNumber, SinkFailureError> {
        Err(SinkFailureError("no footnotes here".into()))
    }
}

fn render(text: &str) -> String {
    let mut ids = LinkIds::new();
    let mut out = String::new();
    Inline::new(Theme::trogonai_dark(), &mut ids)
        .write(text, &mut out)
        .expect("no sink to refuse");
    out
}

fn render_without_bold(text: &str) -> String {
    let mut ids = LinkIds::new();
    let mut out = String::new();
    Inline::new(Theme::trogonai_dark(), &mut ids)
        .write_without_bold(text, &mut out)
        .expect("no sink to refuse");
    out
}

fn link(id: u32, url: &str, label: &str) -> String {
    format!(
        "\x1b]8;id=trogonai-{id};{url}\x1b\\{LINK_OPEN}{UNDERLINE_OPEN}{label}{UNDERLINE_CLOSE}\x1b[39m\x1b]8;;\x1b\\"
    )
}

const LINK_OPEN: &str = "\x1b[38;5;75m";

fn code(body: &str) -> String {
    let theme = Theme::trogonai_dark();
    format!("{}{body}{}", theme.inline_code_open, theme.inline_code_close())
}

fn code_link(id: u32, url: &str, after: &str) -> String {
    code(&format!(
        "\x1b]8;id=trogonai-{id};{url}\x1b\\{url}\x1b]8;;\x1b\\{after}"
    ))
}

#[test]
fn standalone_url_in_code_is_linked_while_excluded_boundaries_stay_literal() {
    assert_eq!(
        render("`https://code.example` wordhttps://word.example <<https://angle.example>>"),
        format!(
            "{} wordhttps://word.example <<https://angle.example>>",
            code_link(0, "https://code.example", "")
        )
    );
}

#[test]
fn inline_code_urls_keep_literal_bytes_and_trailing_punctuation_outside_links() {
    assert_eq!(
        render("See `https://example.com/path_~*.` and `https://example.com/a\\_b`."),
        format!(
            "See {} and {}.",
            code_link(0, "https://example.com/path_~*", "."),
            code_link(1, "https://example.com/a\\_b", "")
        )
    );
}

#[test]
fn inline_code_urls_preserve_literal_trailing_uri_punctuation() {
    for url in [
        "https://example.com/a!",
        "https://example.com/a?",
        "https://example.com/a;",
        "https://example.com/a:",
        "https://example.com/a,",
    ] {
        assert_eq!(
            render(&format!("Open `{url}`")),
            format!("Open {}", code_link(0, url, ""))
        );
    }
}

#[test]
fn non_url_and_unsafe_inline_code_stays_literal() {
    let oversized = format!("`https://{}`", "a".repeat(MAX_LINK_URL_BYTES + 1));
    for input in [
        "`not a URL`",
        "`curl https://example.com`",
        "`https://example.com more`",
        "`http://`",
        "`https://example.com\x07`",
        "`<https://example.com>`",
        oversized.as_str(),
    ] {
        assert!(!render(input).contains("\x1b]8;"), "{input:?}");
    }
}

#[test]
fn text_with_no_markers_passes_through() {
    assert_eq!(render("plain text"), "plain text");
    assert_eq!(render("\u{4e2d}\u{6587} \u{1f600}"), "\u{4e2d}\u{6587} \u{1f600}");
}

#[test]
fn the_three_paired_markers_open_and_close() {
    assert_eq!(
        render("**b** *i* ~~s~~"),
        format!("{BOLD_OPEN}b{BOLD_CLOSE} {ITALIC_OPEN}i{ITALIC_CLOSE} {STRIKE_OPEN}s{STRIKE_CLOSE}")
    );
}

#[test]
fn unmatched_markers_stay_literal_and_unclosed_code_spans_do_not_open() {
    assert_eq!(render("unclosed **bold"), "unclosed **bold");
    assert_eq!(render("unclosed `code"), "unclosed `code");
}

#[test]
fn markers_inside_a_code_span_are_the_characters_they_are() {
    assert_eq!(
        render("`**a**`"),
        format!(
            "{}**a**{}",
            Theme::trogonai_dark().inline_code_open,
            Theme::trogonai_dark().inline_code_close()
        )
    );
}

#[test]
fn a_light_terminal_gets_the_other_grey() {
    let mut ids = LinkIds::new();
    let mut out = String::new();
    Inline::new(Theme::trogonai_light(), &mut ids)
        .write("`a`", &mut out)
        .expect("no sink to refuse");
    assert_eq!(
        out,
        format!(
            "{}a{}",
            Theme::trogonai_light().inline_code_open,
            Theme::trogonai_light().inline_code_close()
        )
    );
}

#[test]
fn underscores_inside_a_word_are_left_alone() {
    assert_eq!(render("snake_case_name"), "snake_case_name");
    assert_eq!(render("a__b__c"), "a__b__c");
}

#[test]
fn a_marker_with_space_behind_it_is_a_character() {
    assert_eq!(render("* not italic *"), "* not italic *");
    assert_eq!(render("~~ no strike ~~"), "~~ no strike ~~");
}

#[test]
fn closing_one_kind_of_bold_leaves_the_other_kind_open() {
    assert_eq!(
        render("__a **b** c__"),
        format!("{BOLD_OPEN}a {BOLD_OPEN}b{BOLD_CLOSE}{BOLD_OPEN} c{BOLD_CLOSE}")
    );
}

#[test]
fn every_link_gets_its_own_identifier() {
    assert_eq!(
        render("[x](https://a.example) [y](https://b.example)"),
        format!(
            "{} {}",
            link(0, "https://a.example", "x"),
            link(1, "https://b.example", "y")
        )
    );
}

#[test]
fn identifiers_carry_across_the_lines_of_one_rendering() {
    let mut ids = LinkIds::new();
    let mut out = String::new();
    for _ in 0..2 {
        Inline::new(Theme::trogonai_dark(), &mut ids)
            .write("[x](https://a.example)", &mut out)
            .expect("no sink to refuse");
    }
    assert_eq!(
        out,
        format!(
            "{}{}",
            link(0, "https://a.example", "x"),
            link(1, "https://a.example", "x")
        )
    );
}

#[test]
fn an_image_is_marked_and_named_even_with_nothing_to_name_it() {
    assert_eq!(
        render("![alt](https://a.example/i.png)"),
        link(0, "https://a.example/i.png", "\u{25a7} alt")
    );
    assert_eq!(
        render("![](https://a.example/i.png)"),
        link(0, "https://a.example/i.png", "\u{25a7} image")
    );
}

#[test]
fn a_destination_holding_a_control_byte_is_not_a_link() {
    assert_eq!(
        render("[a](https://a.example/\x1b]8;;x)"),
        "[a](https://a.example/\x1b]8;;x)"
    );
}

#[test]
fn a_bracket_run_that_failed_to_be_a_link_is_not_offered_to_the_next_parser() {
    assert_eq!(render("\\[a](https://a.example)"), "[a](https://a.example)");
}

#[test]
fn an_angle_autolink_shows_the_destination_it_points_at() {
    assert_eq!(
        render("<https://a.example>"),
        link(0, "https://a.example", "https://a.example")
    );
    assert_eq!(render("<not a url>"), "<not a url>");
}

#[test]
fn an_address_in_angles_gets_the_scheme_it_was_missing() {
    assert_eq!(
        render("<who@a.example>"),
        format!(
            "\x1b]8;id=trogonai-0;mailto:who@a.example\x1b\\{LINK_OPEN}{UNDERLINE_OPEN}who@a.example{UNDERLINE_CLOSE}\x1b[39m\x1b]8;;\x1b\\"
        )
    );
    assert_eq!(render("<who@-a.example>"), "<who@-a.example>");
}

#[test]
fn a_bare_url_stops_before_the_punctuation_that_ended_the_sentence() {
    assert_eq!(
        render("see https://a.example/x. done"),
        format!("see {}. done", link(0, "https://a.example/x", "https://a.example/x"))
    );
}

#[test]
fn a_bare_url_inside_emphasis_stops_where_the_emphasis_closes() {
    assert_eq!(
        render("_https://a.example_"),
        format!(
            "{ITALIC_OPEN}{}{ITALIC_CLOSE}",
            link(0, "https://a.example", "https://a.example")
        )
    );
}

#[test]
fn a_footnote_reference_becomes_a_number_and_the_same_label_the_same_number() {
    let mut numbering = Numbering::default();
    let mut ids = LinkIds::new();
    let mut out = String::new();
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    inline.footnotes = Some(&mut numbering);
    inline
        .write("a[^one] b[^two] c[^one]", &mut out)
        .expect("the sink numbers");

    let mut marker = String::new();
    write_dim(&mut marker, "[1]");
    let mut second = String::new();
    write_dim(&mut second, "[2]");
    assert_eq!(out, format!("a{marker} b{second} c{marker}"));
}

#[test]
fn without_a_sink_a_footnote_reference_is_the_text_it_is() {
    assert_eq!(render("a[^one]"), "a[^one]");
}

#[test]
fn a_definition_is_not_a_reference_to_itself() {
    let mut numbering = Numbering::default();
    let mut ids = LinkIds::new();
    let mut out = String::new();
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    inline.footnotes = Some(&mut numbering);
    inline.write("[^one]: body", &mut out).expect("no reference");

    assert_eq!(out, "[^one]: body");
    assert!(numbering.labels.is_empty());
}

#[test]
fn a_sink_that_refuses_stops_the_line() {
    let mut deaf = Deaf;
    let mut ids = LinkIds::new();
    let mut out = String::new();
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    inline.footnotes = Some(&mut deaf);
    let refusal = inline.write("a[^one] b", &mut out).expect_err("refused");

    assert_eq!(refusal.to_string(), "no footnotes here");
    assert_eq!(out, "");
}

#[test]
fn a_line_already_bold_has_its_bold_markers_taken_out() {
    assert_eq!(render_without_bold("**a** and __b__ and *c*"), {
        format!("a and b and {ITALIC_OPEN}c{ITALIC_CLOSE}")
    });
}

#[test]
fn stripping_bold_leaves_a_code_span_as_it_was() {
    assert_eq!(
        render_without_bold("`**a**`"),
        format!(
            "{}**a**{}",
            Theme::trogonai_dark().inline_code_open,
            Theme::trogonai_dark().inline_code_close()
        )
    );
}

#[test]
fn an_underlined_line_gets_its_underline_back_after_a_link() {
    let mut ids = LinkIds::new();
    let mut out = String::new();
    let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
    inline.underline = SurroundingUnderline::Present;
    inline
        .write("[x](https://a.example)", &mut out)
        .expect("no sink to refuse");

    assert_eq!(out, format!("{}{UNDERLINE_OPEN}", link(0, "https://a.example", "x")));
}

#[test]
fn a_label_keeps_what_its_backslashes_were_protecting() {
    assert_eq!(
        render("[a\\*b](https://a.example)"),
        link(0, "https://a.example", "a*b")
    );
}

#[test]
fn identifiers_wrap_rather_than_running_out() {
    let mut ids = LinkIds(u32::MAX);
    assert_eq!(ids.take(), u32::MAX);
    assert_eq!(ids.take(), 0);
}
