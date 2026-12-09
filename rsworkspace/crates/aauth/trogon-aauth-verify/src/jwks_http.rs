//! HTTP well-known JWKS resolver.
//!
//! Fetches `{iss}/.well-known/{dwk}` per the AAuth draft's discovery
//! mechanism. `iss` is the only input the `JwksResolver` trait hands us, so
//! this resolver is configured with an ordered list of well-known filenames
//! to try and returns the first one that parses. `iss` is attacker-influenced
//! (it comes from an unverified JWT claim before signature checking), so the
//! resolver never trusts it beyond building a URL: it rejects non-https
//! issuers outright, refuses names that resolve to non-global addresses, and
//! bounds both the read timeout and response body size so a hostile or slow
//! endpoint cannot stall or exhaust verification.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use trogon_identity_types::aauth::{DWK_AGENT, DWK_PERSON, DWK_RESOURCE};

use crate::constants::{DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_REQUEST_TIMEOUT};
use crate::jwks::{JwksError, JwksResolver};

/// Non-zero response-size cap for a single well-known JWKS fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxResponseBytes(u64);

impl MaxResponseBytes {
    pub fn new(bytes: u64) -> Result<Self, MaxResponseBytesError> {
        if bytes == 0 {
            return Err(MaxResponseBytesError::Zero);
        }
        Ok(Self(bytes))
    }

    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

impl Default for MaxResponseBytes {
    fn default() -> Self {
        Self(DEFAULT_MAX_RESPONSE_BYTES)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MaxResponseBytesError {
    #[error("max response bytes must be non-zero")]
    Zero,
}

/// Non-zero request timeout for a single well-known JWKS fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTimeout(Duration);

impl RequestTimeout {
    pub fn new(duration: Duration) -> Result<Self, RequestTimeoutError> {
        if duration.is_zero() {
            return Err(RequestTimeoutError::Zero);
        }
        Ok(Self(duration))
    }

    #[must_use]
    pub fn get(self) -> Duration {
        self.0
    }
}

impl Default for RequestTimeout {
    fn default() -> Self {
        Self(DEFAULT_REQUEST_TIMEOUT)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RequestTimeoutError {
    #[error("request timeout must be non-zero")]
    Zero,
}

/// A single `dwk` (discoverable-well-known) filename tried against
/// `{iss}/.well-known/{dwk}`. Wrapping the primitive stops a caller from
/// passing an already-joined path or a leading slash by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WellKnownDwk(String);

impl WellKnownDwk {
    pub fn new(raw: impl Into<String>) -> Result<Self, WellKnownDwkError> {
        let value = raw.into();
        if value.trim().is_empty() {
            return Err(WellKnownDwkError::Empty);
        }
        if value.contains('/') {
            return Err(WellKnownDwkError::ContainsSlash(value));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WellKnownDwkError {
    #[error("well-known dwk filename must not be empty")]
    Empty,
    #[error("well-known dwk filename must not contain '/': {0:?}")]
    ContainsSlash(String),
}

/// Builds the default `dwk` fallback order from the built-in AAuth constants.
#[allow(clippy::expect_used)]
fn default_dwk_order() -> Vec<WellKnownDwk> {
    [DWK_AGENT, DWK_RESOURCE, DWK_PERSON]
        .into_iter()
        // DWK_AGENT/DWK_RESOURCE/DWK_PERSON are non-empty, slash-free filename
        // constants -- always valid WellKnownDwk values.
        .map(|dwk| WellKnownDwk::new(dwk).expect("built-in DWK constant is a valid filename"))
        .collect()
}

/// DNS resolver that delegates to the system resolver and then refuses the
/// whole answer if any address is not globally routable.
///
/// `require_https_issuer` can only vet the host *name* an issuer spells. This
/// guard vets the addresses the connection will actually use, so wildcard DNS
/// services (`127.0.0.1.nip.io`), attacker-controlled records pointing at
/// private ranges, and DNS rebinding are all covered by the same check.
///
/// With `enforce` off (pinned issuers) it passes the answer through unchanged.
struct GuardedDnsResolver {
    inner: Arc<dyn Resolve>,
    enforce: bool,
}

impl Resolve for GuardedDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let inner = Arc::clone(&self.inner);
        let enforce = self.enforce;
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = inner.resolve(name).await?.collect();
            // The request error that carries this refusal already names the
            // issuer URL, so the message only needs the offending address.
            match addrs.iter().find(|addr| enforce && !is_globally_routable(addr.ip())) {
                Some(addr) => Err(format!("resolved address {} is not globally routable", addr.ip()).into()),
                _ => Ok(Box::new(addrs.into_iter()) as Addrs),
            }
        })
    }
}

/// System DNS resolution via `getaddrinfo`, used as the guarded resolver's
/// inner source of addresses (reqwest's own `GaiResolver` is not public).
struct SystemDnsResolver;

impl Resolve for SystemDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await
                .map_err(|e| format!("DNS resolution failed for {:?}: {e}", name.as_str()))?
                .collect();
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Whether `ip` is a globally routable unicast address.
///
/// `std`'s `IpAddr::is_global` is still unstable, so this mirrors the IANA
/// special-purpose registry: private, loopback, link-local, shared,
/// documentation, benchmarking, multicast, reserved and other non-global
/// ranges are all rejected. IPv4-mapped IPv6 and NAT64 addresses are
/// classified by the IPv4 address they embed, since that is what the
/// connection would actually reach.
fn is_globally_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_globally_routable_ipv4(v4),
        IpAddr::V6(v6) => is_globally_routable_ipv6(v6),
    }
}

fn is_globally_routable_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0                                     // 0.0.0.0/8 "this host on this network"
        || ip.is_private()                       // RFC 1918
        || (a == 100 && (64..=127).contains(&b)) // 100.64.0.0/10 shared (RFC 6598)
        || ip.is_loopback()                      // 127.0.0.0/8
        || ip.is_link_local()                    // 169.254.0.0/16
        || (a == 192 && b == 0 && c == 0)        // 192.0.0.0/24 IETF protocol assignments
        || (a == 192 && b == 88 && c == 99)      // 192.88.99.0/24 deprecated 6to4 relay
        || ip.is_documentation()                 // 192.0.2/24, 198.51.100/24, 203.0.113/24
        || (a == 198 && (b == 18 || b == 19))    // 198.18.0.0/15 benchmarking
        || ip.is_multicast()                     // 224.0.0.0/4
        || a >= 240) // 240.0.0.0/4 reserved, incl. 255.255.255.255 broadcast
}

fn is_globally_routable_ipv6(ip: Ipv6Addr) -> bool {
    // An IPv4-mapped address reaches the embedded IPv4 host, so classify it
    // as IPv4 rather than letting `::ffff:127.0.0.1` look like a global v6.
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_globally_routable_ipv4(mapped);
    }
    let s = ip.segments();
    if s[0] == 0x0064 && s[1] == 0xff9b {
        // NAT64 well-known prefix (RFC 6052): the translated destination is
        // the embedded IPv4 address, so apply the IPv4 rules to it.
        if s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
            return is_globally_routable_ipv4(Ipv4Addr::new(
                (s[6] >> 8) as u8,
                s[6] as u8,
                (s[7] >> 8) as u8,
                s[7] as u8,
            ));
        }
        // 64:ff9b:1::/48 is local-use NAT64 (RFC 8215).
        if s[2] == 1 {
            return false;
        }
    }
    !(ip.is_unspecified()
        || ip.is_loopback()
        // Deprecated IPv4-compatible addresses (`::/96`).
        || (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0)
        // Discard-only address block (RFC 6666).
        || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)
        // IETF protocol assignments (RFC 6890 `2001::/23`), which covers
        // Teredo, benchmarking and ORCHIDv2.
        || (s[0] == 0x2001 && s[1] <= 0x01ff)
        // 6to4 (RFC 3056) embeds an IPv4 address in its prefix.
        || s[0] == 0x2002
        // Documentation (RFC 3849 and RFC 9637).
        || (s[0] == 0x2001 && s[1] == 0x0db8)
        || (s[0] == 0x3fff && (s[1] & 0xf000) == 0)
        // Segment routing SIDs (RFC 9602).
        || s[0] == 0x5f00
        // Unique local (RFC 4193) and deprecated site-local (RFC 3879).
        || ip.is_unique_local()
        || (s[0] & 0xffc0) == 0xfec0
        || ip.is_unicast_link_local()
        || ip.is_multicast())
}

/// Builds the HTTP client used for JWKS fetches.
///
/// Redirects are never followed: `require_https_issuer` vets only the issuer
/// URL, so a redirect would let a hostile issuer steer the fetch to plain
/// HTTP, loopback or an IP literal. Every name is resolved through
/// `dns_resolver`; with `enforce` on, non-global addresses are refused.
///
/// With `enforce` on, every proxy is dropped, including the ones `base` picks
/// up from the environment (`HTTPS_PROXY` and the like): a proxy resolves the
/// issuer name itself, so the fetch would reach a non-global address without
/// passing the guard.
#[allow(clippy::expect_used)]
fn build_client(
    base: reqwest::ClientBuilder,
    timeout: RequestTimeout,
    dns_resolver: Arc<dyn Resolve>,
    enforce: bool,
) -> reqwest::Client {
    let builder = base;
    let builder = if enforce { builder.no_proxy() } else { builder };
    builder
        .timeout(timeout.get())
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(GuardedDnsResolver {
            inner: dns_resolver,
            enforce,
        }))
        .build()
        .expect("reqwest client with rustls-tls backend must build")
}

/// Resolves `iss -> JwkSet` by fetching `{iss}/.well-known/{dwk}` for each
/// configured `dwk` filename, in order, returning the first one that parses.
///
/// HTTPS-only: the AAuth draft requires HTTPS issuers, and `iss` is
/// attacker-influenced (read from an unverified JWT claim before signature
/// checking), so plaintext HTTP is rejected before any network call is made.
/// Resolved addresses are also checked, so a public DNS name pointing at an
/// internal address is refused before a connection is made.
pub struct HttpJwksResolver {
    client: reqwest::Client,
    dwk_order: Vec<WellKnownDwk>,
    max_response_bytes: MaxResponseBytes,
    timeout: RequestTimeout,
    /// Inner resolver the client resolves through, retained so
    /// `with_allowed_issuers` can disable the guard without changing DNS.
    dns_resolver: Arc<dyn Resolve>,
    /// When set, only these exact issuers (trailing slash ignored) may be
    /// resolved. `iss` is attacker-influenced, so deployments that know
    /// their federation partners should pin them here rather than letting
    /// any https URL drive an outbound fetch.
    allowed_issuers: Option<Vec<String>>,
}

impl HttpJwksResolver {
    /// Builds a resolver trying [`DWK_AGENT`], [`DWK_RESOURCE`], then
    /// [`DWK_PERSON`] in order, with the default timeout and response cap.
    ///
    /// # Panics
    ///
    /// Panics if the underlying `reqwest::Client` fails to build (e.g. TLS
    /// backend initialization failure) -- that indicates a broken runtime
    /// environment, not a recoverable configuration error.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(
            default_dwk_order(),
            RequestTimeout::default(),
            MaxResponseBytes::default(),
        )
    }

    /// Builds a resolver with an explicit `dwk` fallback order, request
    /// timeout, and response size cap.
    ///
    /// # Panics
    ///
    /// Panics if the underlying `reqwest::Client` fails to build.
    #[must_use]
    pub fn with_config(
        dwk_order: Vec<WellKnownDwk>,
        timeout: RequestTimeout,
        max_response_bytes: MaxResponseBytes,
    ) -> Self {
        Self::build(
            dwk_order,
            timeout,
            max_response_bytes,
            Arc::new(SystemDnsResolver),
            true,
        )
    }

    fn build(
        dwk_order: Vec<WellKnownDwk>,
        timeout: RequestTimeout,
        max_response_bytes: MaxResponseBytes,
        dns_resolver: Arc<dyn Resolve>,
        enforce: bool,
    ) -> Self {
        let client = build_client(reqwest::Client::builder(), timeout, Arc::clone(&dns_resolver), enforce);
        Self {
            client,
            dwk_order,
            max_response_bytes,
            timeout,
            dns_resolver,
            allowed_issuers: None,
        }
    }

    /// Test-only constructor that skips the public-address DNS guard so
    /// fetch/ordering tests can use a `wiremock` server on `127.0.0.1`.
    #[cfg(test)]
    fn without_dns_guard_for_test(
        dwk_order: Vec<WellKnownDwk>,
        timeout: RequestTimeout,
        max_response_bytes: MaxResponseBytes,
    ) -> Self {
        Self::build(
            dwk_order,
            timeout,
            max_response_bytes,
            Arc::new(SystemDnsResolver),
            false,
        )
    }

    /// Test-only constructor that keeps the guard but resolves names through
    /// an injected resolver, so a name can be made to resolve to loopback
    /// without depending on public DNS.
    #[cfg(test)]
    fn with_dns_resolver_for_test(
        dwk_order: Vec<WellKnownDwk>,
        timeout: RequestTimeout,
        max_response_bytes: MaxResponseBytes,
        dns_resolver: Arc<dyn Resolve>,
    ) -> Self {
        Self::build(dwk_order, timeout, max_response_bytes, dns_resolver, true)
    }

    /// Restricts resolution to an exact issuer allowlist (trailing slashes
    /// ignored). Any other `iss` is rejected before a network call is made.
    ///
    /// Pinning is an explicit trust decision: because only these exact
    /// issuers can ever be fetched, the public-address DNS guard is disabled
    /// so deployments can legitimately pin issuers on an internal network.
    ///
    /// # Panics
    ///
    /// Panics if the underlying `reqwest::Client` fails to build.
    #[must_use]
    pub fn with_allowed_issuers(mut self, issuers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.allowed_issuers = Some(
            issuers
                .into_iter()
                .map(|i| i.into().trim_end_matches('/').to_owned())
                .collect(),
        );
        self.client = build_client(
            reqwest::Client::builder(),
            self.timeout,
            Arc::clone(&self.dns_resolver),
            false,
        );
        self
    }
}

impl Default for HttpJwksResolver {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl JwksResolver for HttpJwksResolver {
    async fn resolve(&self, iss: &str) -> Result<jsonwebtoken::jwk::JwkSet, JwksError> {
        let base = require_https_issuer(iss)?;
        if let Some(allowed) = &self.allowed_issuers
            && !allowed.iter().any(|a| a == base)
        {
            return Err(JwksError::UnknownIssuer(iss.to_string()));
        }
        self.resolve_from_base(iss, base).await
    }
}

impl HttpJwksResolver {
    /// Shared by `resolve` (which gates `base` behind [`require_https_issuer`])
    /// and tests (which exercise the fetch/ordering logic against a
    /// plain-HTTP `wiremock` server, where enforcing HTTPS would be
    /// untestable without standing up TLS in the test harness).
    async fn resolve_from_base(&self, iss: &str, base: &str) -> Result<jsonwebtoken::jwk::JwkSet, JwksError> {
        let mut attempts = Vec::with_capacity(self.dwk_order.len());
        for dwk in &self.dwk_order {
            let url = well_known_url(base, dwk);
            match fetch_jwks(&self.client, &url, self.max_response_bytes).await {
                Ok(set) => return Ok(set),
                Err(reason) => attempts.push(format!("{url}: {reason}")),
            }
        }
        Err(JwksError::Transport(format!(
            "no well-known JWKS document resolved for issuer {iss:?}; tried [{}]",
            attempts.join(", ")
        )))
    }
}

/// Validates `iss` is an `https://` URL with a public-looking DNS host and
/// returns it with any trailing slash stripped so `well_known_url` can join
/// a single `/` deterministically.
///
/// IP-literal hosts and localhost names are rejected outright: legitimate
/// AAuth issuers are public DNS names, while an attacker-minted `iss`
/// pointing at an IP or loopback is an SSRF attempt against whatever sits
/// next to the verifier. This name check is only the cheap early refusal;
/// the client's DNS resolver enforces the same rule on the addresses a
/// public name actually resolves to (see `GuardedDnsResolver`).
fn require_https_issuer(iss: &str) -> Result<&str, JwksError> {
    let parsed = url::Url::parse(iss).map_err(|e| JwksError::Transport(format!("issuer is not a valid URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(JwksError::Transport(format!(
            "issuer must be an https:// URL, got {iss:?}"
        )));
    }
    // `https` is a "special" scheme, so the `url` crate refuses to parse one
    // with an empty/missing host -- there is no `https://` value that
    // reaches this point with `host() == None`. Fold that case into the
    // IP-literal rejection (both mean "not a DNS name") so the match stays
    // exhaustive without an arm that's reachable in theory but not in
    // practice for this parser.
    match parsed.host() {
        Some(url::Host::Domain(domain)) => {
            // A trailing dot names the same host (`localhost.` is still
            // loopback), so compare without it.
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower == "localhost" || lower.ends_with(".localhost") {
                return Err(JwksError::Transport(format!(
                    "issuer host {domain:?} is loopback; refusing well-known fetch"
                )));
            }
        }
        Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)) | None => {
            return Err(JwksError::Transport(format!(
                "issuer host in {iss:?} is an IP literal or missing; AAuth issuers must be DNS names"
            )));
        }
    }
    Ok(iss.trim_end_matches('/'))
}

fn well_known_url(base: &str, dwk: &WellKnownDwk) -> String {
    format!("{base}/.well-known/{}", dwk.as_str())
}

/// Formats a reqwest error together with its source chain. `reqwest::Error`'s
/// `Display` only names the failed request stage, so without the chain a DNS
/// guard refusal would surface as a bare "error sending request".
fn request_error_message(err: &reqwest::Error) -> String {
    let mut message = format!("request failed: {err}");
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        let _ = write!(message, ": {cause}");
        source = cause.source();
    }
    message
}

async fn fetch_jwks(
    client: &reqwest::Client,
    url: &str,
    max_response_bytes: MaxResponseBytes,
) -> Result<jsonwebtoken::jwk::JwkSet, String> {
    let response = client.get(url).send().await.map_err(|e| request_error_message(&e))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("status {status}"));
    }
    if let Some(len) = response.content_length()
        && len > max_response_bytes.get()
    {
        return Err(format!(
            "response Content-Length {len} exceeds cap {}",
            max_response_bytes.get()
        ));
    }
    // Stream the body so the cap holds even when Content-Length is absent
    // or lies: buffering first would let a hostile issuer exhaust memory
    // before the check runs.
    let mut response = response;
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| format!("body read failed: {e}"))? {
        if (body.len() + chunk.len()) as u64 > max_response_bytes.get() {
            return Err(format!("response body exceeds cap {} bytes", max_response_bytes.get()));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<jsonwebtoken::jwk::JwkSet>(&body).map_err(|e| format!("malformed JWKS JSON: {e}"))
}

#[cfg(test)]
mod tests;
