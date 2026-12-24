//! Host policy for the `wasi:http/client` import of the `http-tool` world.
//!
//! The import is the wire, not the permit. The guest can only ask; this
//! service decides, and none of its decisions can be influenced by the guest:
//! the scheme and host must be granted, a literal or resolved private address
//! is refused unless the grant names that host, only read methods leave the
//! process, the whole exchange has a wall-time ceiling, the response body has
//! a byte ceiling, and the call's cancellation ends a request in flight.
//! Redirects are never followed, so every hop is a fresh request that goes
//! through the same checks.
//!
//! A name is resolved once per request, every answer is vetted, and the
//! connection goes to one of the vetted addresses, so the address that was
//! checked is the address that is connected to. The original host still drives
//! the TLS server name, certificate verification, and the `Host` header.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http::uri::Scheme;
use http::{Method, Uri};
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::Instant;
use trogonai_harness_host::CancelToken;
use trogonai_harness_tools::url_policy::is_public_address;
use trogonai_harness_types::web::{ToolNetworkCall, ToolNetworkCallKind};
use wasmtime_wasi_http::io::TokioIo;
use wasmtime_wasi_http::{Error as HttpError, RequestOptions, WasiHttpHooks};

use crate::NetworkGrant;

/// Generated guest contract for the `http-tool` world.
#[allow(missing_docs)]
pub mod bindings;

type HttpBody = UnsyncBoxBody<Bytes, HttpError>;
type HttpIo = Box<dyn Future<Output = Result<(), HttpError>> + Send>;
type HttpOutcome = Result<(http::Response<HttpBody>, HttpIo), HttpError>;

/// How the host turns a name into the addresses it may connect to.
pub trait HostResolver: Send + Sync {
    /// Resolves `host` once; every returned address is vetted before use.
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>>;
}

struct SystemResolver;

impl HostResolver for SystemResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}

/// Host ceilings applied to every request a store sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HttpLimits {
    /// Most response body bytes handed to the guest.
    pub body_bytes: usize,
    /// Longest the whole exchange, connect through last body byte, may take.
    pub wall_time: Duration,
}

impl Default for HttpLimits {
    fn default() -> Self {
        Self {
            body_bytes: 5 * 1024 * 1024,
            wall_time: Duration::from_secs(30),
        }
    }
}

/// What the host lets the `http-tool` guest reach.
///
/// The hosts and the HTTPS-only rule come from the same [`NetworkGrant`]
/// the other `wasi:http` guests run under. Plain `http` stays off unless
/// [`HttpGrant::with_cleartext`] is called, which only takes effect on a
/// grant that names its hosts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpGrant {
    network: NetworkGrant,
    cleartext: bool,
}

impl HttpGrant {
    /// Grants requests under `network`, over HTTPS only.
    #[must_use]
    pub fn new(network: NetworkGrant) -> Self {
        Self {
            network,
            cleartext: false,
        }
    }

    /// Also permits plain `http`, for a grant that names its hosts.
    ///
    /// A grant to every host stays HTTPS only.
    #[must_use]
    pub fn with_cleartext(mut self) -> Self {
        self.cleartext = self.network.names_hosts();
        self
    }

    fn supports(&self, scheme: &Scheme) -> bool {
        *scheme == Scheme::HTTPS || (self.cleartext && *scheme == Scheme::HTTP)
    }
}

/// The requests one call's guest had sent, as the session is told them.
///
/// The host sends every request a guest makes, so it is the host that says what
/// went out: a guest's own account of what it fetched is not needed, and could
/// not be trusted for this anyway.
pub type SentRequests = Arc<Mutex<Vec<ToolNetworkCall>>>;

/// Per-store HTTP policy, and the `wasi:http` hooks the guest's client runs on.
pub struct HttpService {
    grant: Option<HttpGrant>,
    limits: HttpLimits,
    cancellation: CancelToken,
    resolver: Arc<dyn HostResolver>,
    sent: Option<SentRequests>,
}

impl HttpService {
    /// A service that refuses every request.
    #[must_use]
    pub fn denied() -> Self {
        Self {
            grant: None,
            limits: HttpLimits::default(),
            cancellation: CancelToken::new(),
            resolver: Arc::new(SystemResolver),
            sent: None,
        }
    }

    /// A service that sends what `grant` allows.
    #[must_use]
    pub fn admitted(grant: HttpGrant) -> Self {
        Self {
            grant: Some(grant),
            ..Self::denied()
        }
    }

    /// Replaces the ceilings requests run under.
    #[must_use]
    pub fn with_limits(mut self, limits: HttpLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Ends requests in flight when `cancellation` fires.
    #[must_use]
    pub fn with_cancellation(mut self, cancellation: CancelToken) -> Self {
        self.cancellation = cancellation;
        self
    }

    /// Replaces how names are resolved.
    #[must_use]
    pub fn with_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    pub(crate) fn set_resolver(&mut self, resolver: Arc<dyn HostResolver>) {
        self.resolver = resolver;
    }

    pub(crate) fn set_cancellation(&mut self, cancellation: CancelToken) {
        self.cancellation = cancellation;
    }

    /// Writes every request this service sends into `sent`.
    pub fn set_sent(&mut self, sent: SentRequests) {
        self.sent = Some(sent);
    }
}

/// One request that went out, however it settled.
fn sent_request<B, I>(
    started_at: SystemTime,
    took: Duration,
    settled: &Result<(http::Response<B>, I), HttpError>,
) -> ToolNetworkCall {
    let mut call = ToolNetworkCall::new(ToolNetworkCallKind::WebFetch, started_at, took);
    match settled {
        Ok((response, _)) => call.status = Some(response.status().as_u16()),
        Err(error) => call.failure = Some(failure_name(error).to_owned()),
    }
    call
}

/// The name a failed request is recorded under: the variant's own name, so
/// the journal keeps the vocabulary wasmtime uses. What a variant carries is
/// detail and stays out of it.
///
/// Spelled out rather than read from `Debug`, whose shape is not a contract.
const fn failure_name(error: &HttpError) -> &'static str {
    match error {
        HttpError::Hyper(_) => "Hyper",
        HttpError::Connect(_) => "Connect",
        HttpError::Tls(_) => "Tls",
        HttpError::InvalidDnsNameError(_) => "InvalidDnsNameError",
        HttpError::HttpRequestBodySize(_) => "HttpRequestBodySize",
        HttpError::DnsTimeout => "DnsTimeout",
        HttpError::DnsError { .. } => "DnsError",
        HttpError::DestinationNotFound => "DestinationNotFound",
        HttpError::DestinationUnavailable => "DestinationUnavailable",
        HttpError::DestinationIpProhibited => "DestinationIpProhibited",
        HttpError::DestinationIpUnroutable => "DestinationIpUnroutable",
        HttpError::ConnectionRefused => "ConnectionRefused",
        HttpError::ConnectionTerminated => "ConnectionTerminated",
        HttpError::ConnectionTimeout => "ConnectionTimeout",
        HttpError::ConnectionReadTimeout => "ConnectionReadTimeout",
        HttpError::ConnectionWriteTimeout => "ConnectionWriteTimeout",
        HttpError::ConnectionLimitReached => "ConnectionLimitReached",
        HttpError::TlsProtocolError => "TlsProtocolError",
        HttpError::TlsCertificateError => "TlsCertificateError",
        HttpError::TlsAlertReceived { .. } => "TlsAlertReceived",
        HttpError::HttpRequestDenied => "HttpRequestDenied",
        HttpError::HttpRequestLengthRequired => "HttpRequestLengthRequired",
        HttpError::HttpRequestMethodInvalid => "HttpRequestMethodInvalid",
        HttpError::HttpRequestUriInvalid => "HttpRequestUriInvalid",
        HttpError::HttpRequestUriTooLong => "HttpRequestUriTooLong",
        HttpError::HttpRequestHeaderSectionSize(_) => "HttpRequestHeaderSectionSize",
        HttpError::HttpRequestHeaderSize { .. } => "HttpRequestHeaderSize",
        HttpError::HttpRequestTrailerSectionSize(_) => "HttpRequestTrailerSectionSize",
        HttpError::HttpRequestTrailerSize { .. } => "HttpRequestTrailerSize",
        HttpError::HttpResponseIncomplete => "HttpResponseIncomplete",
        HttpError::HttpResponseHeaderSectionSize(_) => "HttpResponseHeaderSectionSize",
        HttpError::HttpResponseHeaderSize { .. } => "HttpResponseHeaderSize",
        HttpError::HttpResponseBodySize(_) => "HttpResponseBodySize",
        HttpError::HttpResponseTrailerSectionSize(_) => "HttpResponseTrailerSectionSize",
        HttpError::HttpResponseTrailerSize { .. } => "HttpResponseTrailerSize",
        HttpError::HttpResponseTransferCoding(_) => "HttpResponseTransferCoding",
        HttpError::HttpResponseContentCoding(_) => "HttpResponseContentCoding",
        HttpError::HttpResponseTimeout => "HttpResponseTimeout",
        HttpError::HttpUpgradeFailed => "HttpUpgradeFailed",
        HttpError::HttpProtocolError => "HttpProtocolError",
        HttpError::LoopDetected => "LoopDetected",
        HttpError::ConfigurationError => "ConfigurationError",
        HttpError::InternalError(_) => "InternalError",
        // The enum is non-exhaustive: a variant a later wasmtime adds is
        // still a failed request, under a name that says so.
        _ => "HttpFailed",
    }
}

fn host_of(uri: &Uri) -> Option<&str> {
    uri.host()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .filter(|host| !host.is_empty())
}

fn is_local_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost")
}

fn is_literal_private(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok_and(|address| !is_public_address(address)) || is_local_name(host)
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

async fn vetted_addresses(
    resolver: &dyn HostResolver,
    host: &str,
    port: u16,
    named: bool,
) -> Result<Vec<SocketAddr>, HttpError> {
    let addresses = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => resolver
            .resolve(host, port)
            .await
            .map_err(|_| HttpError::DestinationNotFound)?,
    };
    if addresses.is_empty() {
        return Err(HttpError::DestinationNotFound);
    }
    if !named && addresses.iter().any(|address| !is_public_address(address.ip())) {
        return Err(HttpError::HttpRequestDenied);
    }
    Ok(addresses)
}

async fn connect(addresses: &[SocketAddr]) -> Result<TcpStream, HttpError> {
    let mut failure = None;
    for address in addresses {
        match TcpStream::connect(address).await {
            Ok(stream) => return Ok(stream),
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.map_or(HttpError::DestinationNotFound, HttpError::Connect))
}

async fn tls(host: &str, stream: TcpStream) -> Result<Box<dyn Stream>, HttpError> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.into(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(trogon_std::post_quantum_preferred_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|_| HttpError::TlsProtocolError)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name =
        rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| HttpError::HttpRequestUriInvalid)?;
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(server_name, stream)
        .await
        .map_err(HttpError::Tls)?;
    Ok(Box::new(stream))
}

async fn send_pinned(
    mut request: http::Request<HttpBody>,
    host: &str,
    addresses: &[SocketAddr],
    options: RequestOptions,
) -> Result<(http::Response<HttpBody>, Pin<HttpIo>), HttpError> {
    let use_tls = request.uri().scheme() == Some(&Scheme::HTTPS);
    let connect_timeout = options.connect_timeout.unwrap_or(Duration::MAX);
    let first_byte_timeout = options.first_byte_timeout.unwrap_or(Duration::MAX);
    let (mut sender, connection) = tokio::time::timeout(connect_timeout, async {
        let tcp = connect(addresses).await?;
        let stream: Box<dyn Stream> = if use_tls { tls(host, tcp).await? } else { Box::new(tcp) };
        hyper::client::conn::http1::Builder::new()
            .handshake(TokioIo::new(stream))
            .await
            .map_err(HttpError::from)
    })
    .await
    .map_err(|_| HttpError::ConnectionTimeout)??;
    *request.uri_mut() = Uri::builder()
        .path_and_query(request.uri().path_and_query().map_or("/", |path| path.as_str()))
        .build()
        .map_err(|_| HttpError::HttpRequestUriInvalid)?;
    let mut connection = Box::pin(connection);
    let mut connection_done = false;
    let send = tokio::time::timeout(first_byte_timeout, sender.send_request(request));
    tokio::pin!(send);
    let response = loop {
        tokio::select! {
            sent = &mut send => {
                break sent
                    .map_err(|_| HttpError::ConnectionReadTimeout)?
                    .map_err(HttpError::from)?;
            }
            finished = &mut connection, if !connection_done => {
                connection_done = true;
                finished.map_err(HttpError::from)?;
            }
        }
    };
    let io: Pin<HttpIo> = Box::pin(async move {
        if connection_done {
            return Ok(());
        }
        connection.await.map_err(HttpError::from)
    });
    Ok((response.map(|body| body.map_err(HttpError::from).boxed_unsync()), io))
}

fn bounded(options: Option<RequestOptions>, wall_time: Duration) -> RequestOptions {
    let clamp = |timeout: Option<Duration>| Some(timeout.map_or(wall_time, |t| t.min(wall_time)));
    let options = options.unwrap_or(RequestOptions {
        connect_timeout: None,
        first_byte_timeout: None,
        between_bytes_timeout: None,
    });
    RequestOptions {
        connect_timeout: clamp(options.connect_timeout),
        first_byte_timeout: clamp(options.first_byte_timeout),
        between_bytes_timeout: clamp(options.between_bytes_timeout),
    }
}

impl WasiHttpHooks for HttpService {
    fn is_supported_scheme(&mut self, scheme: &Scheme) -> bool {
        self.grant.as_ref().is_some_and(|grant| grant.supports(scheme))
    }

    fn default_scheme(&mut self) -> Option<Scheme> {
        None
    }

    fn send_request(
        &mut self,
        request: http::Request<HttpBody>,
        options: Option<RequestOptions>,
        _response_io: HttpIo,
    ) -> Box<dyn Future<Output = HttpOutcome> + Send> {
        let denied = || Box::new(async { Err(HttpError::HttpRequestDenied) });
        let Some(grant) = self.grant.clone() else {
            return denied();
        };
        let uri = request.uri();
        let permitted = (*request.method() == Method::GET || *request.method() == Method::HEAD)
            && uri.scheme().is_some_and(|scheme| grant.supports(scheme))
            && host_of(uri).is_some_and(|host| grant.network.allows(host));
        if !permitted {
            return denied();
        }
        let host = host_of(uri).unwrap_or_default().to_owned();
        let named = grant.network.names(&host);
        if !named && is_literal_private(&host) {
            return denied();
        }
        let port = uri
            .port_u16()
            .unwrap_or_else(|| if uri.scheme() == Some(&Scheme::HTTP) { 80 } else { 443 });
        let resolver = Arc::clone(&self.resolver);
        let limits = self.limits;
        let cancellation = self.cancellation.clone();
        let deadline = Instant::now() + limits.wall_time;
        let log = self.sent.clone();
        let started_at = SystemTime::now();
        let began = Instant::now();
        Box::new(async move {
            let exchange = async {
                let addresses = vetted_addresses(resolver.as_ref(), &host, port, named).await?;
                let options = bounded(options, limits.wall_time);
                let (response, io) = send_pinned(request, &host, &addresses, options).await?;
                let (parts, body) = response.into_parts();
                let body = LimitedBody::new(body.boxed_unsync(), limits.body_bytes, deadline, cancellation.clone());
                Ok::<_, HttpError>((http::Response::from_parts(parts, body.boxed_unsync()), io))
            };
            let sent = tokio::select! {
                biased;
                () = cancellation.cancelled() => Err(HttpError::InternalError(Some("cancelled".to_owned()))),
                sent = tokio::time::timeout_at(deadline, exchange) => {
                    sent.unwrap_or(Err(HttpError::HttpResponseTimeout))
                }
            };
            if let Some(log) = &log
                && let Ok(mut log) = log.lock()
            {
                log.push(sent_request(started_at, began.elapsed(), &sent));
            }
            let sent = sent?;
            let (response, io) = sent;
            Ok((response, Box::new(io) as HttpIo))
        })
    }
}

struct LimitedBody {
    inner: HttpBody,
    remaining: usize,
    limit: usize,
    deadline: Pin<Box<tokio::time::Sleep>>,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl LimitedBody {
    fn new(inner: HttpBody, limit: usize, deadline: Instant, cancellation: CancelToken) -> Self {
        Self {
            inner,
            remaining: limit,
            limit,
            deadline: Box::pin(tokio::time::sleep_until(deadline)),
            cancelled: Box::pin(async move { cancellation.cancelled().await }),
        }
    }
}

impl Body for LimitedBody {
    type Data = Bytes;
    type Error = HttpError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, HttpError>>> {
        let this = &mut *self;
        if this.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err(HttpError::InternalError(Some("cancelled".to_owned())))));
        }
        if this.deadline.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err(HttpError::HttpResponseTimeout)));
        }
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    if data.len() > this.remaining {
                        this.remaining = 0;
                        return Poll::Ready(Some(Err(HttpError::HttpResponseBodySize(Some(this.limit as u64)))));
                    }
                    this.remaining -= data.len();
                }
                Poll::Ready(Some(Ok(frame)))
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests;
