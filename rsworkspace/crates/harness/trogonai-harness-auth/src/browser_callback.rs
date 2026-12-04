//! The HTTP a browser redirect arrives as.

mod constants;
use constants::{CALLBACK_LOGO, CALLBACK_PAGE_START, MAX_REQUEST_BYTES};

/// What the browser is told once a callback is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackOutcome {
    /// Sign-in finished and the session was saved.
    Ok,
    /// The redirect carried an error, or saving failed.
    Failed,
    /// The request was not the redirect being waited for.
    Unrelated,
}

/// What kind of HTTP request arrived on the callback socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// A `GET` for the callback path.
    Callback,
    /// A CORS preflight for the callback path.
    Preflight,
    /// Something else the listener should answer and discard.
    Unrelated,
}

/// One bounded HTTP request read from the callback socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRequest {
    /// How the request should be handled.
    pub kind: RequestKind,
    /// The request target from the request line.
    pub target: String,
    /// The allowed `Origin` header value, when CORS applies.
    pub cors_origin: Option<String>,
}

/// Why a request could not be classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    /// The bytes were not a well-formed HTTP request.
    #[error("the callback request was not well formed")]
    Invalid,
    /// The request exceeded the size bound.
    #[error("the callback request was too large")]
    TooLarge,
}

/// Classifies one complete HTTP request read from the callback socket.
pub fn parse_request(request: &[u8], allowed_cors_origin: Option<&str>) -> Result<Option<ParsedRequest>, RequestError> {
    if request.is_empty() {
        return Ok(None);
    }
    if request.len() >= MAX_REQUEST_BYTES {
        return Err(RequestError::TooLarge);
    }
    let text = std::str::from_utf8(request).map_err(|_| RequestError::Invalid)?;
    if !text.ends_with("\r\n\r\n") {
        return Err(RequestError::Invalid);
    }
    let line_end = text.find("\r\n").ok_or(RequestError::Invalid)?;
    let request_line = &text[..line_end];
    let method_end = request_line.find(' ').ok_or(RequestError::Invalid)?;
    let target_start = method_end + 1;
    let target_end = request_line[target_start..].find(' ').ok_or(RequestError::Invalid)? + target_start;
    let method = &request_line[..method_end];
    let target = &request_line[target_start..target_end];
    let headers = &text[line_end + 2..text.len() - 4];
    let origin = request_header_value(headers, "origin");

    let Some(allowed) = allowed_cors_origin else {
        if method != "GET" {
            return Err(RequestError::Invalid);
        }
        return Ok(Some(ParsedRequest {
            kind: RequestKind::Callback,
            target: target.to_owned(),
            cors_origin: None,
        }));
    };

    let origin_allowed = origin.is_some_and(|value| value == allowed);

    if method == "OPTIONS" {
        let requested_method = request_header_value(headers, "access-control-request-method");
        let callback_path = target == "/callback"
            || target.starts_with("/callback?")
            || target == "/auth/callback"
            || target.starts_with("/auth/callback?");
        let valid =
            origin_allowed && requested_method.is_some_and(|value| value.eq_ignore_ascii_case("GET")) && callback_path;
        return Ok(Some(ParsedRequest {
            kind: if valid {
                RequestKind::Preflight
            } else {
                RequestKind::Unrelated
            },
            target: target.to_owned(),
            cors_origin: if origin_allowed { Some(allowed.to_owned()) } else { None },
        }));
    }

    if method != "GET" {
        return Err(RequestError::Invalid);
    }
    Ok(Some(ParsedRequest {
        kind: if origin.is_none() || origin_allowed {
            RequestKind::Callback
        } else {
            RequestKind::Unrelated
        },
        target: target.to_owned(),
        cors_origin: origin_allowed.then(|| allowed.to_owned()),
    }))
}

/// Renders the HTTP response written back to the browser.
#[must_use]
pub fn render_callback_response(outcome: CallbackOutcome, cors_origin: Option<&str>) -> String {
    let (status, body) = match outcome {
        CallbackOutcome::Ok => (
            "200 OK",
            callback_page(
                "Authorization complete",
                "Returning you to trogonai. You can close this tab.",
            ),
        ),
        CallbackOutcome::Failed => (
            "400 Bad Request",
            callback_page("Authorization failed", "Return to trogonai for details."),
        ),
        CallbackOutcome::Unrelated => (
            "404 Not Found",
            "<!doctype html><title>Not found</title>Not found.".to_owned(),
        ),
    };
    let mut response = format!("HTTP/1.1 {status}\r\n");
    if let Some(origin) = cors_origin {
        response.push_str(&format!("Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\n"));
    }
    response.push_str(&format!(
        "Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    response
}

/// Renders the CORS preflight response for a private-network browser redirect.
#[must_use]
pub fn render_preflight_response(origin: &str) -> String {
    format!(
        "HTTP/1.1 204 No Content\r\n\
         Access-Control-Allow-Origin: {origin}\r\n\
         Access-Control-Allow-Methods: GET\r\n\
         Access-Control-Allow-Private-Network: true\r\n\
         Vary: Origin, Access-Control-Request-Method, Access-Control-Request-Private-Network\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn callback_page(title: &str, detail: &str) -> String {
    format!("{CALLBACK_PAGE_START}{CALLBACK_LOGO}<h1>{title}</h1><p>{detail}</p></main></body></html>")
}

fn request_header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.split("\r\n").find_map(|line| {
        if line.is_empty() {
            return None;
        }
        let (header, value) = line.split_once(':')?;
        header
            .eq_ignore_ascii_case(name)
            .then(|| value.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n')))
    })
}

#[cfg(test)]
mod tests;
