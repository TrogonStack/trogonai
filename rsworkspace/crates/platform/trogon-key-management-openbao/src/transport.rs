//! Constrained HTTP transport for one customer-operated OpenBao endpoint.
//!
//! The transport binds a registration's HTTPS origin, trusts only its
//! explicit roots, resolves the endpoint once, and pins the approved
//! addresses for every request. Redirects and environment proxies are
//! disabled so the provider token cannot leave the registered origin.

use std::net::ToSocketAddrs;

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Request, Response, Url};
use zeroize::Zeroizing;

use crate::ExecuteHttp;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBaoEndpoint {
    base_url: Url,
    host: String,
    port: u16,
}

impl OpenBaoEndpoint {
    pub fn parse(raw: &str) -> Result<Self, OpenBaoTransportError> {
        let base_url = Url::parse(raw).map_err(|_| OpenBaoTransportError::InvalidEndpoint)?;
        if base_url.scheme() != "https" {
            return Err(OpenBaoTransportError::InsecureScheme);
        }
        if !base_url.username().is_empty() || base_url.password().is_some() {
            return Err(OpenBaoTransportError::EndpointCredentials);
        }
        if base_url.query().is_some() || base_url.fragment().is_some() {
            return Err(OpenBaoTransportError::EndpointQueryOrFragment);
        }
        let host = base_url
            .host_str()
            .filter(|host| !host.is_empty())
            .ok_or(OpenBaoTransportError::InvalidEndpoint)?
            .to_owned();
        let port = base_url
            .port_or_known_default()
            .filter(|port| *port != 0)
            .ok_or(OpenBaoTransportError::InvalidEndpoint)?;
        Ok(Self { base_url, host, port })
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBaoDestination {
    host: String,
    port: u16,
    addresses: Vec<IpAddr>,
}

impl OpenBaoDestination {
    pub fn new(host: impl Into<String>, port: u16, addresses: Vec<IpAddr>) -> Result<Self, OpenBaoTransportError> {
        let host = host.into();
        if host.is_empty() || port == 0 || addresses.is_empty() {
            return Err(OpenBaoTransportError::InvalidDestination);
        }
        Ok(Self { host, port, addresses })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn addresses(&self) -> &[IpAddr] {
        &self.addresses
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EgressDenialError {
    #[error("the registered OpenBao destination is not declared by egress policy")]
    NotDeclared,
    #[error("the OpenBao destination address {0} is not allowed by egress policy")]
    AddressNotAllowed(IpAddr),
}

pub trait EgressPolicy: Send + Sync {
    fn authorize(&self, destination: &OpenBaoDestination) -> Result<(), EgressDenialError>;
}

/// Permits only destinations whose resolved addresses are public Internet
/// addresses. Private, loopback, link-local, metadata, and other special-use
/// destinations require an explicit declaration.
#[derive(Clone, Copy, Debug, Default)]
pub struct PublicEgress;

impl EgressPolicy for PublicEgress {
    fn authorize(&self, destination: &OpenBaoDestination) -> Result<(), EgressDenialError> {
        for address in destination.addresses() {
            if !is_public_address(*address) {
                return Err(EgressDenialError::AddressNotAllowed(*address));
            }
        }
        Ok(())
    }
}

/// Permits one exact registered host and port. Non-public addresses stay
/// denied unless the deployment explicitly opts into private connectivity;
/// loopback, link-local, metadata, and other special-use addresses are always
/// refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredEgress {
    host: String,
    port: u16,
    allow_non_public: bool,
}

impl DeclaredEgress {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            allow_non_public: false,
        }
    }

    pub fn allow_non_public(mut self) -> Self {
        self.allow_non_public = true;
        self
    }
}

impl EgressPolicy for DeclaredEgress {
    fn authorize(&self, destination: &OpenBaoDestination) -> Result<(), EgressDenialError> {
        if !destination.host().eq_ignore_ascii_case(&self.host) || destination.port() != self.port {
            return Err(EgressDenialError::NotDeclared);
        }
        for address in destination.addresses() {
            if is_always_denied(*address) || (!self.allow_non_public && !is_public_address(*address)) {
                return Err(EgressDenialError::AddressNotAllowed(*address));
            }
        }
        Ok(())
    }
}

pub trait DnsResolver: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn resolve(&self, host: &str, port: u16) -> impl Future<Output = Result<Vec<SocketAddr>, Self::Error>> + Send;
}

/// The operating system resolver. The standard library lookup is blocking;
/// production composition should inject a non-blocking resolver.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDnsResolver;

impl DnsResolver for SystemDnsResolver {
    type Error = std::io::Error;

    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, Self::Error> {
        Ok((host, port).to_socket_addrs()?.collect())
    }
}

#[derive(Clone)]
pub struct TrustRoots {
    certificates: Vec<reqwest::Certificate>,
}

impl TrustRoots {
    pub fn from_certificates(
        certificates: impl IntoIterator<Item = impl AsRef<[u8]>>,
    ) -> Result<Self, OpenBaoTransportError> {
        let mut parsed = Vec::new();
        for certificate in certificates {
            let certificate = certificate.as_ref();
            let certificate = if certificate.starts_with(b"-----BEGIN") {
                reqwest::Certificate::from_pem(certificate)
            } else {
                reqwest::Certificate::from_der(certificate)
            }
            .map_err(|_| OpenBaoTransportError::InvalidTrustRoot)?;
            parsed.push(certificate);
        }
        if parsed.is_empty() {
            return Err(OpenBaoTransportError::EmptyTrustRoots);
        }
        let mut builder = reqwest::Client::builder().tls_built_in_root_certs(false);
        for certificate in &parsed {
            builder = builder.add_root_certificate(certificate.clone());
        }
        builder.build().map_err(|_| OpenBaoTransportError::InvalidTrustRoot)?;
        Ok(Self { certificates: parsed })
    }

    pub fn len(&self) -> usize {
        self.certificates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.certificates.is_empty()
    }

    fn apply(&self, mut builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        for certificate in &self.certificates {
            builder = builder.add_root_certificate(certificate.clone());
        }
        builder
    }
}

impl fmt::Debug for TrustRoots {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TrustRoots")
            .field("certificates", &self.certificates.len())
            .finish()
    }
}

#[derive(Clone)]
pub struct ClientIdentity {
    pem: Zeroizing<Vec<u8>>,
}

impl ClientIdentity {
    pub fn from_pem(pem: impl Into<Vec<u8>>) -> Result<Self, OpenBaoTransportError> {
        let pem = Zeroizing::new(pem.into());
        reqwest::Identity::from_pem(&pem).map_err(|_| OpenBaoTransportError::InvalidClientIdentity)?;
        Ok(Self { pem })
    }

    fn to_reqwest(&self) -> Result<reqwest::Identity, OpenBaoTransportError> {
        reqwest::Identity::from_pem(&self.pem).map_err(|_| OpenBaoTransportError::InvalidClientIdentity)
    }
}

impl fmt::Debug for ClientIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ClientIdentity([REDACTED])")
    }
}

#[derive(Clone)]
pub struct OpenBaoHttpClient {
    inner: reqwest::Client,
    origin: Origin,
    timeout: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: u16,
}

impl OpenBaoHttpClient {
    pub async fn connect<R: DnsResolver>(
        endpoint: &OpenBaoEndpoint,
        trust_roots: TrustRoots,
        egress: Arc<dyn EgressPolicy>,
        resolver: R,
        identity: Option<ClientIdentity>,
        timeout: Duration,
    ) -> Result<Self, OpenBaoTransportError> {
        if timeout.is_zero() {
            return Err(OpenBaoTransportError::InvalidTimeout);
        }
        let addresses = resolve_endpoint(endpoint, &resolver).await?;
        let destination = OpenBaoDestination::new(
            endpoint.host(),
            endpoint.port(),
            addresses.iter().map(SocketAddr::ip).collect(),
        )?;
        egress.authorize(&destination)?;

        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .https_only(true)
            .tls_built_in_root_certs(false)
            .timeout(timeout)
            .connect_timeout(timeout);
        builder = trust_roots.apply(builder);
        if let Some(identity) = identity {
            builder = builder.identity(identity.to_reqwest()?);
        }
        if literal_ip(endpoint.host()).is_none() {
            builder = builder.resolve_to_addrs(endpoint.host(), &addresses);
        }
        let inner = builder.build().map_err(OpenBaoTransportError::HttpClient)?;
        Ok(Self {
            inner,
            origin: Origin {
                scheme: endpoint.base_url().scheme().to_owned(),
                host: endpoint.host().to_owned(),
                port: endpoint.port(),
            },
            timeout,
        })
    }

    pub fn origin(&self) -> (&str, &str, u16) {
        (&self.origin.scheme, &self.origin.host, self.origin.port)
    }
}

impl ExecuteHttp for OpenBaoHttpClient {
    type Error = OpenBaoTransportError;

    async fn execute(&self, mut request: Request) -> Result<Response, Self::Error> {
        let url = request.url();
        let same_origin = url.scheme() == self.origin.scheme
            && url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(&self.origin.host))
            && url.port_or_known_default() == Some(self.origin.port);
        if !same_origin {
            return Err(OpenBaoTransportError::OriginMismatch);
        }
        *request.timeout_mut() = Some(self.timeout);
        self.inner
            .execute(request)
            .await
            .map_err(OpenBaoTransportError::Request)
    }
}

async fn resolve_endpoint<R: DnsResolver>(
    endpoint: &OpenBaoEndpoint,
    resolver: &R,
) -> Result<Vec<SocketAddr>, OpenBaoTransportError> {
    let addresses = match literal_ip(endpoint.host()) {
        Some(address) => vec![SocketAddr::new(address, endpoint.port())],
        None => resolver
            .resolve(endpoint.host(), endpoint.port())
            .await
            .map_err(|source| OpenBaoTransportError::Dns {
                host: endpoint.host().to_owned(),
                source: Box::new(source),
            })?,
    };
    let mut unique = Vec::new();
    for address in addresses {
        let address = SocketAddr::new(address.ip(), endpoint.port());
        if !unique.contains(&address) {
            unique.push(address);
        }
    }
    if unique.is_empty() {
        return Err(OpenBaoTransportError::InvalidDestination);
    }
    Ok(unique)
}

fn literal_ip(host: &str) -> Option<IpAddr> {
    host.parse::<IpAddr>().ok().or_else(|| {
        host.strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .and_then(|host| host.parse::<IpAddr>().ok())
    })
}

fn is_always_denied(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            address.is_unspecified()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_multicast()
                || address.is_broadcast()
                || address.octets()[0] == 0
        }
        IpAddr::V6(address) => {
            if let Some(address) = address.to_ipv4_mapped() {
                return is_always_denied(IpAddr::V4(address));
            }
            address.is_unspecified()
                || address.is_loopback()
                || address.is_multicast()
                || (address.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => {
            if let Some(address) = address.to_ipv4_mapped() {
                return is_public_v4(address);
            }
            !(address.is_unspecified()
                || address.is_loopback()
                || address.is_multicast()
                || (address.segments()[0] & 0xfe00) == 0xfc00
                || (address.segments()[0] & 0xffc0) == 0xfe80
                || (address.segments()[0] == 0x2001 && address.segments()[1] == 0x0db8))
        }
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let octets = address.octets();
    !(address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_broadcast()
        || address.is_documentation()
        || address.is_unspecified()
        || address.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        || octets[0] >= 240)
}

#[derive(Debug, thiserror::Error)]
pub enum OpenBaoTransportError {
    #[error("OpenBao endpoint must be an absolute HTTPS URL")]
    InvalidEndpoint,
    #[error("OpenBao endpoint must use HTTPS")]
    InsecureScheme,
    #[error("OpenBao endpoint must not contain user information")]
    EndpointCredentials,
    #[error("OpenBao endpoint must not contain a query or fragment")]
    EndpointQueryOrFragment,
    #[error("OpenBao endpoint timeout must be positive")]
    InvalidTimeout,
    #[error("OpenBao destination is invalid")]
    InvalidDestination,
    #[error("OpenBao DNS resolution failed for {host}: {source}")]
    Dns {
        host: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("OpenBao egress denied: {0}")]
    Egress(#[from] EgressDenialError),
    #[error("OpenBao trust roots must not be empty")]
    EmptyTrustRoots,
    #[error("OpenBao trust root is not a valid DER or PEM certificate")]
    InvalidTrustRoot,
    #[error("OpenBao client identity is not a valid PEM certificate and private key")]
    InvalidClientIdentity,
    #[error("OpenBao HTTP client construction failed: {0}")]
    HttpClient(#[source] reqwest::Error),
    #[error("OpenBao request origin does not match the registered endpoint")]
    OriginMismatch,
    #[error("OpenBao HTTP request failed: {0}")]
    Request(#[source] reqwest::Error),
}

#[cfg(test)]
mod tests;
