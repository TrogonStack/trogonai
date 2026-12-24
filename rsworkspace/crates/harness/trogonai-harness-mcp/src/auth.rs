//! What authenticating against an MCP server can end in, and which URLs may
//! take part.
//!
//! An issuer mismatch is kept as its own outcome rather than folded into a
//! generic failure, because the two strings are the whole point. A server that
//! answers for an issuer nobody asked about is the shape a redirected
//! authorization takes, and a person can only judge it by seeing both names.
//!
//! [`canonical_resource`] is the name a credential is filed under, so two
//! spellings of one server must reduce to one string or a token saved under the
//! first spelling is invisible to the second.

use std::borrow::Cow;

use crate::endpoint::EndpointError;
use crate::uri::{self, MAX_HOST_NAME_BYTES, Uri};

mod constants;
use constants::MAX_PATH_BYTES;

/// Which document said the authorization server was someone else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IssuerMismatchSource {
    /// The authorization-server metadata document.
    AuthorizationMetadata,
    /// The redirect that came back from the browser.
    AuthorizationResponse,
}

/// The authorization server answered under a different issuer than the one asked for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IssuerMismatch {
    /// Which document carried the wrong issuer name.
    pub source: IssuerMismatchSource,
    /// The issuer the client asked for.
    pub expected: String,
    /// The issuer the server answered as.
    pub returned: String,
}

impl IssuerMismatch {
    /// Records a mismatch between the issuer asked for and the one that answered.
    #[must_use]
    pub fn new(source: IssuerMismatchSource, expected: impl Into<String>, returned: impl Into<String>) -> Self {
        Self {
            source,
            expected: expected.into(),
            returned: returned.into(),
        }
    }
}

/// How an attempt to authenticate against one server ended.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AuthenticationResult {
    /// The server accepted the credentials.
    Authenticated,
    /// The authorization server was not the one that was asked for.
    IssuerMismatch(IssuerMismatch),
}

/// Why a URL is not one a client may publish its metadata at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the client metadata URL is not an https URL naming a document")]
pub struct InvalidClientMetadataUrlError;

/// The one spelling of `endpoint` a credential for it is filed under.
///
/// Lowercases the scheme and the host, drops a port the scheme already implies,
/// resolves percent escapes in the path, and gives a URL with no path the `/`
/// it means, so that `HTTPS://Example.COM:443/mcp` and `https://example.com/mcp`
/// are one entry in the store rather than two.
///
/// # Errors
///
/// [`EndpointError::Invalid`] when the text is not a URL naming a host, when it
/// carries a user, a password or a fragment, or when resolving its escapes does
/// not produce text. [`EndpointError::Insecure`] when a credential sent there
/// would cross the network in the clear.
pub fn canonical_resource(endpoint: &str) -> Result<String, EndpointError> {
    let parsed = uri::parse(endpoint).map_err(|_| EndpointError::Invalid)?;
    if parsed.user.is_some() || parsed.password.is_some() || parsed.fragment.is_some() {
        return Err(EndpointError::Invalid);
    }
    if !is_secure_or_loopback(&parsed) {
        return Err(EndpointError::Insecure);
    }
    let origin = origin(&parsed)?;
    let path = raw_path(&parsed)?;
    Ok(format!("{origin}{path}"))
}

/// Whether `endpoint` names a server on this machine.
///
/// Plain `http` on an explicit port back to loopback and nothing else, which is
/// the only shape a request may take unencrypted.
#[must_use]
pub fn is_loopback_endpoint(endpoint: &str) -> bool {
    uri::parse(endpoint).is_ok_and(|parsed| is_loopback_uri(&parsed))
}

/// Whether a client may publish its OAuth metadata at `url`.
///
/// # Errors
///
/// [`InvalidClientMetadataUrlError`] when the text is not an `https` URL naming a
/// host and a document. Unlike a server endpoint there is no loopback
/// exemption: this URL is handed to an authorization server, which has to be
/// able to fetch it from somewhere else entirely.
pub fn validate_client_metadata_url(url: &str) -> Result<(), InvalidClientMetadataUrlError> {
    let parsed = uri::parse(url).map_err(|_| InvalidClientMetadataUrlError)?;
    if !parsed.scheme.eq_ignore_ascii_case("https")
        || parsed.host.is_none()
        || parsed.user.is_some()
        || parsed.password.is_some()
        || parsed.fragment.is_some()
    {
        return Err(InvalidClientMetadataUrlError);
    }
    let path = decoded_bytes(parsed.path, MAX_PATH_BYTES).ok_or(InvalidClientMetadataUrlError)?;
    if trim_slashes(path.as_ref()).is_empty() {
        return Err(InvalidClientMetadataUrlError);
    }
    Ok(())
}

pub(crate) fn is_secure_or_loopback(parsed: &Uri<'_>) -> bool {
    parsed.scheme.eq_ignore_ascii_case("https") || is_loopback_uri(parsed)
}

pub(crate) fn is_loopback_uri(parsed: &Uri<'_>) -> bool {
    if !parsed.scheme.eq_ignore_ascii_case("http") || parsed.port.is_none() {
        return false;
    }
    is_loopback_host(parsed)
}

pub(crate) fn is_loopback_host(parsed: &Uri<'_>) -> bool {
    let Some(host) = parsed.host_bytes(MAX_HOST_NAME_BYTES) else {
        return false;
    };
    host.as_ref() == b"127.0.0.1" || host.eq_ignore_ascii_case(b"localhost") || host.as_ref() == b"[::1]"
}

/// Whether the host is this machine, or on a network only this machine reaches.
///
/// Loopback, private, link-local, shared-address, benchmarking and multicast
/// ranges, the unique-local and link-local IPv6 ranges, and the names cloud
/// providers give their metadata services.
pub(crate) fn is_internal_host(parsed: &Uri<'_>) -> bool {
    let Some(host) = parsed.host_bytes(MAX_HOST_NAME_BYTES) else {
        return true;
    };
    let Ok(host) = std::str::from_utf8(host.as_ref()) else {
        return true;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if is_loopback_name(host) {
        return true;
    }
    let name = host.trim_end_matches('.');
    if ["metadata", "metadata.google.internal", "metadata.azure.internal"]
        .iter()
        .any(|metadata| name.eq_ignore_ascii_case(metadata))
    {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(address)) => is_internal_v4(address),
        Ok(std::net::IpAddr::V6(address)) => {
            address.is_unspecified()
                || address.is_loopback()
                || address.segments()[0] & 0xfe00 == 0xfc00
                || address.segments()[0] & 0xffc0 == 0xfe80
                || address.to_ipv4_mapped().is_some_and(is_internal_v4)
        }
        Err(_) => false,
    }
}

fn is_internal_v4(address: std::net::Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    first == 0
        || first == 10
        || first == 127
        || (first == 100 && (64..=127).contains(&second))
        || (first == 169 && second == 254)
        || (first == 172 && (16..=31).contains(&second))
        || (first == 192 && second == 168)
        || (first == 198 && (second == 18 || second == 19))
        || first >= 224
}

fn is_loopback_name(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// Whether `parsed` is on this machine by name or address, however it is written.
pub(crate) fn is_loopback_address(parsed: &Uri<'_>) -> bool {
    let Some(host) = parsed.host_bytes(MAX_HOST_NAME_BYTES) else {
        return false;
    };
    std::str::from_utf8(host.as_ref())
        .is_ok_and(|host| is_loopback_name(host.trim_start_matches('[').trim_end_matches(']')))
}

pub(crate) fn origin(parsed: &Uri<'_>) -> Result<String, EndpointError> {
    let host = parsed.host.ok_or(EndpointError::Invalid)?;
    let host = decoded_text(host, MAX_HOST_NAME_BYTES).ok_or(EndpointError::Invalid)?;
    let scheme = parsed.scheme.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    let scheme_implies_port =
        (scheme == "https" && parsed.port == Some(443)) || (scheme == "http" && parsed.port == Some(80));
    match parsed.port {
        Some(port) if !scheme_implies_port => Ok(format!("{scheme}://{host}:{port}")),
        _ => Ok(format!("{scheme}://{host}")),
    }
}

pub(crate) fn raw_path(parsed: &Uri<'_>) -> Result<String, EndpointError> {
    let path = decoded_text(parsed.path, MAX_PATH_BYTES).ok_or(EndpointError::Invalid)?;
    if path.is_empty() {
        return Ok(String::from("/"));
    }
    Ok(path.into_owned())
}

fn decoded_bytes(text: &str, max_bytes: usize) -> Option<Cow<'_, [u8]>> {
    if !text.contains('%') {
        return Some(Cow::Borrowed(text.as_bytes()));
    }
    let decoded = uri::percent_decode(text);
    if decoded.len() > max_bytes {
        return None;
    }
    Some(Cow::Owned(decoded))
}

fn decoded_text(text: &str, max_bytes: usize) -> Option<Cow<'_, str>> {
    match decoded_bytes(text, max_bytes)? {
        Cow::Borrowed(_) => Some(Cow::Borrowed(text)),
        Cow::Owned(bytes) => String::from_utf8(bytes).ok().map(Cow::Owned),
    }
}

fn trim_slashes(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if *first != b'/' {
            break;
        }
        bytes = rest;
    }
    while let Some((last, rest)) = bytes.split_last() {
        if *last != b'/' {
            break;
        }
        bytes = rest;
    }
    bytes
}

#[cfg(test)]
mod tests;
