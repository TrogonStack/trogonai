//! Redirect handling for transports whose client does not follow redirects.
//!
//! The native transport leans on its HTTP client for [`Redirects::Followed`].
//! A WASI HTTP client answers with the redirect itself, so a component
//! transport has to decide what to do next. This module makes that decision
//! once, the same way the native client does: at most [`MAX_REDIRECTS`] hops,
//! `GET` after a 301/302/303, the same method and body after a 307/308, and
//! never forwarding `authorization`.

use crate::http::{HttpError, HttpRequest, Method, Redirects};

/// Most redirects a transport follows before giving up; the native client's default.
pub const MAX_REDIRECTS: usize = 10;

/// What a transport should do with a response it just received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectStep {
    /// The response is the answer: it is not a redirect, it has no
    /// `location`, or the caller asked for the redirect itself.
    Deliver,
    /// Send this request instead and judge its response the same way.
    Follow(HttpRequest),
    /// The redirect cannot be followed; report this instead of the response.
    Refuse(HttpError),
}

/// Decides how `request`'s transport proceeds after `status` and `location`.
///
/// `followed` is how many redirects this exchange has already followed.
#[must_use]
pub fn redirect_step(request: &HttpRequest, status: u16, location: Option<&str>, followed: usize) -> RedirectStep {
    if request.redirects == Redirects::Returned {
        return RedirectStep::Deliver;
    }
    let Some(location) = location.filter(|_| is_redirect(status)) else {
        return RedirectStep::Deliver;
    };
    if followed >= MAX_REDIRECTS {
        return RedirectStep::Refuse(HttpError::Transport {
            message: format!("too many redirects (more than {MAX_REDIRECTS})"),
            possibly_delivered: true,
        });
    }
    let Some(url) = resolve_location(&request.url, location) else {
        return RedirectStep::Refuse(HttpError::InvalidRequest(format!(
            "redirect location {location:?} cannot be followed from {:?}",
            request.url
        )));
    };

    let keep_method = matches!(status, 307 | 308);
    let mut headers = request.headers.clone();
    headers.remove("authorization");
    if !keep_method {
        headers.remove("content-type");
        headers.remove("content-length");
    }
    RedirectStep::Follow(HttpRequest {
        method: if keep_method { request.method } else { Method::Get },
        url,
        headers,
        body: if keep_method { request.body.clone() } else { None },
        redirects: Redirects::Followed,
    })
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Resolves a `location` header against the URL that produced it.
///
/// Returns `None` for a location on a scheme other than HTTP(S) or a base
/// that is not an absolute HTTP(S) URL.
#[must_use]
pub fn resolve_location(base: &str, location: &str) -> Option<String> {
    if has_http_scheme(location) {
        return Some(location.to_owned());
    }
    if has_other_scheme(location) {
        return None;
    }
    let (scheme, rest) = base.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path_and_query) = rest.split_at(authority_end);
    if authority.is_empty() {
        return None;
    }
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    let path = path_and_query.split(['?', '#']).next().unwrap_or("");
    let path = if path.is_empty() { "/" } else { path };
    let merged = if location.starts_with('/') {
        location.to_owned()
    } else if location.starts_with(['?', '#']) {
        format!("{path}{location}")
    } else {
        let directory = &path[..=path.rfind('/').unwrap_or(0)];
        format!("{directory}{location}")
    };
    Some(format!("{scheme}://{authority}{}", remove_dot_segments(&merged)))
}

fn has_http_scheme(location: &str) -> bool {
    ["http://", "https://"].iter().any(|prefix| {
        location
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

/// Whether `location` names a scheme, i.e. has a `:` before any `/`, `?`, or `#`.
fn has_other_scheme(location: &str) -> bool {
    location
        .find([':', '/', '?', '#'])
        .is_some_and(|index| location.as_bytes()[index] == b':')
}

/// RFC 3986 §5.2.4 on the path part, leaving any query or fragment as-is.
fn remove_dot_segments(path_and_query: &str) -> String {
    let (path, suffix) = path_and_query
        .find(['?', '#'])
        .map_or((path_and_query, ""), |index| path_and_query.split_at(index));
    let mut output: Vec<&str> = Vec::new();
    for segment in path.split('/').skip(1) {
        match segment {
            "." => {}
            ".." => {
                output.pop();
            }
            other => output.push(other),
        }
    }
    let trailing_dot = matches!(path.rsplit('/').next(), Some("." | ".."));
    let mut resolved = String::from("/");
    resolved.push_str(&output.join("/"));
    if trailing_dot && !resolved.ends_with('/') {
        resolved.push('/');
    }
    resolved.push_str(suffix);
    resolved
}

#[cfg(test)]
mod tests {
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
        let RedirectStep::Follow(next) = redirect_step(&post(), 307, Some("https://other.example.com/v1/turns"), 3)
        else {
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
}
