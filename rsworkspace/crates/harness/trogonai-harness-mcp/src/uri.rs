//! Enough of RFC 3986 to answer the questions a URL from a server raises.
//!
//! Nothing here resolves, normalizes or connects to anything.

use std::borrow::Cow;

use thiserror::Error;

mod constants;
pub use constants::MAX_HOST_NAME_BYTES;

/// Why a text is not a URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum UriError {
    /// The text does not have the shape of a URI.
    #[error("the text does not have the shape of a URI")]
    InvalidFormat,
    /// The scheme carries a character a scheme may not carry.
    #[error("the scheme carries a character a scheme may not carry")]
    UnexpectedCharacter,
    /// The authority names a port that is not a number.
    #[error("the authority names a port that is not a number")]
    InvalidPort,
}

/// A URI split into the parts a caller may read, each still percent-encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Uri<'text> {
    /// The scheme, without the `:`.
    pub scheme: &'text str,
    /// The userinfo before any `:`.
    pub user: Option<&'text str>,
    /// The userinfo after the first `:`, when it is not empty.
    pub password: Option<&'text str>,
    /// The host, including the brackets of an IPv6 literal.
    pub host: Option<&'text str>,
    /// The port, when the authority named one.
    pub port: Option<u16>,
    /// The path, which may be empty.
    pub path: &'text str,
    /// The query, without the `?`.
    pub query: Option<&'text str>,
    /// The fragment, without the `#`.
    pub fragment: Option<&'text str>,
}

impl<'text> Uri<'text> {
    /// The host with its percent escapes resolved.
    ///
    /// Returns `None` when there is no host, and when resolving the escapes
    /// would produce more than `max_bytes`. Both are the same answer to every
    /// caller so far: this is not a URL anybody should be sent to.
    #[must_use]
    pub fn host_bytes(&self, max_bytes: usize) -> Option<Cow<'text, [u8]>> {
        let host = self.host?;
        if !host.contains('%') {
            return Some(Cow::Borrowed(host.as_bytes()));
        }
        let decoded = percent_decode(host);
        if decoded.len() > max_bytes {
            return None;
        }
        Some(Cow::Owned(decoded))
    }
}

/// Splits `text` into the parts of a URI.
///
/// # Errors
pub fn parse(text: &str) -> Result<Uri<'_>, UriError> {
    let (scheme, rest) = text.split_once(':').ok_or(UriError::InvalidFormat)?;
    if !is_valid_scheme(scheme) {
        return Err(UriError::UnexpectedCharacter);
    }
    parse_after_scheme(scheme, rest)
}

/// Splits the part of a URI that follows `scheme:`.
///
/// # Errors
///
/// The errors of [`parse`], minus the ones about the scheme.
pub fn parse_after_scheme<'text>(scheme: &'text str, text: &'text str) -> Result<Uri<'text>, UriError> {
    let mut uri = Uri {
        scheme,
        ..Uri::default()
    };
    let mut cursor = 0;

    if let Some(after) = text.strip_prefix("//") {
        cursor = after.find(['/', '?', '#']).map_or(text.len(), |offset| offset + 2);
        let authority = &text[2..cursor];
        'authority: {
            if authority.is_empty() {
                if !text[2..].starts_with('/') {
                    return Err(UriError::InvalidFormat);
                }
                break 'authority;
            }
            let start_of_host = split_userinfo(&mut uri, authority);
            if start_of_host >= authority.len() {
                break 'authority;
            }
            uri.host = Some(host_of(&mut uri.port, authority, start_of_host)?);
        }
    }

    let path_start = cursor;
    cursor = text[path_start..]
        .find(['?', '#'])
        .map_or(text.len(), |offset| offset + path_start);
    uri.path = &text[path_start..cursor];

    if text[cursor..].starts_with('?') {
        let query_start = cursor + 1;
        cursor = text[query_start..]
            .find('#')
            .map_or(text.len(), |offset| offset + query_start);
        uri.query = Some(&text[query_start..cursor]);
    }
    if text[cursor..].starts_with('#') {
        uri.fragment = Some(&text[cursor + 1..]);
    }
    Ok(uri)
}

fn split_userinfo<'text>(uri: &mut Uri<'text>, authority: &'text str) -> usize {
    let Some(index) = authority.find('@') else {
        return 0;
    };
    let user_info = &authority[..index];
    if let Some(colon) = user_info.find(':') {
        uri.user = Some(&user_info[..colon]);
        if colon + 1 < user_info.len() {
            uri.password = Some(&user_info[colon + 1..]);
        }
    } else {
        uri.user = Some(user_info);
    }
    index + 1
}

fn host_of<'text>(port: &mut Option<u16>, authority: &'text str, start_of_host: usize) -> Result<&'text str, UriError> {
    let bytes = authority.as_bytes();
    if bytes[start_of_host] == b']' {
        return Err(UriError::InvalidFormat);
    }
    let mut end_of_host = authority.len();
    if bytes[start_of_host] == b'[' {
        end_of_host = authority.rfind(']').ok_or(UriError::InvalidFormat)? + 1;
        if let Some(colon) = authority.rfind(':')
            && colon >= end_of_host
        {
            end_of_host = end_of_host.min(colon);
            *port = Some(parse_port(&authority[colon + 1..])?);
        }
    } else if let Some(colon) = authority.rfind(':')
        && colon >= start_of_host
    {
        end_of_host = end_of_host.min(colon);
        *port = Some(parse_port(&authority[colon + 1..])?);
    }
    if start_of_host >= end_of_host {
        return Err(UriError::InvalidFormat);
    }
    Ok(&authority[start_of_host..end_of_host])
}

fn parse_port(text: &str) -> Result<u16, UriError> {
    let digits = text.strip_prefix('+').unwrap_or(text);
    if digits.is_empty() {
        return Err(UriError::InvalidPort);
    }
    let mut port: u16 = 0;
    let mut previous_was_separator = true;
    for byte in digits.bytes() {
        if byte == b'_' {
            if previous_was_separator {
                return Err(UriError::InvalidPort);
            }
            previous_was_separator = true;
            continue;
        }
        let digit = char::from(byte).to_digit(10).ok_or(UriError::InvalidPort)?;
        port = port
            .checked_mul(10)
            .and_then(|value| u16::try_from(digit).ok().and_then(|d| value.checked_add(d)))
            .ok_or(UriError::InvalidPort)?;
        previous_was_separator = false;
    }
    if previous_was_separator {
        return Err(UriError::InvalidPort);
    }
    Ok(port)
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// Resolves `%XX` escapes, leaving anything that is not one of them alone.
///
/// The result is bytes rather than text because a server may encode any byte
/// this way, and a decoded escape is not obliged to be UTF-8.
#[must_use]
pub fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut start = 0;
    let mut index = 0;
    while let Some(percent) = find_from(bytes, index, b'%') {
        index = percent + 1;
        if bytes.len() - index < 2 {
            continue;
        }
        let Some(decoded) = hex_pair(&bytes[index..index + 2]) else {
            continue;
        };
        out.extend_from_slice(&bytes[start..percent]);
        out.push(decoded);
        start = percent + 3;
    }
    out.extend_from_slice(&bytes[start.min(bytes.len())..]);
    out
}

fn find_from(bytes: &[u8], from: usize, needle: u8) -> Option<usize> {
    bytes
        .get(from..)?
        .iter()
        .position(|byte| *byte == needle)
        .map(|offset| offset + from)
}

fn hex_pair(pair: &[u8]) -> Option<u8> {
    let high = char::from(pair[0]).to_digit(16);
    let low = char::from(pair[1]).to_digit(16)?;
    match high {
        Some(high) => u8::try_from(high * 16 + low).ok(),
        None if pair[0] == b'+' => u8::try_from(low).ok(),
        None => None,
    }
}

#[cfg(test)]
mod tests;
