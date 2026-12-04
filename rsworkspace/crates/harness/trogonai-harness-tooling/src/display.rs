//! Reading the body back out of a tool result envelope.
//!
//! Anything that does not match the envelope exactly is handed back untouched.
//! Guessing at a half-recognised shape would let a tool result decide what a
//! trace shows by writing its own closing tag, and evidence nobody can identify
//! is shown rather than hidden.

mod constants;
use constants::{CONTENT_CLOSE, CONTENT_OPEN, PATH_CLOSE, PATH_OPEN};

/// The readable body of a tool result, or the whole result when it is not one.
#[must_use]
pub fn content_for_display(body: &str) -> &str {
    let mut rest = body;
    if rest.starts_with(PATH_OPEN) {
        let Some(close) = rest.find(PATH_CLOSE) else {
            return body;
        };
        rest = rest[close + PATH_CLOSE.len()..].trim_start_matches(['\r', '\n']);
    }
    let Some(after_open) = rest.strip_prefix(CONTENT_OPEN) else {
        return body;
    };
    let rest = after_open.trim_start_matches(['\r', '\n']);
    let Some(inner) = rest.strip_suffix(CONTENT_CLOSE) else {
        return body;
    };
    inner.trim_end_matches(['\r', '\n'])
}

#[cfg(test)]
mod tests;
