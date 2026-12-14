use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::http::{Request, Uri};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, ClientBuilder, Response, Url};
use trogon_credential_domain::ReleaseHost;

use super::credential_release::{AuthorizedModelRequest, ModelCredentialReleaseError};

/// One direct HTTPS request to a preflighted provider URL.
pub struct ProviderTransport {
    approved_uri: Uri,
    url: Url,
    client: Client,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderTransportError {
    #[error("the provider destination must be an absolute HTTPS URI without user information")]
    InvalidDestination,
    #[error("the provider timeout must be positive")]
    InvalidTimeout,
    #[error("the provider destination could not be resolved")]
    ResolutionFailed,
    #[error("the provider destination resolves outside public egress")]
    EgressDenied,
    #[error("the provider HTTPS client could not be initialized")]
    ClientInitializationFailed,
    #[error("the outbound request differs from the preflighted URI")]
    DestinationMismatch,
    #[error("the authorized provider request expired before dispatch")]
    AuthorizationExpired(#[source] ModelCredentialReleaseError),
    #[error("the provider request did not yield a response")]
    NoResponse,
    #[error("the provider returned a redirect")]
    RedirectDenied,
}

impl ProviderTransport {
    /// Resolves the destination and pins its approved addresses before credential release.
    pub async fn prepare(approved_uri: &Uri, timeout: Duration) -> Result<Self, ProviderTransportError> {
        if timeout.is_zero() {
            return Err(ProviderTransportError::InvalidTimeout);
        }
        let url = provider_url(approved_uri)?;
        let host = url.host().ok_or(ProviderTransportError::InvalidDestination)?;
        let port = url
            .port_or_known_default()
            .filter(|port| *port != 0)
            .ok_or(ProviderTransportError::InvalidDestination)?;
        let addresses = match host {
            url::Host::Domain(domain) => tokio::time::timeout(timeout, tokio::net::lookup_host((domain, port)))
                .await
                .map_err(|_| ProviderTransportError::ResolutionFailed)?
                .map_err(|_| ProviderTransportError::ResolutionFailed)?
                .collect(),
            url::Host::Ipv4(address) => vec![SocketAddr::new(address.into(), port)],
            url::Host::Ipv6(address) => vec![SocketAddr::new(address.into(), port)],
        };
        let host = url
            .host_str()
            .ok_or(ProviderTransportError::InvalidDestination)?
            .to_owned();
        let resolver = PinnedProviderAddresses::preflight(host, addresses)?;
        let client = client_builder(resolver, timeout)
            .build()
            .map_err(|_| ProviderTransportError::ClientInitializationFailed)?;
        Ok(Self {
            approved_uri: approved_uri.clone(),
            url,
            client,
        })
    }

    /// Consumes the transport and its authorized request in one send.
    pub async fn send(self, authorized: AuthorizedModelRequest<Vec<u8>>) -> Result<Response, ProviderTransportError> {
        let request = authorized
            .into_request_at(SystemTime::now())
            .map_err(ProviderTransportError::AuthorizationExpired)?;
        self.send_request(request).await
    }

    async fn send_request(self, request: Request<Vec<u8>>) -> Result<Response, ProviderTransportError> {
        if request.uri() != &self.approved_uri {
            return Err(ProviderTransportError::DestinationMismatch);
        }
        let (parts, body) = request.into_parts();
        let mut request = reqwest::Request::new(parts.method, self.url);
        *request.headers_mut() = parts.headers;
        *request.body_mut() = Some(body.into());
        let response = self
            .client
            .execute(request)
            .await
            .map_err(|_| ProviderTransportError::NoResponse)?;
        if response.status().is_redirection() {
            return Err(ProviderTransportError::RedirectDenied);
        }
        Ok(response)
    }
}

fn provider_url(uri: &Uri) -> Result<Url, ProviderTransportError> {
    let authority = uri.authority().ok_or(ProviderTransportError::InvalidDestination)?;
    if uri.scheme_str() != Some("https") || authority.as_str().contains('@') {
        return Err(ProviderTransportError::InvalidDestination);
    }

    let url = Url::parse(&uri.to_string()).map_err(|_| ProviderTransportError::InvalidDestination)?;
    let expected = ReleaseHost::new(authority.host()).map_err(|_| ProviderTransportError::InvalidDestination)?;
    let parsed = ReleaseHost::new(url.host_str().ok_or(ProviderTransportError::InvalidDestination)?)
        .map_err(|_| ProviderTransportError::InvalidDestination)?;
    if parsed != expected || url.path() != uri.path() || url.query() != uri.query() || url.fragment().is_some() {
        return Err(ProviderTransportError::InvalidDestination);
    }
    Ok(url)
}

fn client_builder(resolver: PinnedProviderAddresses, timeout: Duration) -> ClientBuilder {
    trogon_std::tls::install_default_crypto_provider();
    Client::builder()
        .use_rustls_tls()
        .https_only(true)
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(timeout)
        .timeout(timeout)
        .dns_resolver(Arc::new(resolver))
}

struct PinnedProviderAddresses {
    host: String,
    addresses: Vec<SocketAddr>,
}

impl PinnedProviderAddresses {
    fn preflight(host: String, addresses: Vec<SocketAddr>) -> Result<Self, ProviderTransportError> {
        if addresses.is_empty() {
            return Err(ProviderTransportError::ResolutionFailed);
        }
        if addresses.iter().any(|address| !is_public_address(address.ip())) {
            return Err(ProviderTransportError::EgressDenied);
        }
        Ok(Self { host, addresses })
    }
}

impl Resolve for PinnedProviderAddresses {
    fn resolve(&self, name: Name) -> Resolving {
        if !self.host.eq_ignore_ascii_case(name.as_str()) {
            let error: Box<dyn std::error::Error + Send + Sync> = Box::new(ProviderTransportError::EgressDenied);
            return Box::pin(std::future::ready(Err(error)));
        }
        let addresses = Box::new(self.addresses.clone().into_iter()) as Addrs;
        Box::pin(std::future::ready(Ok(addresses)))
    }
}

// Public unicast only, following the special-use ranges blocked by the
// connector relay's provider egress transport.
fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [a, b, c, _] = address.octets();
            !(address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_documentation()
                || a == 0
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99)))
                || (a == 198 && (b == 18 || b == 19))
                || a >= 224)
        }
        IpAddr::V6(address) => {
            let [first, second, ..] = address.segments();
            (first & 0xe000 == 0x2000)
                && !(first == 0x2001 && (second < 0x0200 || second == 0x0db8))
                && first != 0x2002
                && (first & 0xfff0 != 0x3ff0)
        }
    }
}

#[cfg(test)]
mod tests;
