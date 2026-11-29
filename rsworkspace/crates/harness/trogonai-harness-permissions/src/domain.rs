//! The one target kind that is not a glob.
//!
//! `web_fetch` targets are hosts, and a host is not a path. Matching them with
//! the glob dialect would make `*.example.com` look like it covers
//! `evil.com/?x=.example.com`, so a `web_fetch` rule is compared by exact
//! equality against a canonical form instead, and a rule that is not in that form
//! never matches anything.

use std::fmt;
use std::net::Ipv6Addr;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

mod constants;
use constants::PREFIX;

/// Why a host could not be put in canonical form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DomainPatternError {
    /// The host is empty, carries a scheme, port, path, or wildcard, or is not a
    /// syntactically valid name or IPv6 literal.
    #[error("not a canonicalizable web_fetch host")]
    Host,
    /// The URL has no `://`, no authority, or embeds credentials.
    #[error("not a URL with a plain authority")]
    Url,
}

/// A `web_fetch` rule target: `domain:` followed by a lowercase host.
///
/// Its only constructors canonicalize, so two patterns naming the same host are
/// the same value and `==` is the whole matching rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DomainPattern(String);

impl DomainPattern {
    /// Canonicalizes a host, with or without the `domain:` prefix.
    ///
    /// # Errors
    /// Returns [`DomainPatternError::Host`] if the input is not a bare host.
    pub fn parse(raw: &str) -> Result<Self, DomainPatternError> {
        let host = raw.strip_prefix(PREFIX).unwrap_or(raw);
        if host.contains("://") || host.contains('/') || host.contains('*') || host.contains('?') {
            return Err(DomainPatternError::Host);
        }
        let host = strip_one_root_dot(host);
        if !is_canonicalizable_host(host) {
            return Err(DomainPatternError::Host);
        }
        Ok(Self(format!("{PREFIX}{}", host.to_ascii_lowercase())))
    }

    /// The host a URL would be fetched from.
    ///
    /// # Errors
    /// Returns [`DomainPatternError::Url`] when the URL has no usable authority,
    /// and [`DomainPatternError::Host`] when the host it names is not
    /// canonicalizable.
    pub fn from_url(url: &str) -> Result<Self, DomainPatternError> {
        let authority_start = url.find("://").ok_or(DomainPatternError::Url)? + "://".len();
        let rest = url.get(authority_start..).ok_or(DomainPatternError::Url)?;
        let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
        if authority.is_empty() || authority.contains('@') {
            return Err(DomainPatternError::Url);
        }
        Self::parse(host_from_authority(authority).ok_or(DomainPatternError::Url)?)
    }

    /// Whether a stored rule pattern is already in canonical form.
    ///
    /// A rule that is not is inert rather than approximate: it matches no target,
    /// so a malformed `web_fetch` rule cannot silently widen access.
    #[must_use]
    pub fn is_canonical(pattern: &str) -> bool {
        let Some(host) = pattern.strip_prefix(PREFIX) else {
            return false;
        };
        is_canonicalizable_host(host) && !host.ends_with('.') && !host.bytes().any(|byte| byte.is_ascii_uppercase())
    }

    /// The pattern, prefix included.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DomainPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for DomainPattern {
    type Error = DomainPatternError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl From<DomainPattern> for String {
    fn from(pattern: DomainPattern) -> Self {
        pattern.0
    }
}

fn strip_one_root_dot(host: &str) -> &str {
    match host.strip_suffix('.') {
        Some(stripped) if !stripped.is_empty() => stripped,
        _ => host,
    }
}

fn is_canonicalizable_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.starts_with('[') {
        return is_canonicalizable_ipv6_literal(host);
    }
    if host.contains(':') {
        return false;
    }

    let mut label_len = 0usize;
    for byte in host.bytes() {
        if !(0x21..0x7f).contains(&byte) || matches!(byte, b'*' | b'?' | b'/' | b'\\') {
            return false;
        }
        if byte == b'.' {
            if label_len == 0 {
                return false;
            }
            label_len = 0;
            continue;
        }
        if !byte.is_ascii_alphanumeric() && byte != b'-' {
            return false;
        }
        label_len += 1;
    }
    label_len > 0
}

fn is_canonicalizable_ipv6_literal(host: &str) -> bool {
    let Some(inner) = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) else {
        return false;
    };
    if inner.is_empty() || inner.contains('%') {
        return false;
    }
    let printable = inner.bytes().all(|byte| {
        (0x21..0x7f).contains(&byte)
            && !byte.is_ascii_uppercase()
            && (byte.is_ascii_hexdigit() || byte == b':' || byte == b'.')
    });
    printable && Ipv6Addr::from_str(inner).is_ok()
}

fn host_from_authority(authority: &str) -> Option<&str> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')? + 1;
        if end == 1 {
            return None;
        }
        if authority.len() > end + 1 && authority.as_bytes()[end + 1] != b':' {
            return None;
        }
        return Some(&authority[..=end]);
    }
    let colon = authority.rfind(':').unwrap_or(authority.len());
    if colon == 0 {
        return None;
    }
    Some(&authority[..colon])
}

#[cfg(test)]
mod tests;
