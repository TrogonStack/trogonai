//! Which URLs the fetch tool is allowed to go to, and where a redirect may lead.
//!
//! The check is on the address, not on the name. A name that resolves to a
//! private address is caught by [`is_public_address`] at connect time; what is
//! caught here is every way of writing the address down that would have got
//! past a name check: decimal literals, embedded IPv4, a trailing root dot, a
//! percent-encoded host, a single label that a search domain would complete.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use thiserror::Error;
use trogonai_harness_text::ascii::is_whitespace;

mod constants;
pub use constants::MAX_URL_BYTES;

/// Why a URL or a redirect was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum UrlRejectionError {
    /// Longer than [`MAX_URL_BYTES`].
    #[error("the url is longer than {MAX_URL_BYTES} bytes")]
    UrlTooLong,
    /// Nothing was given.
    #[error("the url is empty")]
    EmptyUrl,
    /// Something other than `http` or `https`.
    #[error("only http and https urls can be fetched")]
    UnsupportedScheme,
    /// A scheme with nothing after it.
    #[error("the url has no host")]
    MissingHost,
    /// A `user@host` form, which carries a credential into a request.
    #[error("the url carries credentials")]
    CredentialedUrl,
    /// A host with no dot in it, which a search domain would complete.
    #[error("the host is a single label")]
    SingleLabelHost,
    /// A host that is not a hostname.
    #[error("the host is malformed")]
    MalformedHost,
    /// A `Location` header that is not a URL or a reference to one.
    #[error("the redirect location is malformed")]
    MalformedLocation,
    /// A `%` not followed by two hex digits.
    #[error("the url has malformed percent encoding")]
    MalformedPercentEncoding,
    /// A host written with percent escapes, which hides what it says.
    #[error("the host is percent encoded")]
    PercentEncodedHost,
    /// A host outside ASCII, which two readers may not agree on.
    #[error("the host is not ascii")]
    UnicodeHost,
    /// A byte below `0x20`, or `0x7f`.
    #[error("the url has a control byte in it")]
    ControlByte,
    /// A space in the path or the query, which would split the request line.
    #[error("the request target has whitespace in it")]
    RequestTargetWhitespace,
    /// A port that is not a number under 65536.
    #[error("the port is not a number")]
    InvalidPort,
    /// A host that is trying to be an IPv4 address and failing.
    #[error("the host is a malformed ipv4 address")]
    InvalidIpv4,
    /// An IPv6 literal with a `%` scope id, which names a local interface.
    #[error("the host carries a scope id")]
    ScopeIdRejected,
    /// An address that is not on the public internet.
    #[error("the address is not public")]
    NonPublicAddress,
    /// A redirect to a different port than the one already connected to.
    #[error("the redirect changes the port")]
    PortChanged,
    /// A redirect to a different scheme than the one already connected with.
    #[error("the redirect changes the protocol")]
    ProtocolChanged,
}

/// The name [`UrlRejectionError`] had before every error type ended in `Error`.
pub type UrlRejection = UrlRejectionError;

impl UrlRejectionError {
    /// The token a failure body names this refusal by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::UrlTooLong => "UrlTooLong",
            Self::EmptyUrl => "EmptyUrl",
            Self::UnsupportedScheme => "UnsupportedScheme",
            Self::MissingHost => "MissingHost",
            Self::CredentialedUrl => "CredentialedUrl",
            Self::SingleLabelHost => "SingleLabelHost",
            Self::MalformedHost => "MalformedHost",
            Self::MalformedLocation => "MalformedLocation",
            Self::MalformedPercentEncoding => "MalformedPercentEncoding",
            Self::PercentEncodedHost => "PercentEncodedHost",
            Self::UnicodeHost => "UnicodeHost",
            Self::ControlByte => "ControlByte",
            Self::RequestTargetWhitespace => "RequestTargetWhitespace",
            Self::InvalidPort => "InvalidPort",
            Self::InvalidIpv4 => "InvalidIpv4",
            Self::ScopeIdRejected => "ScopeIdRejected",
            Self::NonPublicAddress => "NonPublicAddress",
            Self::PortChanged => "PortChanged",
            Self::ProtocolChanged => "ProtocolChanged",
        }
    }
}

/// The two schemes a fetch can be made over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// Cleartext.
    Http,
    /// Over TLS.
    Https,
}

impl Scheme {
    /// The port a URL of this scheme means when it does not say one.
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    /// How the scheme is written in a URL.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// A URL that has been through the policy and may be fetched.
///
/// There is no way to build one but [`normalize`], which is the point: a
/// `ValidatedUrl` in hand is the proof that the checks ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedUrl {
    scheme: Scheme,
    canonical_host: String,
    port: u16,
    path_query: String,
    retrieval_url: String,
    literal_address: Option<IpAddr>,
}

impl ValidatedUrl {
    /// The scheme the request will be made over.
    #[must_use]
    pub const fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The host, lowercased, with any trailing root dot taken off.
    #[must_use]
    pub fn canonical_host(&self) -> &str {
        &self.canonical_host
    }

    /// The port the request will be made to.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// A port equal to the scheme's default is left out, so that the same
    /// destination written two ways compares equal.
    #[must_use]
    pub const fn explicit_port(&self) -> Option<u16> {
        if self.port == self.scheme.default_port() {
            None
        } else {
            Some(self.port)
        }
    }

    /// The request target: the path and the query, without the fragment.
    #[must_use]
    pub fn path_query(&self) -> &str {
        &self.path_query
    }

    /// The whole URL, written back out the one way this policy writes it.
    #[must_use]
    pub fn retrieval_url(&self) -> &str {
        &self.retrieval_url
    }

    /// The address the host already is, when the host was written as one.
    ///
    /// A host that is a literal address has already been checked against the
    /// private ranges here, so the fetcher does not resolve it and does not
    /// check it twice.
    #[must_use]
    pub const fn literal_address(&self) -> Option<IpAddr> {
        self.literal_address
    }
}

/// Where a `Location` header leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Redirect {
    /// Same host: the fetcher follows it on the connection it already has.
    Follow(Box<ValidatedUrl>),
    /// A different host, which is a new fetch and a new admission decision.
    CrossHost(String),
}

struct ParsedAuthority<'url> {
    host: &'url str,
    port: Option<u16>,
    is_ipv6_literal: bool,
}

struct CanonicalHost {
    host: String,
    literal_address: Option<IpAddr>,
}

/// Puts `raw_url` into the one form the fetcher works with, or refuses it.
///
/// Every URL comes out `https`, whichever scheme went in, and a cleartext
/// default port comes out as the TLS one. A tool that reads the web on
/// somebody's behalf has no reason to read it in the clear.
///
/// # Errors
///
/// [`UrlRejectionError`] naming the first thing wrong with it.
pub fn normalize(raw_url: &str) -> Result<ValidatedUrl, UrlRejectionError> {
    if raw_url.is_empty() {
        return Err(UrlRejectionError::EmptyUrl);
    }
    if raw_url.len() > MAX_URL_BYTES {
        return Err(UrlRejectionError::UrlTooLong);
    }
    reject_control_bytes(raw_url)?;
    validate_percent_encoding(raw_url)?;

    let scheme_end = raw_url.find("://").ok_or(UrlRejectionError::UnsupportedScheme)?;
    let raw_scheme = &raw_url[..scheme_end];
    let input_scheme = if raw_scheme.eq_ignore_ascii_case("http") {
        Scheme::Http
    } else if raw_scheme.eq_ignore_ascii_case("https") {
        Scheme::Https
    } else {
        return Err(UrlRejectionError::UnsupportedScheme);
    };

    let authority_start = scheme_end + "://".len();
    let authority_end = authority_end(raw_url, authority_start);
    if authority_end == authority_start {
        return Err(UrlRejectionError::MissingHost);
    }

    let authority = &raw_url[authority_start..authority_end];
    if authority.contains('@') {
        return Err(UrlRejectionError::CredentialedUrl);
    }

    let parsed = parse_authority(authority)?;
    let host = canonicalize_host(parsed.host, parsed.is_ipv6_literal)?;

    let scheme = Scheme::Https;
    let port = normalized_port(input_scheme, parsed.port);
    let path_query = normalize_path_query(strip_fragment(&raw_url[authority_end..]))?;
    let explicit_port = (port != scheme.default_port()).then_some(port);
    let retrieval_url = retrieval_url(scheme, &host.host, explicit_port, &path_query);

    Ok(ValidatedUrl {
        scheme,
        canonical_host: host.host,
        port,
        path_query,
        retrieval_url,
        literal_address: host.literal_address,
    })
}

/// Whether `address` is one the fetch tool is allowed to connect to.
///
/// The fetcher calls this again on whatever the resolver answers, because the
/// name in the URL and the address behind it are two separate claims.
#[must_use]
pub fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip4) => is_public_ipv4(ip4),
        IpAddr::V6(ip6) => is_public_ipv6(ip6),
    }
}

/// Resolves a `Location` header against the URL it came from.
///
/// Dropping the `www.` label, or adding it, is the one host change that counts as staying put.
///
/// # Errors
pub fn redirect_target(current: &ValidatedUrl, location: &str) -> Result<Redirect, UrlRejectionError> {
    if location.is_empty() {
        return Err(UrlRejectionError::MalformedLocation);
    }
    reject_control_bytes(location)?;

    let absolute = absolute_redirect_url(current, location)?;
    let target = normalize(&absolute).map_err(|rejection| match rejection {
        UrlRejectionError::UnsupportedScheme
        | UrlRejectionError::CredentialedUrl
        | UrlRejectionError::ScopeIdRejected
        | UrlRejectionError::ControlByte
        | UrlRejectionError::RequestTargetWhitespace
        | UrlRejectionError::UrlTooLong
        | UrlRejectionError::NonPublicAddress => rejection,
        _ => UrlRejectionError::MalformedLocation,
    })?;

    if target.scheme != current.scheme {
        return Err(UrlRejectionError::ProtocolChanged);
    }
    if target.port != current.port {
        return Err(UrlRejectionError::PortChanged);
    }

    if same_host_or_optional_www(&current.canonical_host, &target.canonical_host) {
        return Ok(Redirect::Follow(Box::new(target)));
    }
    Ok(Redirect::CrossHost(target.retrieval_url))
}

fn normalized_port(input_scheme: Scheme, explicit_port: Option<u16>) -> u16 {
    match explicit_port {
        Some(port) if input_scheme == Scheme::Http && port == Scheme::Http.default_port() => {
            Scheme::Https.default_port()
        }
        Some(port) => port,
        None => Scheme::Https.default_port(),
    }
}

fn authority_end(url: &str, start: usize) -> usize {
    url[start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |offset| start + offset)
}

fn parse_authority(authority: &str) -> Result<ParsedAuthority<'_>, UrlRejectionError> {
    if authority.is_empty() {
        return Err(UrlRejectionError::MissingHost);
    }
    if authority.starts_with('[') {
        let end = authority.find(']').ok_or(UrlRejectionError::MalformedHost)?;
        if end == 1 {
            return Err(UrlRejectionError::MissingHost);
        }
        let host = &authority[1..end];
        if host.contains('%') {
            return Err(UrlRejectionError::ScopeIdRejected);
        }
        let rest = &authority[end + 1..];
        if rest.is_empty() {
            return Ok(ParsedAuthority {
                host,
                port: None,
                is_ipv6_literal: true,
            });
        }
        let port = rest
            .strip_prefix(':')
            .ok_or(UrlRejectionError::MalformedHost)
            .and_then(parse_port)?;
        return Ok(ParsedAuthority {
            host,
            port: Some(port),
            is_ipv6_literal: true,
        });
    }

    match authority.rfind(':') {
        Some(0) => Err(UrlRejectionError::MissingHost),
        Some(colon) => Ok(ParsedAuthority {
            host: &authority[..colon],
            port: Some(parse_port(&authority[colon + 1..])?),
            is_ipv6_literal: false,
        }),
        None => Ok(ParsedAuthority {
            host: authority,
            port: None,
            is_ipv6_literal: false,
        }),
    }
}

fn parse_port(raw: &str) -> Result<u16, UrlRejectionError> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(UrlRejectionError::InvalidPort);
    }
    raw.parse().map_err(|_| UrlRejectionError::InvalidPort)
}

fn canonicalize_host(raw_host: &str, is_ipv6_literal: bool) -> Result<CanonicalHost, UrlRejectionError> {
    if raw_host.is_empty() {
        return Err(UrlRejectionError::MissingHost);
    }
    if raw_host.contains('%') {
        return Err(UrlRejectionError::PercentEncodedHost);
    }

    for byte in raw_host.bytes() {
        if byte < 0x20 || byte == 0x7f {
            return Err(UrlRejectionError::ControlByte);
        }
        if byte >= 0x80 {
            return Err(UrlRejectionError::UnicodeHost);
        }
        if byte == b' ' || byte == b'\\' || byte == b'/' {
            return Err(UrlRejectionError::MalformedHost);
        }
    }

    if is_ipv6_literal {
        let ip6: Ipv6Addr = raw_host.parse().map_err(|_| UrlRejectionError::MalformedHost)?;
        let address = IpAddr::V6(ip6);
        if !is_public_address(address) {
            return Err(UrlRejectionError::NonPublicAddress);
        }
        return Ok(CanonicalHost {
            host: raw_host.to_ascii_lowercase(),
            literal_address: Some(address),
        });
    }

    let without_root = strip_one_root_dot(raw_host);
    if without_root.is_empty() {
        return Err(UrlRejectionError::MalformedHost);
    }

    match parse_strict_ipv4(without_root) {
        Ok(ip4) => {
            let address = IpAddr::V4(ip4);
            if !is_public_address(address) {
                return Err(UrlRejectionError::NonPublicAddress);
            }
            return Ok(CanonicalHost {
                host: without_root.to_ascii_lowercase(),
                literal_address: Some(address),
            });
        }
        Err(Ipv4Parse::Invalid) => return Err(UrlRejectionError::InvalidIpv4),
        Err(Ipv4Parse::NotIpv4) => {}
    }

    if looks_like_ambiguous_ipv4(without_root) {
        return Err(UrlRejectionError::InvalidIpv4);
    }
    if !without_root.contains('.') {
        return Err(UrlRejectionError::SingleLabelHost);
    }

    validate_hostname_grammar(without_root)?;
    let lower = without_root.to_ascii_lowercase();
    if is_blocked_hostname(&lower) {
        return Err(UrlRejectionError::NonPublicAddress);
    }
    Ok(CanonicalHost {
        host: lower,
        literal_address: None,
    })
}

fn strip_one_root_dot(host: &str) -> &str {
    match host.strip_suffix('.') {
        Some(without) if !without.is_empty() => without,
        _ => host,
    }
}

fn validate_hostname_grammar(host: &str) -> Result<(), UrlRejectionError> {
    let mut label_len = 0usize;
    let mut previous = 0u8;
    for byte in host.bytes() {
        if byte == b'.' {
            if label_len == 0 || label_len > 63 || !previous.is_ascii_alphanumeric() {
                return Err(UrlRejectionError::MalformedHost);
            }
            label_len = 0;
            previous = byte;
            continue;
        }
        if !byte.is_ascii_alphanumeric() && byte != b'-' {
            return Err(UrlRejectionError::MalformedHost);
        }
        if label_len == 0 && byte == b'-' {
            return Err(UrlRejectionError::MalformedHost);
        }
        label_len += 1;
        previous = byte;
    }
    if label_len == 0 || label_len > 63 || !previous.is_ascii_alphanumeric() {
        return Err(UrlRejectionError::MalformedHost);
    }
    Ok(())
}

fn is_blocked_hostname(host: &str) -> bool {
    const EXACT: [&str; 4] = [
        "localhost",
        "localhost.localdomain",
        "metadata.google.internal",
        "metadata.goog",
    ];
    const SUFFIXES: [&str; 4] = [".localhost", ".local", ".localdomain", ".internal"];

    EXACT.contains(&host)
        || SUFFIXES
            .iter()
            .any(|suffix| host.len() > suffix.len() && host.ends_with(suffix))
}

enum Ipv4Parse {
    NotIpv4,
    Invalid,
}

fn parse_strict_ipv4(host: &str) -> Result<Ipv4Addr, Ipv4Parse> {
    let mut octets = [0u8; 4];
    let mut count = 0usize;
    for part in host.split('.') {
        if count == 4 {
            return Err(Ipv4Parse::Invalid);
        }
        if part.is_empty() {
            return Err(Ipv4Parse::NotIpv4);
        }
        if part.len() > 1 && part.starts_with('0') {
            return Err(Ipv4Parse::Invalid);
        }
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(Ipv4Parse::NotIpv4);
        }
        octets[count] = part.parse().map_err(|_| Ipv4Parse::Invalid)?;
        count += 1;
    }
    if count == 4 {
        return Ok(Ipv4Addr::from(octets));
    }
    if count > 1 {
        return Err(Ipv4Parse::Invalid);
    }
    Err(Ipv4Parse::NotIpv4)
}

fn looks_like_ambiguous_ipv4(host: &str) -> bool {
    if host.contains("0x") || host.contains("0X") {
        return true;
    }

    let mut labels = 0usize;
    let mut numeric_labels = 0usize;
    for label in host.split('.') {
        labels += 1;
        if label.is_empty() {
            return true;
        }
        if label.bytes().all(|byte| byte.is_ascii_digit()) {
            numeric_labels += 1;
        }
    }
    (numeric_labels == labels && labels > 1) || (labels == 4 && numeric_labels > 0)
}

fn reject_control_bytes(value: &str) -> Result<(), UrlRejectionError> {
    if value.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(UrlRejectionError::ControlByte);
    }
    Ok(())
}

fn validate_percent_encoding(value: &str) -> Result<(), UrlRejectionError> {
    let bytes = value.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        if index + 2 >= bytes.len() || !bytes[index + 1].is_ascii_hexdigit() || !bytes[index + 2].is_ascii_hexdigit() {
            return Err(UrlRejectionError::MalformedPercentEncoding);
        }
        index += 3;
    }
    Ok(())
}

fn strip_fragment(path_query_fragment: &str) -> &str {
    match path_query_fragment.find('#') {
        Some(end) => &path_query_fragment[..end],
        None => path_query_fragment,
    }
}

fn normalize_path_query(path_query: &str) -> Result<String, UrlRejectionError> {
    if path_query.bytes().any(is_whitespace) {
        return Err(UrlRejectionError::RequestTargetWhitespace);
    }
    if path_query.is_empty() {
        return Ok("/".to_owned());
    }
    if path_query.starts_with('?') {
        return Ok(format!("/{path_query}"));
    }
    Ok(path_query.to_owned())
}

fn retrieval_url(scheme: Scheme, host: &str, explicit_port: Option<u16>, path_query: &str) -> String {
    let mut out = String::new();
    out.push_str(scheme.text());
    out.push_str("://");
    if host.contains(':') {
        out.push('[');
        out.push_str(host);
        out.push(']');
    } else {
        out.push_str(host);
    }
    if let Some(port) = explicit_port {
        let _ = write!(&mut out, ":{port}");
    }
    out.push_str(path_query);
    out
}

fn absolute_redirect_url(current: &ValidatedUrl, location: &str) -> Result<String, UrlRejectionError> {
    let without_fragment = strip_fragment(location);
    if without_fragment.is_empty() {
        return Ok(current.retrieval_url.clone());
    }

    if without_fragment.starts_with("http://") || without_fragment.starts_with("https://") {
        return Ok(without_fragment.to_owned());
    }
    if without_fragment.starts_with("//") {
        return Ok(format!("{}:{without_fragment}", current.scheme.text()));
    }
    if has_unsupported_absolute_scheme(without_fragment) {
        return Err(UrlRejectionError::UnsupportedScheme);
    }

    if without_fragment.starts_with('/') {
        return Ok(retrieval_url(
            current.scheme,
            &current.canonical_host,
            current.explicit_port(),
            without_fragment,
        ));
    }

    let merged = merge_relative_path(&current.path_query, without_fragment);
    Ok(retrieval_url(
        current.scheme,
        &current.canonical_host,
        current.explicit_port(),
        &merged,
    ))
}

fn has_unsupported_absolute_scheme(value: &str) -> bool {
    let Some(colon) = value.find(':') else {
        return false;
    };
    let slash = value.find('/').unwrap_or(value.len());
    let question = value.find('?').unwrap_or(value.len());
    colon < slash && colon < question
}

fn merge_relative_path(current_path_query: &str, relative: &str) -> String {
    let current_path_end = current_path_query.find('?').unwrap_or(current_path_query.len());
    let current_path = &current_path_query[..current_path_end];
    let base_end = current_path.rfind('/').map_or(0, |slash| slash + 1);
    let query_start = relative.find('?').unwrap_or(relative.len());

    let joined = format!("{}{}", &current_path[..base_end], &relative[..query_start]);
    let mut normalized = remove_dot_segments(&joined);
    normalized.push_str(&relative[query_start..]);
    normalized
}

fn remove_dot_segments(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            segments.pop();
            continue;
        }
        segments.push(segment);
    }

    let mut out = String::from("/");
    out.push_str(&segments.join("/"));
    if path.ends_with('/') && !segments.is_empty() {
        out.push('/');
    }
    out
}

fn same_host_or_optional_www(left: &str, right: &str) -> bool {
    left == right || strip_one_www(left) == strip_one_www(right)
}

fn strip_one_www(host: &str) -> &str {
    match host.strip_prefix("www.") {
        Some(rest) if !rest.is_empty() => rest,
        _ => host,
    }
}

fn is_public_ipv4(address: Ipv4Addr) -> bool {
    const BLOCKED: [(Ipv4Addr, u32); 15] = [
        (Ipv4Addr::new(0, 0, 0, 0), 8),
        (Ipv4Addr::new(10, 0, 0, 0), 8),
        (Ipv4Addr::new(100, 64, 0, 0), 10),
        (Ipv4Addr::new(127, 0, 0, 0), 8),
        (Ipv4Addr::new(169, 254, 0, 0), 16),
        (Ipv4Addr::new(172, 16, 0, 0), 12),
        (Ipv4Addr::new(192, 0, 0, 0), 24),
        (Ipv4Addr::new(192, 0, 2, 0), 24),
        (Ipv4Addr::new(192, 88, 99, 0), 24),
        (Ipv4Addr::new(192, 168, 0, 0), 16),
        (Ipv4Addr::new(198, 18, 0, 0), 15),
        (Ipv4Addr::new(198, 51, 100, 0), 24),
        (Ipv4Addr::new(203, 0, 113, 0), 24),
        (Ipv4Addr::new(224, 0, 0, 0), 4),
        (Ipv4Addr::new(240, 0, 0, 0), 4),
    ];
    !BLOCKED
        .iter()
        .any(|(prefix, bits)| ipv4_in_cidr(address, *prefix, *bits))
}

fn ipv4_in_cidr(address: Ipv4Addr, prefix: Ipv4Addr, bits: u32) -> bool {
    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
    (address.to_bits() & mask) == (prefix.to_bits() & mask)
}

fn is_public_ipv6(address: Ipv6Addr) -> bool {
    // DNS64 puts a host's IPv4 address in the last 32 bits of the NAT64
    // well-known prefix 64:ff9b::/96 (RFC 6052), and the gateway forwards the
    // packet there, so the IPv4 rule decides. The local-use prefix
    // 64:ff9b:1::/48 (RFC 8215) stays non-public: the network chooses where it
    // translates. Mirrors `is_globally_routable_ipv6` in `trogon-aauth-verify`.
    if let [0x0064, 0xff9b, 0, 0, 0, 0, high, low] = address.segments() {
        return is_public_ipv4(Ipv4Addr::from_bits((u32::from(high) << 16) | u32::from(low)));
    }

    let bytes = address.octets();
    let global_unicast = bytes[0] & 0xe0 == 0x20;

    if let Some(ip4) = embedded_ipv4(address) {
        return is_public_ipv4(ip4) && global_unicast;
    }

    if !global_unicast {
        return false;
    }
    if bytes[0] == 0x20 && bytes[1] == 0x01 && bytes[2] & 0xfe == 0x00 {
        return false;
    }
    if bytes[0] == 0x20 && bytes[1] == 0x01 && bytes[2] == 0x0d && bytes[3] == 0xb8 {
        return false;
    }
    if bytes[0] == 0x20 && bytes[1] == 0x02 {
        return false;
    }
    if bytes[0] == 0x3f && bytes[1] & 0xf0 == 0xf0 {
        return false;
    }
    true
}

/// The IPv4 address an IPv6 one is carrying, mapped or compatible.
///
/// Both forms sit under `::/96`, so neither is ever global unicast and both are
/// refused. Reading the embedded address out anyway is what makes the refusal
/// say `NonPublicAddress` rather than something vaguer.
fn embedded_ipv4(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let bytes = address.octets();
    let leading_zeroes = bytes[..10].iter().all(|byte| *byte == 0);
    let compatible = leading_zeroes && bytes[10] == 0 && bytes[11] == 0;
    let mapped = leading_zeroes && bytes[10] == 0xff && bytes[11] == 0xff;
    (compatible || mapped).then(|| Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]))
}

#[cfg(test)]
mod tests;
