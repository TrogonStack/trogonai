//! `file://` URIs for workspace paths, and back.
//!
//! The protocol names every document by URI. Only absolute paths become URIs,
//! and only `file` URIs become paths again: a server that answers about a
//! document by any other scheme is answering about something outside the
//! workspace, and that answer is dropped rather than guessed at.

use std::path::{Path, PathBuf};

/// The `file://` URI for an absolute path, or `None` for a relative one.
///
/// Every byte outside the unreserved set and `/` is percent-encoded, so a
/// space, a `#` or a non-ASCII name survives the round trip exactly.
#[must_use]
pub fn path_to_uri(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if !text.starts_with('/') {
        return None;
    }
    let mut uri = String::with_capacity(text.len() + 7);
    uri.push_str("file://");
    for byte in text.bytes() {
        if is_uri_path_safe(byte) {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(hex_digit(byte >> 4));
            uri.push(hex_digit(byte & 0x0f));
        }
    }
    Some(uri)
}

/// The absolute path a `file://` URI names, or `None` for anything else.
///
/// An authority other than empty or `localhost` names another machine, and a
/// decoded path that is not valid UTF-8 or contains a NUL cannot be a path the
/// runtime handed out.
#[must_use]
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = strip_prefix_ignore_case(uri, "file://")?;
    let rest = rest.split(['?', '#']).next()?;
    let path = if let Some(after) = strip_prefix_ignore_case(rest, "localhost") {
        after
    } else {
        rest
    };
    if !path.starts_with('/') {
        return None;
    }
    let decoded = percent_decode(path)?;
    if decoded.contains('\0') {
        return None;
    }
    Some(PathBuf::from(decoded))
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

const fn is_uri_path_safe(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/')
}

const fn hex_digit(nibble: u8) -> char {
    b"0123456789ABCDEF"[(nibble & 0x0f) as usize] as char
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
