use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::http::header::{CONNECTION, HOST};
use axum::http::{HeaderMap, HeaderValue, Request, Response, StatusCode, Uri, Version};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep, timeout_at};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use tokio_util::task::AbortOnDropHandle;
use trogon_credential_domain::ReleaseHost;
use url::Url;

use super::credential_release::{AuthorizedModelRequest, ModelCredentialReleaseError};

/// One direct HTTPS request to a preflighted provider URL.
pub struct ProviderTransport {
    approved_uri: Uri,
    addresses: Vec<SocketAddr>,
    server_name: ServerName<'static>,
    tls: TlsConnector,
    timeout: Duration,
}

/// The upstream response and its single-use HTTP connection.
pub struct ProviderResponse {
    response: Response<Incoming>,
    _connection: AbortOnDropHandle<()>,
    deadline: Instant,
}

impl ProviderResponse {
    pub fn status(&self) -> StatusCode {
        self.response.status()
    }

    pub fn headers(&self) -> &HeaderMap {
        self.response.headers()
    }

    pub async fn chunk(&mut self) -> Result<Option<Bytes>, ProviderTransportError> {
        while let Some(frame) = timeout_at(self.deadline, self.response.body_mut().frame())
            .await
            .map_err(|_| ProviderTransportError::ResponseInterrupted)?
        {
            let frame = frame.map_err(|_| ProviderTransportError::ResponseInterrupted)?;
            if let Ok(data) = frame.into_data() {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }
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
    #[error("the provider response was interrupted")]
    ResponseInterrupted,
    #[error("the provider returned a redirect")]
    RedirectDenied,
}

impl ProviderTransport {
    #[cfg(test)]
    pub(super) fn for_local_tls_fixture(
        approved_uri: Uri,
        address: SocketAddr,
        server_name: ServerName<'static>,
        tls: TlsConnector,
        timeout: Duration,
    ) -> Self {
        Self {
            approved_uri,
            addresses: vec![address],
            server_name,
            tls,
            timeout,
        }
    }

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
        require_public_addresses(&addresses)?;
        let server_name = match host {
            url::Host::Domain(domain) => {
                ServerName::try_from(domain.to_owned()).map_err(|_| ProviderTransportError::InvalidDestination)?
            }
            url::Host::Ipv4(address) => ServerName::from(address),
            url::Host::Ipv6(address) => ServerName::from(address),
        };
        trogon_std::tls::install_default_crypto_provider();
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let tls = TlsConnector::from(Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        ));
        Ok(Self {
            approved_uri: approved_uri.clone(),
            addresses,
            server_name,
            tls,
            timeout,
        })
    }

    /// Consumes the transport and its authorized request in one send.
    pub async fn send(
        self,
        authorized: AuthorizedModelRequest<Vec<u8>>,
    ) -> Result<ProviderResponse, ProviderTransportError> {
        self.send_guarded(authorized, Arc::new(|| true)).await
    }

    /// Recheck live Session authority through the final outbound write.
    pub(in crate::provider_connection) async fn send_guarded(
        self,
        authorized: AuthorizedModelRequest<Vec<u8>>,
        guard: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<ProviderResponse, ProviderTransportError> {
        if !guard() {
            return Err(authorization_expired());
        }
        let now = SystemTime::now();
        let hold_until = authorized.hold_until();
        let request = authorized
            .into_request_at(now)
            .map_err(ProviderTransportError::AuthorizationExpired)?;
        if request.uri() != &self.approved_uri {
            return Err(ProviderTransportError::DestinationMismatch);
        }

        let start = Instant::now();
        let hold_deadline = start + hold_until.duration_since(now).map_err(|_| authorization_expired())?;
        let provider_deadline = start + self.timeout;
        let connect_deadline = hold_deadline.min(provider_deadline);
        let (mut sender, connection) = timeout_at(connect_deadline, async {
            let tcp = TcpStream::connect(self.addresses.as_slice())
                .await
                .map_err(|_| ProviderTransportError::NoResponse)?;
            let socket = DispatchSocket::new(tcp, hold_until, hold_deadline, guard.clone());
            let tls = self.tls.connect(self.server_name, socket).await.map_err(|error| {
                if is_hold_error(&error) {
                    authorization_expired()
                } else {
                    ProviderTransportError::NoResponse
                }
            })?;
            http1::handshake(TokioIo::new(tls))
                .await
                .map_err(|_| ProviderTransportError::ClientInitializationFailed)
        })
        .await
        .map_err(|_| {
            if hold_deadline <= provider_deadline {
                authorization_expired()
            } else {
                ProviderTransportError::NoResponse
            }
        })??;

        let request = http1_request(request)?;
        let driver = AbortOnDropHandle::new(tokio::spawn(async move {
            let _ = timeout_at(provider_deadline, connection).await;
        }));
        if !guard() || SystemTime::now() >= hold_until || Instant::now() >= hold_deadline {
            return Err(authorization_expired());
        }
        let response = timeout_at(provider_deadline, sender.send_request(request))
            .await
            .map_err(|_| ProviderTransportError::NoResponse)?
            .map_err(send_error)?;
        if response.status().is_redirection() {
            return Err(ProviderTransportError::RedirectDenied);
        }
        Ok(ProviderResponse {
            response,
            _connection: driver,
            deadline: provider_deadline,
        })
    }
}

fn http1_request(request: Request<Vec<u8>>) -> Result<Request<Full<Bytes>>, ProviderTransportError> {
    let (mut parts, body) = request.into_parts();
    let authority = parts
        .uri
        .authority()
        .ok_or(ProviderTransportError::InvalidDestination)?;
    let host = HeaderValue::from_str(authority.as_str()).map_err(|_| ProviderTransportError::InvalidDestination)?;
    parts.uri = parts
        .uri
        .path_and_query()
        .ok_or(ProviderTransportError::InvalidDestination)?
        .as_str()
        .parse()
        .map_err(|_| ProviderTransportError::InvalidDestination)?;
    parts.version = Version::HTTP_11;
    parts.headers.insert(HOST, host);
    parts.headers.insert(CONNECTION, HeaderValue::from_static("close"));
    Ok(Request::from_parts(parts, Full::new(Bytes::from(body))))
}

fn authorization_expired() -> ProviderTransportError {
    ProviderTransportError::AuthorizationExpired(ModelCredentialReleaseError::RequestExpired)
}

fn is_hold_error(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|source| {
        matches!(
            source.downcast_ref::<ModelCredentialReleaseError>(),
            Some(ModelCredentialReleaseError::RequestExpired)
        )
    })
}

fn send_error(error: hyper::Error) -> ProviderTransportError {
    let mut source = std::error::Error::source(&error);
    while let Some(error) = source {
        if error.downcast_ref::<io::Error>().is_some_and(is_hold_error) {
            return authorization_expired();
        }
        source = error.source();
    }
    ProviderTransportError::NoResponse
}

// Guard TCP writes beneath TLS so rustls cannot send buffered ciphertext
// after withdrawal or hold expiry. Reads have a separate deadline.
struct DispatchSocket {
    tcp: TcpStream,
    hold_until: SystemTime,
    hold_timer: Pin<Box<Sleep>>,
    guard: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl DispatchSocket {
    fn new(
        tcp: TcpStream,
        hold_until: SystemTime,
        hold_deadline: Instant,
        guard: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            tcp,
            hold_until,
            hold_timer: Box::pin(tokio::time::sleep_until(hold_deadline)),
            guard,
        }
    }
}

impl AsyncRead for DispatchSocket {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for DispatchSocket {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        if !(self.guard)() || SystemTime::now() >= self.hold_until || self.hold_timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::Error::other(ModelCredentialReleaseError::RequestExpired)));
        }
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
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

fn require_public_addresses(addresses: &[SocketAddr]) -> Result<(), ProviderTransportError> {
    if addresses.is_empty() {
        return Err(ProviderTransportError::ResolutionFailed);
    }
    if addresses.iter().any(|address| !is_public_address(address.ip())) {
        return Err(ProviderTransportError::EgressDenied);
    }
    Ok(())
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
pub(in crate::provider_connection) mod tests;
