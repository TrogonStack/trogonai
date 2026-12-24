use super::{Options, convert};

fn markdown(html: &str, max_output_bytes: usize) -> Vec<u8> {
    convert(html.as_bytes(), Options::bounded(max_output_bytes))
}

fn text(html: &str) -> String {
    String::from_utf8(markdown(html, 4096)).expect("the fixtures stay inside the ceiling")
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

#[test]
fn a_representative_page_becomes_bounded_markdown() {
    let page = concat!(
        "<!doctype html>\n<html>\n",
        "<head><title>Ignored</title><style>.x{}</style><script>alert(1)</script></head>\n",
        "<body>\n",
        "<h1>Release &amp; Notes</h1>\n",
        "<p>Hello <a href=\"/docs\">docs</a> and <code>trogonai-agent ask</code>.</p>\n",
        "<ul><li>One</li><li>Two&nbsp;items</li></ul>\n",
        "<pre><code>const x = 1 &lt; 2;</code></pre>\n",
        "<table><tr><th>Name</th><th>Value</th></tr><tr><td>A</td><td>42</td></tr></table>\n",
        "<img src=\"x.png\" alt=\"diagram\">\n",
        "<p>&#169; &#x00AE; &unknown;</p>\n",
        "</body></html>",
    );

    let rendered = text(page);

    assert!(rendered.contains("# Release & Notes"), "{rendered}");
    assert!(rendered.contains("# Ignored"), "{rendered}");
    assert!(rendered.contains("[docs](/docs)"), "{rendered}");
    assert!(rendered.contains("`trogonai-agent ask`"), "{rendered}");
    assert!(rendered.contains("- One"), "{rendered}");
    assert!(rendered.contains("Two items"), "{rendered}");
    assert!(rendered.contains("const x = 1 < 2;"), "{rendered}");
    assert!(rendered.contains("| Name | Value |"), "{rendered}");
    assert!(rendered.contains("diagram"), "{rendered}");
    assert!(rendered.contains("\u{a9} \u{ae} &unknown;"), "{rendered}");
    assert!(!rendered.contains("alert(1)"), "{rendered}");
    assert!(!rendered.contains(".x{}"), "{rendered}");
}

#[test]
fn entities_in_a_title_are_decoded() {
    assert_eq!(
        text("<html><head><title>News &amp; Updates &mdash; Site</title></head><body><p>Body</p></body></html>"),
        "# News & Updates \u{2014} Site\n\nBody\n",
    );
}

#[test]
fn malformed_html_stays_within_the_ceiling() {
    let page = "<div><span>unclosed &amp; text ".repeat(2048);

    let rendered = markdown(&page, 1024);

    assert!(rendered.len() <= 1024);
    assert!(contains(&rendered, "unclosed & text"));
}

#[test]
fn an_anchor_with_no_href_still_contributes_its_text() {
    assert_eq!(text("<p>see <a name=\"x\">here</a> now</p>"), "see here now\n");
}

#[test]
fn a_nested_anchor_belongs_to_the_link_that_opened_first() {
    assert_eq!(
        text("<p><a href=\"/outer\">out <a href=\"/inner\">in</a></a></p>"),
        "[out in](/outer)\n",
    );
}

#[test]
fn preformatted_text_keeps_the_whitespace_ordinary_text_loses() {
    assert_eq!(
        text("<p>a    b</p><pre>one\n  two</pre>"),
        "a b\n\n```\none\n  two\n```\n",
    );
}

#[test]
fn an_ampersand_with_no_semicolon_near_it_is_just_an_ampersand() {
    assert_eq!(text("<p>Tom & Jerry</p>"), "Tom & Jerry\n");
    assert_eq!(
        text("<p>&thisrunsontoolongtobeanentityatall;</p>"),
        "&thisrunsontoolongtobeanentityatall;\n",
    );
}

#[test]
fn a_numeric_reference_is_digits_and_nothing_else() {
    assert_eq!(text("<p>&#65; &#x41;</p>"), "A A\n");
    assert_eq!(text("<p>&#6_5;</p>"), "&#6_5;\n");
    assert_eq!(text("<p>&#+65;</p>"), "&#+65;\n");
    assert_eq!(text("<p>&#x;</p>"), "&#x;\n");
}

#[test]
fn a_reference_to_no_character_is_left_as_written() {
    assert_eq!(text("<p>&#0;</p>"), "&#0;\n");
    assert_eq!(text("<p>&#xD800;</p>"), "&#xD800;\n");
    assert_eq!(text("<p>&#x110000;</p>"), "&#x110000;\n");
}

#[test]
fn a_title_survives_a_ceiling_the_body_does_not() {
    assert_eq!(markdown("<title>Name</title><p>body text</p>", 8), b"# Name\n",);
}

#[test]
fn a_comment_carries_nothing_out_of_the_page() {
    assert_eq!(text("<p>a<!-- <b>hidden</b> -->b</p>"), "ab\n");
    assert_eq!(text("<p>a<!-- never closed"), "a\n");
}

#[test]
fn a_suppressed_element_contributes_nothing_but_a_title_is_not_its_text() {
    assert_eq!(text("<p>a</p><style>p{color:red}</style>"), "a\n");
    assert_eq!(text("<p>a</p><script>var t = \"b\";</script>"), "a\n");

    // A title is read wherever it is found, including inside an element
    // whose text is thrown away, because the title is the page's name
    // rather than part of the page's prose.
    assert_eq!(text("<p>a</p><svg><title>Name</title></svg>"), "# Name\n\na\n");
}

#[test]
fn a_heading_and_a_list_each_start_their_own_block() {
    assert_eq!(
        text("<h2>Two</h2><ul><li>a</li><li>b</li></ul>"),
        "## Two\n\n- a\n\n- b\n",
    );
}

#[test]
fn an_unquoted_attribute_value_ends_at_the_first_space() {
    assert_eq!(text("<p><a href=/a/b class=x>t</a></p>"), "[t](/a/b)\n");
}

#[test]
fn an_entity_inside_an_attribute_value_is_decoded_too() {
    assert_eq!(text("<p><a href=\"/s?a=1&amp;b=2\">t</a></p>"), "[t](/s?a=1&b=2)\n",);
}

#[test]
fn a_page_with_nothing_in_it_produces_nothing() {
    assert_eq!(markdown("", 4096), b"");
    assert_eq!(markdown("<html><body>   </body></html>", 4096), b"");
    assert_eq!(markdown("<title>Name</title>", 0), b"");
}
