//! Reviewed provider egress: HTTPS only, public addresses only, DNS pinned
//! for the connection, no redirects, bounded response.
//!
//! The address policy is the one the platform's reviewed fetchers use
//! (`trogonai-harness-tools` `url_policy` and `trogon-egress-proxy`
//! `address_class`): every resolved address must be public, and the socket is
//! connected to the address that was checked, so a second DNS answer cannot
//! redirect the request. TLS still verifies the original host name.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use trogon_std::SecretString;
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum EgressError {
    #[error("the provider endpoint must be an absolute HTTPS URL without userinfo, query, or fragment")]
    InvalidEndpoint,
    #[error("the provider endpoint host is not a valid DNS name")]
    InvalidHost,
    #[error("the provider endpoint resolves to a non-public address")]
    NonPublicAddress,
    #[error("the provider endpoint did not resolve")]
    Resolve,
}

/// The pinned token endpoint from a reviewed release or discovery snapshot.
/// Construction is the only place a URL enters the effect, and it refuses
/// anything that is not a plain HTTPS endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenEndpoint(Url);

impl TokenEndpoint {
    /// # Errors
    ///
    /// [`EgressError`] when `value` is not an HTTPS URL with a host and no
    /// userinfo, query, or fragment.
    pub fn parse(value: &str) -> Result<Self, EgressError> {
        let url = Url::parse(value).map_err(|_| EgressError::InvalidEndpoint)?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(EgressError::InvalidEndpoint);
        }
        let literal = match url.host() {
            Some(url::Host::Ipv4(address)) => Some(IpAddr::V4(address)),
            Some(url::Host::Ipv6(address)) => Some(IpAddr::V6(address)),
            _ => None,
        };
        if literal.is_some_and(|address| !is_public_address(address)) {
            return Err(EgressError::NonPublicAddress);
        }
        Ok(Self(url))
    }

    /// The token endpoint of a reviewed declared-endpoint profile.
    ///
    /// # Errors
    ///
    /// [`EgressError`] when the pinned endpoint is not plain HTTPS.
    pub fn from_declared(
        endpoints: &trogonai_proto::connections::catalog::v1alpha1::OAuthEndpoints,
    ) -> Result<Self, EgressError> {
        Self::parse(&endpoints.exchange_url)
    }

    /// A loopback HTTP endpoint for a deterministic local fixture. The
    /// production constructor never admits one.
    #[cfg(test)]
    pub(crate) fn parse_fixture(value: &str) -> Result<Self, EgressError> {
        let url = Url::parse(value).map_err(|_| EgressError::InvalidEndpoint)?;
        if url.scheme() != "http" || url.host_str().is_none() {
            return Err(EgressError::InvalidEndpoint);
        }
        Ok(Self(url))
    }

    #[must_use]
    pub fn as_url(&self) -> &Url {
        &self.0
    }

    #[must_use]
    pub fn host(&self) -> &str {
        self.0.host_str().unwrap_or_default()
    }
}

/// The network policy applied to provider control calls.
#[derive(Clone, Debug)]
pub struct EgressPolicy {
    pub(crate) require_https: bool,
    pub(crate) allow_non_public: bool,
    pub(crate) max_response_bytes: usize,
    pub(crate) connect_timeout: Duration,
    pub(crate) total_timeout: Duration,
}

impl EgressPolicy {
    /// The reviewed policy for provider traffic.
    #[must_use]
    pub fn reviewed() -> Self {
        Self {
            require_https: true,
            allow_non_public: false,
            max_response_bytes: MAX_CONTROL_RESPONSE_BYTES,
            connect_timeout: CONNECT_TIMEOUT,
            total_timeout: TOTAL_TIMEOUT,
        }
    }

    /// Loopback HTTP with a small bound, for local protocol fixtures only.
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self {
            require_https: false,
            allow_non_public: true,
            max_response_bytes: MAX_CONTROL_RESPONSE_BYTES,
            connect_timeout: Duration::from_secs(2),
            total_timeout: Duration::from_secs(2),
        }
    }
}

/// How the request authenticates at the HTTP layer. OAuth client
/// authentication is either this Basic header or form fields; an app
/// installation mint uses the custody-signed app JWT as a bearer token.
#[derive(Clone, Debug)]
pub enum ProviderAuthorization {
    None,
    Basic { username: String, password: SecretString },
    Bearer(SecretString),
}

#[derive(Clone)]
pub enum ProviderRequestBody {
    Form(Vec<(String, String)>),
    Json(Vec<u8>),
}

impl std::fmt::Debug for ProviderRequestBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Form(_) => "Form([REDACTED])",
            Self::Json(_) => "Json([REDACTED])",
        })
    }
}

#[derive(Clone)]
pub struct ProviderHttpRequest {
    pub endpoint: TokenEndpoint,
    pub authorization: ProviderAuthorization,
    pub body: ProviderRequestBody,
    pub accept: String,
    pub extra_headers: Vec<(String, String)>,
    pub timeout: Duration,
}

impl std::fmt::Debug for ProviderHttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderHttpRequest")
            .field("endpoint", &self.endpoint)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct ProviderHttpResponse {
    pub status: u16,
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
}

impl std::fmt::Debug for ProviderHttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderHttpResponse")
            .field("status", &self.status)
            .field("retry_after", &self.retry_after)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderHttpError {
    #[error("the provider endpoint is not allowed")]
    Refused(#[source] EgressError),
    #[error("the provider could not be reached before the request was sent")]
    Unreachable,
    #[error("the provider response was not received completely")]
    NoResponse,
    #[error("the provider response exceeded the control-response bound")]
    ResponseTooLarge,
}

/// The one-shot HTTP transport used by provider effects. Implementations must
/// not retry: an uncertain result is returned to custody, never replayed.
#[async_trait]
pub trait ProviderHttp: Send + Sync + 'static {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError>;
}

#[derive(Clone, Debug)]
pub struct ReqwestProviderHttp {
    client: reqwest::Client,
    policy: EgressPolicy,
}

impl ReqwestProviderHttp {
    /// # Errors
    ///
    /// [`EgressError`] when the reviewed HTTP client cannot be built.
    pub fn new() -> Result<Self, EgressError> {
        Self::with_policy(EgressPolicy::reviewed())
    }

    pub(crate) fn with_policy(policy: EgressPolicy) -> Result<Self, EgressError> {
        trogon_std::tls::install_default_crypto_provider();
        let resolver = PolicyResolver {
            allow_non_public: policy.allow_non_public,
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(policy.require_https)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(policy.connect_timeout)
            .timeout(policy.total_timeout)
            .dns_resolver(Arc::new(resolver))
            .build()
            .map_err(|_| EgressError::InvalidHost)?;
        Ok(Self { client, policy })
    }
}

#[async_trait]
impl ProviderHttp for ReqwestProviderHttp {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        let mut builder = self
            .client
            .post(request.endpoint.as_url().clone())
            .timeout(request.timeout)
            .header(reqwest::header::ACCEPT, &request.accept)
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        for (name, value) in &request.extra_headers {
            let name =
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| ProviderHttpError::Unreachable)?;
            let value = reqwest::header::HeaderValue::from_str(value).map_err(|_| ProviderHttpError::Unreachable)?;
            builder = builder.header(name, value);
        }
        builder = match &request.authorization {
            ProviderAuthorization::None => builder,
            ProviderAuthorization::Basic { username, password } => {
                builder.basic_auth(username, Some(password.as_str()))
            }
            ProviderAuthorization::Bearer(token) => builder.bearer_auth(token.as_str()),
        };
        builder = match &request.body {
            ProviderRequestBody::Form(form) => builder.form(form),
            ProviderRequestBody::Json(json) => builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(json.clone()),
        };
        let response = builder.send().await.map_err(classify_reqwest)?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);
        if response
            .content_length()
            .is_some_and(|length| length > self.policy.max_response_bytes as u64)
        {
            return Err(ProviderHttpError::ResponseTooLarge);
        }
        let mut body = Vec::new();
        let mut stream = response;
        while let Some(chunk) = stream.chunk().await.map_err(classify_reqwest)? {
            if body.len() + chunk.len() > self.policy.max_response_bytes {
                return Err(ProviderHttpError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(ProviderHttpResponse {
            status,
            retry_after,
            body,
        })
    }
}

fn classify_reqwest(error: reqwest::Error) -> ProviderHttpError {
    if error.is_builder() || error.is_connect() {
        ProviderHttpError::Unreachable
    } else {
        ProviderHttpError::NoResponse
    }
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

struct PolicyResolver {
    allow_non_public: bool,
}

impl Resolve for PolicyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allow_non_public = self.allow_non_public;
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0))
                .await
                .map_err(|_| Box::new(EgressError::Resolve) as Box<dyn std::error::Error + Send + Sync>)?;
            let addresses: Vec<SocketAddr> = addresses.collect();
            if addresses.is_empty() {
                return Err(Box::new(EgressError::Resolve) as Box<dyn std::error::Error + Send + Sync>);
            }
            if !allow_non_public && addresses.iter().any(|address| !is_public_address(address.ip())) {
                return Err(Box::new(EgressError::NonPublicAddress) as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Whether `address` is public, using the reviewed fetcher policy. IPv4-mapped
/// and IPv4-compatible IPv6 forms are classified by the address they carry.
#[must_use]
pub fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_ipv4(address),
        IpAddr::V6(address) => is_public_ipv6(address),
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

fn embedded_ipv4(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let bytes = address.octets();
    let is_mapped = bytes[..10].iter().all(|byte| *byte == 0) && bytes[10] == 0xff && bytes[11] == 0xff;
    let is_compatible = bytes[..12].iter().all(|byte| *byte == 0);
    (is_mapped || is_compatible).then(|| Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]))
}

#[cfg_attr(dylint_lib = "trogon_dylint_lints", allow(inline_module_block))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_ipv4_ranges_are_not_public() {
        const BLOCKED: [&str; 15] = [
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
        ];
        for text in BLOCKED {
            let address: IpAddr = text.parse().expect("address");
            assert!(!is_public_address(address), "{text} should be refused");
        }
        let public: IpAddr = "93.184.216.34".parse().expect("address");
        assert!(is_public_address(public));
    }

    #[test]
    fn reserved_ipv6_envelopes_are_not_public() {
        const BLOCKED: [&str; 10] = [
            "::1",
            "fc00::1",
            "fe80::1",
            "ff00::1",
            "2001::1",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.0.1",
        ];
        for text in BLOCKED {
            let address: IpAddr = text.parse().expect("address");
            assert!(!is_public_address(address), "{text} should be refused");
        }
        let public: IpAddr = "2606:4700:4700::1111".parse().expect("address");
        assert!(is_public_address(public));
    }

    #[test]
    fn token_endpoints_require_plain_https() {
        assert!(TokenEndpoint::parse("https://provider.example/token").is_ok());
        for rejected in [
            "http://provider.example/token",
            "https://user@provider.example/token",
            "https://provider.example/token?audience=x",
            "https://provider.example/token#fragment",
            "not a url",
        ] {
            assert!(TokenEndpoint::parse(rejected).is_err(), "{rejected} should be refused");
        }
    }
}

mod constants;
use constants::CONNECT_TIMEOUT;
pub(crate) use constants::MAX_CONTROL_RESPONSE_BYTES;
use constants::TOTAL_TIMEOUT;
