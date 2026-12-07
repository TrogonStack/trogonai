use std::net::Ipv6Addr;

use spiffe::TrustDomain;

use crate::JwtVerifierError;
use crate::constants::{MAX_JWT_AUDIENCE_BYTES, SPECIAL_URL_SCHEMES};

/// The one audience a verifier identifies with: an absolute URI naming a single
/// service, such as `spiffe://prod.example.com/reports`.
///
/// A bare trust domain (`example.org`, `spiffe://example.org`,
/// `spiffe://example.org/`), a bare word such as `production` and anything
/// without a scheme and an authority naming a host cannot be built, nor can a
/// `spiffe` audience with a query or fragment, so a verifier can never be
/// configured with an audience broad enough to be replayed elsewhere. The
/// authority must be a well-formed RFC 3986 authority, and an `http`-like
/// audience must also name the same host to the WHATWG URL parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtAudience(String);

impl JwtAudience {
    pub fn new(value: &str) -> Result<Self, JwtVerifierError> {
        if value.is_empty()
            || value.len() > MAX_JWT_AUDIENCE_BYTES
            || value.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(JwtVerifierError::AudienceInvalid);
        }
        let Some((scheme, rest)) = value.split_once("://") else {
            return Err(if TrustDomain::new(value.to_ascii_lowercase()).is_ok() {
                JwtVerifierError::AudienceIsTrustDomain
            } else {
                JwtVerifierError::AudienceNotSpecific
            });
        };
        if !is_scheme(scheme) {
            return Err(JwtVerifierError::AudienceNotSpecific);
        }
        let authority_and_path = rest.trim_end_matches('/');
        if scheme.eq_ignore_ascii_case("spiffe") {
            if authority_and_path.contains(['?', '#']) {
                return Err(JwtVerifierError::AudienceNotSpecific);
            }
            if !authority_and_path.contains('/') {
                return Err(JwtVerifierError::AudienceIsTrustDomain);
            }
        }
        let authority = authority_and_path
            .split_once(['/', '?', '#'])
            .map_or(authority_and_path, |(authority, _)| authority);
        let host = authority_host(authority)?;
        if host.is_empty() {
            return Err(JwtVerifierError::AudienceNotSpecific);
        }
        // Web clients read `http`-like URLs with the WHATWG parser, whose host
        // rules (legacy IPv4 forms such as `127.1`, IDNA) differ from RFC 3986:
        // an audience it would read as another host, or not at all, is refused.
        if SPECIAL_URL_SCHEMES
            .iter()
            .any(|special| scheme.eq_ignore_ascii_case(special))
            && !url::Url::parse(value).is_ok_and(|parsed| whatwg_host_matches(&parsed, host))
        {
            return Err(JwtVerifierError::AudienceInvalid);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether the WHATWG parser read the same host as `host`, the RFC 3986 host
/// of the audience: the same IPv6 address, or the same name up to ASCII case.
/// A name it rewrote, such as the IPv4 shorthand `0x7f.1` read as `127.0.0.1`,
/// does not match.
fn whatwg_host_matches(parsed: &url::Url, host: &str) -> bool {
    match parsed.host() {
        Some(url::Host::Ipv6(address)) => host.parse::<Ipv6Addr>().is_ok_and(|raw| raw == address),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case(host),
        Some(url::Host::Ipv4(address)) => address.to_string() == host,
        None => false,
    }
}

/// The host of an RFC 3986 authority (`[userinfo@]host[:port]`), refusing an
/// authority that is not one: a character outside the URI grammar such as `\`,
/// which WHATWG parsers read as a path separator, a malformed `%` escape, an
/// IP literal that is not an IPv6 address, or a port that is not a number up
/// to 65535. A host may not be percent-encoded at all: WHATWG parsers decode
/// it, RFC 3986 does not, so `%40` would name a different host to each.
fn authority_host(authority: &str) -> Result<&str, JwtVerifierError> {
    let (userinfo, host_port) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (host, port) = match host_port.strip_prefix('[') {
        Some(literal) => {
            let (address, after) = literal.split_once(']').ok_or(JwtVerifierError::AudienceInvalid)?;
            if !address.is_empty() && address.parse::<Ipv6Addr>().is_err() {
                return Err(JwtVerifierError::AudienceInvalid);
            }
            let port = if after.is_empty() {
                after
            } else {
                after.strip_prefix(':').ok_or(JwtVerifierError::AudienceInvalid)?
            };
            (address, port)
        }
        None => {
            let (host, port) = host_port.split_once(':').unwrap_or((host_port, ""));
            if host.contains('%') || !is_uri_text(host, b"") {
                return Err(JwtVerifierError::AudienceInvalid);
            }
            (host, port)
        }
    };
    let port_is_valid =
        port.is_empty() || (port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok());
    if !is_uri_text(userinfo, b":") || !port_is_valid {
        return Err(JwtVerifierError::AudienceInvalid);
    }
    Ok(host)
}

/// Whether `text` uses only RFC 3986 unreserved characters, sub-delims,
/// well-formed `%HH` escapes, and the bytes in `extra`.
fn is_uri_text(text: &str, extra: &[u8]) -> bool {
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        let allowed = match byte {
            b'%' => {
                bytes.next().is_some_and(|high| high.is_ascii_hexdigit())
                    && bytes.next().is_some_and(|low| low.is_ascii_hexdigit())
            }
            _ => byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=".contains(&byte) || extra.contains(&byte),
        };
        if !allowed {
            return false;
        }
    }
    true
}

fn is_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}
