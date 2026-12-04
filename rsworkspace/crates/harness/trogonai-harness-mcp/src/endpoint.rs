//! Where a remote MCP server may be reached, and what may be sent with a request.
//!
//! The first rule is that a token only travels over a link somebody cannot read.
//! `https` always qualifies; plain `http` qualifies only back to this machine,
//! on an explicit port, so a typo in a hostname cannot quietly become a
//! cleartext request to a stranger.
//!
//! The second is that a configured header may not be one the transport sets
//! itself. A caller who overrides `content-length` or `mcp-session-id` is not
//! adding a header, they are breaking the framing or borrowing another session,
//! and the transport has no way to notice afterwards.

use crate::contract::HttpHeader;
use crate::uri;

mod constants;
pub use constants::{RESERVED_HEADER_PREFIX, RESERVED_HEADERS};

/// Why a URL is not somewhere the runtime will talk to a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EndpointError {
    /// The text is not a URL naming a host, or carries a part a server endpoint
    /// may not carry.
    #[error("the endpoint is not a URL naming a host")]
    Invalid,
    /// The URL names somewhere a request would cross the network in the clear.
    #[error("the endpoint would carry credentials in the clear")]
    Insecure,
}

/// Why a configured header may not be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HeaderError {
    /// The name is not an HTTP token.
    #[error("the header name is not an HTTP token")]
    InvalidName,
    /// The value carries a control byte, which would end the header early.
    #[error("the header value carries a control byte")]
    InvalidValue,
    /// The same header was configured twice.
    #[error("the header is configured more than once")]
    Duplicate,
    /// The transport sets this header itself.
    #[error("the header is one the transport sets itself")]
    Reserved,
}

/// Whether the runtime will send a request to this URL.
///
/// # Errors
///
/// [`EndpointError::Invalid`] when the text does not parse as a URL naming a
/// host, or names a user, a password or a fragment, none of which belong in a
/// server endpoint. [`EndpointError::Insecure`] when the request would leave
/// this machine unencrypted.
pub fn validate_endpoint(url: &str) -> Result<(), EndpointError> {
    let parsed = uri::parse(url).map_err(|_| EndpointError::Invalid)?;
    if parsed.user.is_some() || parsed.password.is_some() || parsed.fragment.is_some() {
        return Err(EndpointError::Invalid);
    }
    if parsed.host.is_none() {
        return Err(EndpointError::Invalid);
    }
    if parsed.scheme.eq_ignore_ascii_case("https") {
        return Ok(());
    }
    if !parsed.scheme.eq_ignore_ascii_case("http") || parsed.port.is_none() {
        return Err(EndpointError::Insecure);
    }

    let host = parsed
        .host_bytes(uri::MAX_HOST_NAME_BYTES)
        .ok_or(EndpointError::Invalid)?;
    if host.as_ref() == b"127.0.0.1" || host.eq_ignore_ascii_case(b"localhost") || host.as_ref() == b"[::1]" {
        return Ok(());
    }
    Err(EndpointError::Insecure)
}

/// Whether every configured header may be sent as written.
///
/// # Errors
///
/// [`HeaderError`] for the first header that does not hold up, in the order the
/// reference checks them: the name, then the value, then whether the transport
/// owns the name, then whether an earlier header already claimed it.
pub fn validate_static_headers(headers: &[HttpHeader]) -> Result<(), HeaderError> {
    for (index, header) in headers.iter().enumerate() {
        if !is_http_token(&header.name) {
            return Err(HeaderError::InvalidName);
        }
        validate_header_value(&header.value)?;
        if is_reserved_header(&header.name) {
            return Err(HeaderError::Reserved);
        }
        if headers[..index]
            .iter()
            .any(|previous| previous.name.eq_ignore_ascii_case(&header.name))
        {
            return Err(HeaderError::Duplicate);
        }
    }
    Ok(())
}

/// Whether a header value survives being written into a request.
///
/// # Errors
///
/// [`HeaderError::InvalidValue`] when the value carries a control byte. A
/// newline would end the header and start another one the caller did not write.
pub fn validate_header_value(value: &str) -> Result<(), HeaderError> {
    if value.bytes().any(|byte| (byte < 0x20 && byte != b'\t') || byte == 0x7f) {
        return Err(HeaderError::InvalidValue);
    }
    Ok(())
}

/// Whether the transport sets this header itself.
#[must_use]
pub fn is_reserved_header(name: &str) -> bool {
    RESERVED_HEADERS
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
        || name.len() >= RESERVED_HEADER_PREFIX.len()
            && name[..RESERVED_HEADER_PREFIX.len()].eq_ignore_ascii_case(RESERVED_HEADER_PREFIX)
}

pub(crate) fn is_http_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

#[cfg(test)]
mod tests;
