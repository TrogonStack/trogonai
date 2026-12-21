//! Redirect handling for transports whose client does not follow redirects.
//!
//! The native transport leans on its HTTP client for [`Redirects::Followed`].
//! A WASI HTTP client answers with the redirect itself, so a component
//! transport has to decide what to do next. This module makes that decision
//! once, the same way the native client does: at most [`MAX_REDIRECTS`] hops,
//! `GET` after a 301/302/303, the same method and body after a 307/308, and
//! never forwarding `authorization`.

use crate::http::{HttpError, HttpRequest, Method, Redirects};

mod constants;
pub use constants::MAX_REDIRECTS;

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
mod tests;
