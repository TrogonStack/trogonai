use super::*;

use serde_json::json;

fn hits(body: &serde_json::Value) -> Vec<Source> {
    parse_search_hits(&body.to_string(), 10).expect("a body built from JSON is JSON")
}

fn hits_bounded(body: &serde_json::Value, max_results: u8) -> Vec<Source> {
    parse_search_hits(&body.to_string(), max_results).expect("a body built from JSON is JSON")
}

fn page(url: &str) -> serde_json::Value {
    json!({ "url": url, "title": "a page" })
}

#[test]
fn a_bare_array_of_results_is_read_as_the_results() {
    assert_eq!(
        hits(&json!([page("https://example.com/a")])),
        vec![Source {
            title: "a page".to_owned(),
            url: "https://example.com/a".to_owned(),
        }]
    );
}

#[test]
fn the_results_are_found_under_any_of_the_names_a_backend_may_use() {
    for name in ["results", "sources", "data", "response"] {
        let body = json!({ name: [page("https://example.com/a")] });
        assert_eq!(hits(&body).len(), 1, "results under `{name}`");
    }
}

#[test]
fn the_results_are_found_however_deeply_a_backend_nests_them() {
    let body = json!({ "response": { "data": { "results": [page("https://example.com/a")] } } });

    assert_eq!(hits(&body).len(), 1);
}

#[test]
fn a_result_may_call_its_address_and_its_title_either_of_two_things() {
    let body = json!([{ "link": "https://example.com/a", "name": "the page" }]);

    assert_eq!(
        hits(&body),
        vec![Source {
            title: "the page".to_owned(),
            url: "https://example.com/a".to_owned(),
        }]
    );
}

#[test]
fn a_page_that_gives_no_title_is_cited_by_its_address() {
    let body = json!([{ "url": "https://example.com/a" }]);

    assert_eq!(hits(&body)[0].title, "https://example.com/a");
}

#[test]
fn a_search_that_found_pages_and_something_else_answers_with_the_pages() {
    let body = json!([
        page("https://example.com/a"),
        json!("an advertisement"),
        json!({ "headline": "no address" }),
        page("https://example.com/b"),
    ]);

    assert_eq!(hits(&body).len(), 2);
}

#[test]
fn an_answer_whose_shape_holds_no_results_is_no_pages_rather_than_a_failure() {
    assert!(hits(&json!({ "error": "rate limited" })).is_empty());
    assert!(hits(&json!(7)).is_empty());
}

#[test]
fn an_answer_that_is_not_json_is_a_backend_that_did_not_answer() {
    assert_eq!(
        parse_search_hits("not json at all", 10),
        Err(UnreadableSearchResultError)
    );
}

#[test]
fn no_more_pages_are_kept_than_were_asked_for() {
    let body = json!([
        page("https://example.com/a"),
        page("https://example.com/b"),
        page("https://example.com/c"),
    ]);

    assert_eq!(hits_bounded(&body, 2).len(), 2);
    assert!(hits_bounded(&body, 0).is_empty());
}

#[test]
fn a_citation_has_to_be_the_web_and_has_to_name_a_host() {
    assert!(is_safe_citation_url("https://example.com"));
    assert!(is_safe_citation_url("http://example.com/a?b#c"));
    assert!(!is_safe_citation_url("ftp://example.com"));
    assert!(!is_safe_citation_url("javascript:alert(1)"));
    assert!(!is_safe_citation_url("file:///etc/passwd"));
    assert!(!is_safe_citation_url("https://"));
    assert!(!is_safe_citation_url("https:///a"));
}

#[test]
fn a_citation_that_carries_credentials_is_not_shown() {
    assert!(!is_safe_citation_url("https://user:pass@example.com/a"));
}

#[test]
fn a_citation_that_could_render_as_one_thing_and_go_to_another_is_not_shown() {
    assert!(!is_safe_citation_url("https://example.com/a\nb"));
    assert!(!is_safe_citation_url("https://exa mple.com/a"));
    assert!(!is_safe_citation_url("https://example.com/a\u{7f}"));
    assert!(!is_safe_citation_url("https://example.com/\ta"));
}

#[test]
fn a_page_trogonai_would_not_show_is_dropped_rather_than_the_whole_search() {
    let body = json!([
        json!({ "url": "javascript:alert(1)", "title": "click" }),
        page("https://example.com/a"),
    ]);

    assert_eq!(hits(&body).len(), 1);
    assert_eq!(hits(&body)[0].url, "https://example.com/a");
}
