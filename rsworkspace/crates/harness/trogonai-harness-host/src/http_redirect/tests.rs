use bytes::Bytes;

use super::*;

fn post() -> HttpRequest {
    HttpRequest::post_json("https://api.example.com/v1/turns?x=1", Bytes::from_static(b"{}"))
        .header("authorization", "Bearer secret")
        .header("x-trace", "abc")
}

#[test]
fn a_non_redirect_is_delivered_as_is() {
    assert_eq!(
        redirect_step(&post(), 200, Some("/elsewhere"), 0),
        RedirectStep::Deliver
    );
    assert_eq!(redirect_step(&post(), 404, None, 0), RedirectStep::Deliver);
}

#[test]
fn a_redirect_without_a_location_is_the_final_answer() {
    assert_eq!(redirect_step(&post(), 302, None, 0), RedirectStep::Deliver);
}

#[test]
fn a_caller_that_asked_for_the_redirect_gets_it() {
    let request = post().unredirected();
    assert_eq!(
        redirect_step(&request, 302, Some("https://client/cb?code=1"), 0),
        RedirectStep::Deliver
    );
}

#[test]
fn a_303_turns_a_post_into_a_get_without_its_body_or_credentials() {
    let RedirectStep::Follow(next) = redirect_step(&post(), 303, Some("/v1/result"), 0) else {
        panic!("303 is followed");
    };
    assert_eq!(next.method, Method::Get);
    assert_eq!(next.url, "https://api.example.com/v1/result");
    assert_eq!(next.body, None);
    assert!(!next.headers.contains_key("authorization"));
    assert!(!next.headers.contains_key("content-type"));
    assert_eq!(next.headers.get("x-trace").map(String::as_str), Some("abc"));
    assert_eq!(next.redirects, Redirects::Followed);
}

#[test]
fn a_307_keeps_the_method_and_body_but_still_drops_credentials() {
    let RedirectStep::Follow(next) = redirect_step(&post(), 307, Some("https://other.example.com/v1/turns"), 3) else {
        panic!("307 is followed");
    };
    assert_eq!(next.method, Method::Post);
    assert_eq!(next.url, "https://other.example.com/v1/turns");
    assert_eq!(next.body, Some(Bytes::from_static(b"{}")));
    assert_eq!(
        next.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert!(!next.headers.contains_key("authorization"));
}

#[test]
fn the_hop_limit_matches_the_native_client_and_reports_delivery() {
    let RedirectStep::Follow(_) = redirect_step(&post(), 302, Some("/a"), MAX_REDIRECTS - 1) else {
        panic!("the tenth hop is still followed");
    };
    assert_eq!(
        redirect_step(&post(), 302, Some("/a"), MAX_REDIRECTS),
        RedirectStep::Refuse(HttpError::Transport {
            message: "too many redirects (more than 10)".to_owned(),
            possibly_delivered: true,
        })
    );
}

#[test]
fn a_location_on_another_scheme_is_refused_rather_than_guessed() {
    assert!(matches!(
        redirect_step(&post(), 302, Some("ftp://files.example.com/x"), 0),
        RedirectStep::Refuse(HttpError::InvalidRequest(_))
    ));
}

#[test]
fn locations_resolve_like_a_browser_would() {
    let base = "https://h.example/a/b/c?q=1#f";
    let cases = [
        ("https://x.example/p", "https://x.example/p"),
        ("HTTP://x.example/p", "HTTP://x.example/p"),
        ("//x.example/p", "https://x.example/p"),
        ("/p?z", "https://h.example/p?z"),
        ("d", "https://h.example/a/b/d"),
        ("./d", "https://h.example/a/b/d"),
        ("../d", "https://h.example/a/d"),
        ("../../../d", "https://h.example/d"),
        ("..", "https://h.example/a/"),
        ("?q=2", "https://h.example/a/b/c?q=2"),
        ("", "https://h.example/a/b/"),
    ];
    for (location, expected) in cases {
        assert_eq!(
            resolve_location(base, location).as_deref(),
            Some(expected),
            "location {location:?}"
        );
    }
    assert_eq!(
        resolve_location("https://h.example", "p"),
        Some("https://h.example/p".to_owned())
    );
    assert_eq!(resolve_location(base, "mailto:x@y"), None);
    assert_eq!(resolve_location("not a url", "/p"), None);
    assert_eq!(resolve_location("https:///p", "/p"), None);
}
