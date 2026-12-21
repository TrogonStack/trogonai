//! Supervised HTTPS listener for the Connector relay.
//!
//! The listener terminates TLS for the configured relay origin, reads exactly
//! one bounded HTTP/1.1 request, and hands the typed parsed request to the
//! native [`crate::execution::http_ingress`] adapter. It never serves
//! plaintext, HTTP/2, upgrades, pipelining, or a second request on a
//! connection.

mod streaming;

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::completion_outbox::CompletionAuditOutbox;
use super::http_admission::{HttpAdmissionRequest, HttpGrantResolver, stream_channel};
use super::http_ingress::{
    BodyFraming, ChunkedBodyDecoder, ChunkedProgress, FiniteHttp1Parser, HttpIngress, IngressAdmission,
    IngressDeadline, IngressError, IngressFailure, IngressLimits, IngressResponse, ParsedIngressRequest,
    TrustedHttpsEndpoint, TrustedHttpsOrigin,
};
use super::http_transport::{is_field_name, is_valid_field_value};
use super::{AcquisitionPort, HttpEffectPort, HttpInvocationRevalidator, IngressAdmissionPort};
use crate::journal::RelayJournal;

/// Non-zero owner fence for the journal claims made by this listener.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct OwnerFence(u64);

impl OwnerFence {
    pub const fn new(value: u64) -> Result<Self, OwnerFenceError> {
        if value == 0 {
            return Err(OwnerFenceError::Zero);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OwnerFenceError {
    #[error("the relay owner fence must be non-zero")]
    Zero,
}

/// PEM material for the listener certificate and optional caller trust.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayTlsFiles {
    certificate_chain: PathBuf,
    private_key: PathBuf,
    client_trust_anchors: Option<PathBuf>,
}

impl RelayTlsFiles {
    #[must_use]
    pub fn new(certificate_chain: impl Into<PathBuf>, private_key: impl Into<PathBuf>) -> Self {
        Self {
            certificate_chain: certificate_chain.into(),
            private_key: private_key.into(),
            client_trust_anchors: None,
        }
    }

    /// Requires a client certificate chaining to this bundle. Without it the
    /// deployment must restrict the listener to the trusted supervisor network.
    #[must_use]
    pub fn with_client_trust_anchors(mut self, path: impl Into<PathBuf>) -> Self {
        self.client_trust_anchors = Some(path.into());
        self
    }

    #[must_use]
    pub fn certificate_chain(&self) -> &Path {
        &self.certificate_chain
    }

    #[must_use]
    pub fn private_key(&self) -> &Path {
        &self.private_key
    }

    #[must_use]
    pub fn client_trust_anchors(&self) -> Option<&Path> {
        self.client_trust_anchors.as_deref()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TlsConfigError {
    #[error("cannot read {path}")]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} holds no certificate")]
    NoCertificate { path: PathBuf },
    #[error("{path} holds no private key")]
    NoPrivateKey { path: PathBuf },
    #[error("a client trust anchor in {path} is not usable")]
    InvalidTrustAnchor {
        path: PathBuf,
        #[source]
        source: rustls::Error,
    },
    #[error("the TLS protocol versions are not usable")]
    ProtocolVersions(#[source] rustls::Error),
    #[error("the client certificate verifier could not be built")]
    Verifier(#[source] rustls::server::VerifierBuilderError),
    #[error("the TLS certificate and key are not usable")]
    Configuration(#[source] rustls::Error),
}

/// A validated TLS server configuration for the relay origin.
#[derive(Clone)]
pub struct RelayTlsConfig {
    server: Arc<rustls::ServerConfig>,
}

impl std::fmt::Debug for RelayTlsConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayTlsConfig")
            .field("alpn", &self.server.alpn_protocols)
            .finish_non_exhaustive()
    }
}

impl RelayTlsConfig {
    /// A loopback fixture can hold its ephemeral TLS key entirely in memory.
    #[cfg(feature = "test-support")]
    pub fn for_fixture(mut config: rustls::ServerConfig) -> Self {
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Self {
            server: Arc::new(config),
        }
    }

    /// Loads the certificate chain and key, and optionally requires callers to
    /// present a certificate chaining to the configured anchors.
    pub fn from_pem_files(files: &RelayTlsFiles) -> Result<Self, TlsConfigError> {
        trogon_std::tls::install_default_crypto_provider();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let builder = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .map_err(TlsConfigError::ProtocolVersions)?;
        let chain = read_certificates(&files.certificate_chain)?;
        let key = read_private_key(&files.private_key)?;
        let mut config = match &files.client_trust_anchors {
            Some(path) => {
                let mut roots = rustls::RootCertStore::empty();
                for anchor in read_certificates(path)? {
                    roots.add(anchor).map_err(|source| TlsConfigError::InvalidTrustAnchor {
                        path: path.clone(),
                        source,
                    })?;
                }
                let verifier =
                    rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                        .build()
                        .map_err(TlsConfigError::Verifier)?;
                builder.with_client_cert_verifier(verifier).with_single_cert(chain, key)
            }
            None => builder.with_no_client_auth().with_single_cert(chain, key),
        }
        .map_err(TlsConfigError::Configuration)?;
        // The finite profile is HTTP/1.1 only. ALPN refusal keeps an HTTP/2
        // client from reaching the request parser through protocol fallback.
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        if files.client_trust_anchors.is_some() {
            // Resumption would bypass the client-certificate verifier.
            config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
            config.send_tls13_tickets = 0;
        }
        Ok(Self {
            server: Arc::new(config),
        })
    }

    #[must_use]
    pub fn server_config(&self) -> Arc<rustls::ServerConfig> {
        Arc::clone(&self.server)
    }
}

fn read_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, TlsConfigError> {
    let file = std::fs::File::open(path).map_err(|source| TlsConfigError::Unreadable {
        path: path.to_owned(),
        source,
    })?;
    let mut reader = io::BufReader::new(file);
    let certificates = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| TlsConfigError::Unreadable {
            path: path.to_owned(),
            source,
        })?;
    if certificates.is_empty() {
        return Err(TlsConfigError::NoCertificate { path: path.to_owned() });
    }
    Ok(certificates)
}

fn read_private_key(path: &Path) -> Result<PrivateKeyDer<'static>, TlsConfigError> {
    let file = std::fs::File::open(path).map_err(|source| TlsConfigError::Unreadable {
        path: path.to_owned(),
        source,
    })?;
    let mut reader = io::BufReader::new(file);
    rustls_pemfile::private_key(&mut reader)
        .map_err(|source| TlsConfigError::Unreadable {
            path: path.to_owned(),
            source,
        })?
        .ok_or_else(|| TlsConfigError::NoPrivateKey { path: path.to_owned() })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum HttpsListenerConfigError {
    #[error("the TLS handshake timeout must be non-zero")]
    InvalidHandshakeTimeout,
    #[error("the graceful drain timeout must be non-zero")]
    InvalidDrainTimeout,
    #[error("the connection limit must be non-zero")]
    InvalidMaxConnections,
}

/// Socket, deadline and concurrency policy for the supervised listener.
#[derive(Clone, Debug)]
pub struct HttpsListenerConfig {
    origin: TrustedHttpsOrigin,
    owner_fence: OwnerFence,
    limits: IngressLimits,
    handshake_timeout: Duration,
    drain_timeout: Duration,
    max_connections: usize,
}

impl HttpsListenerConfig {
    #[must_use]
    pub fn new(origin: TrustedHttpsOrigin, owner_fence: OwnerFence, limits: IngressLimits) -> Self {
        let longest = limits.total_deadline().max(limits.transport().stream_deadline());
        let drain_timeout = longest.saturating_add(DEFAULT_HANDSHAKE_TIMEOUT);
        Self {
            origin,
            owner_fence,
            limits,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            drain_timeout,
            max_connections: limits.process_concurrency().max(1),
        }
    }

    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Result<Self, HttpsListenerConfigError> {
        if timeout.is_zero() {
            return Err(HttpsListenerConfigError::InvalidHandshakeTimeout);
        }
        self.handshake_timeout = timeout;
        Ok(self)
    }

    pub fn with_drain_timeout(mut self, timeout: Duration) -> Result<Self, HttpsListenerConfigError> {
        if timeout.is_zero() {
            return Err(HttpsListenerConfigError::InvalidDrainTimeout);
        }
        self.drain_timeout = timeout;
        Ok(self)
    }

    pub fn with_max_connections(mut self, max_connections: usize) -> Result<Self, HttpsListenerConfigError> {
        if max_connections == 0 {
            return Err(HttpsListenerConfigError::InvalidMaxConnections);
        }
        self.max_connections = max_connections;
        Ok(self)
    }

    #[must_use]
    pub const fn origin(&self) -> &TrustedHttpsOrigin {
        &self.origin
    }

    #[must_use]
    pub const fn owner_fence(&self) -> OwnerFence {
        self.owner_fence
    }

    #[must_use]
    pub const fn limits(&self) -> &IngressLimits {
        &self.limits
    }

    #[must_use]
    pub const fn handshake_timeout(&self) -> Duration {
        self.handshake_timeout
    }

    #[must_use]
    pub const fn drain_timeout(&self) -> Duration {
        self.drain_timeout
    }

    #[must_use]
    pub const fn max_connections(&self) -> usize {
        self.max_connections
    }
}

/// One request-processing service. Implemented by the native ingress.
pub trait IngressService: Send + Sync + 'static {
    fn begin(&self) -> Result<IngressAdmission, IngressFailure>;

    fn handle(
        &self,
        admission: IngressAdmission,
        request: ParsedIngressRequest,
        owner_fence: OwnerFence,
    ) -> impl Future<Output = IngressResponse> + Send;
}

/// Builds a service only after the socket layer has terminated TLS.
pub trait IngressServiceFactory: Send + Sync + 'static {
    type Service: IngressService;
    type Error: std::error::Error + Send + Sync + 'static;

    fn build(&self, endpoint: TrustedHttpsEndpoint) -> Result<Self::Service, Self::Error>;
}

impl<J, P, A, E, Q, R> IngressService for HttpIngress<J, P, A, E, Q, R>
where
    J: RelayJournal + 'static,
    P: AcquisitionPort + 'static,
    A: HttpInvocationRevalidator + 'static,
    E: for<'request> HttpEffectPort<HttpAdmissionRequest<'request>> + 'static,
    Q: IngressAdmissionPort + 'static,
    R: HttpGrantResolver + 'static,
{
    fn begin(&self) -> Result<IngressAdmission, IngressFailure> {
        HttpIngress::begin(self)
    }

    async fn handle(
        &self,
        admission: IngressAdmission,
        request: ParsedIngressRequest,
        owner_fence: OwnerFence,
    ) -> IngressResponse {
        HttpIngress::handle(self, admission, request, owner_fence.get()).await
    }
}

/// A bound TCP listener, a TLS configuration, and the ingress factory.
pub struct SupervisedHttpsListener<F> {
    listener: TcpListener,
    tls: RelayTlsConfig,
    factory: Arc<F>,
    config: HttpsListenerConfig,
    connection_slots: Arc<Semaphore>,
    completion_audit: Option<CompletionAuditOutbox>,
}

impl<F> SupervisedHttpsListener<F>
where
    F: IngressServiceFactory,
{
    #[must_use]
    pub fn new(listener: TcpListener, tls: RelayTlsConfig, factory: Arc<F>, config: HttpsListenerConfig) -> Self {
        let connection_slots = Arc::new(Semaphore::new(config.max_connections()));
        Self {
            listener,
            tls,
            factory,
            config,
            connection_slots,
            completion_audit: None,
        }
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub(super) fn with_completion_audit(mut self, completion_audit: Option<CompletionAuditOutbox>) -> Self {
        self.completion_audit = completion_audit;
        self
    }

    /// Accepts and serves until `shutdown` is cancelled, then gives in-flight
    /// requests the configured drain window before aborting them.
    pub async fn run(self, shutdown: CancellationToken) {
        if let Err(error) = self.run_checked(shutdown).await {
            tracing::error!(%error, "relay stopped after the completion audit worker failed");
        }
    }

    pub(super) async fn run_checked(
        mut self,
        shutdown: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let completion_audit = self.completion_audit.take();
        let serve = self.serve(shutdown.clone());
        let Some(completion_audit) = completion_audit else {
            serve.await;
            return Ok(());
        };
        tokio::pin!(serve);
        tokio::select! {
            () = &mut serve => Ok(()),
            result = completion_audit.run(shutdown.clone()) => {
                shutdown.cancel();
                serve.await;
                result
            }
        }
    }

    async fn serve(self, shutdown: CancellationToken) {
        let acceptor = TlsAcceptor::from(self.tls.server_config());
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, _peer)) => {
                        while connections.try_join_next().is_some() {}
                        let Ok(slot) = Arc::clone(&self.connection_slots).try_acquire_owned() else {
                            continue;
                        };
                        connections.spawn(serve_connection(
                            stream,
                            slot,
                            acceptor.clone(),
                            Arc::clone(&self.factory),
                            self.config.clone(),
                        ));
                    }
                    Err(_) => {
                        tokio::select! {
                            () = shutdown.cancelled() => break,
                            () = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                        }
                    }
                },
            }
        }
        let drain = tokio::time::sleep(self.config.drain_timeout);
        tokio::pin!(drain);
        while !connections.is_empty() {
            tokio::select! {
                () = &mut drain => break,
                _ = connections.join_next() => {}
            }
        }
        connections.shutdown().await;
    }
}

async fn serve_connection<F>(
    stream: TcpStream,
    _slot: OwnedSemaphorePermit,
    acceptor: TlsAcceptor,
    factory: Arc<F>,
    config: HttpsListenerConfig,
) where
    F: IngressServiceFactory,
{
    let mut tls = match tokio::time::timeout(config.handshake_timeout, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        _ => return,
    };
    // This marker is constructed only after a successful handshake.
    let endpoint = TrustedHttpsEndpoint::from_terminated_tls(config.origin.clone());
    let service = match factory.build(endpoint.clone()) {
        Ok(service) => service,
        Err(_) => {
            let response = IngressResponse::from_failure(IngressFailure::InternalConnectionFailure);
            let _ = write_response(
                &mut tls,
                &response,
                "GET",
                IngressDeadline::start(config.handshake_timeout),
                config.limits.transport().max_response_header_section,
            )
            .await;
            return;
        }
    };
    let admission = match service.begin() {
        Ok(admission) => admission,
        Err(failure) => {
            let response = IngressResponse::from_failure(failure);
            let _ = write_response(
                &mut tls,
                &response,
                "GET",
                IngressDeadline::start(config.handshake_timeout),
                config.limits.transport().max_response_header_section,
            )
            .await;
            return;
        }
    };
    let deadline = admission.deadline();
    let (response, method) = match read_request(&mut tls, &endpoint, &config.limits, deadline).await {
        Ok(request) => {
            let method = request.method().to_owned();
            if request.headers().iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("accept") && value.trim().eq_ignore_ascii_case("text/event-stream")
            }) {
                // The signed request and the pinned profile are checked in the effect.
                // The header alone can only allocate a bounded return channel.
                let (sender, receiver) = stream_channel(1);
                let mode = sender.mode.subscribe();
                let stream_deadline = admission.stream_deadline();
                let handle = service.handle(admission, request.with_stream_sender(sender), config.owner_fence);
                let result = streaming::forward(
                    &mut tls,
                    receiver,
                    handle,
                    mode,
                    deadline,
                    stream_deadline,
                    config.limits.transport().max_response_header_section,
                )
                .await;
                match result {
                    Ok(Some(response)) => (response, method),
                    _ => return,
                }
            } else {
                let response = service.handle(admission, request, config.owner_fence).await;
                (response, method)
            }
        }
        Err(failure) => (IngressResponse::from_failure(failure), "POST".to_owned()),
    };
    let _ = write_response(
        &mut tls,
        &response,
        &method,
        deadline,
        config.limits.transport().max_response_header_section,
    )
    .await;
}

async fn read_request<S>(
    stream: &mut S,
    endpoint: &TrustedHttpsEndpoint,
    limits: &IngressLimits,
    deadline: IngressDeadline,
) -> Result<ParsedIngressRequest, IngressFailure>
where
    S: AsyncRead + Unpin,
{
    let max_head = limits
        .max_request_target()
        .checked_add(limits.max_request_header_section())
        .and_then(|value| value.checked_add(REQUEST_LINE_OVERHEAD))
        .ok_or(IngressError::InvalidLimits)?;
    let mut received = Vec::with_capacity(max_head.min(16 * 1024));
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        if let Some(end) = find_head_end(&received) {
            break end;
        }
        if received.len() > max_head {
            return Err(IngressError::HeadersTooLarge.into());
        }
        let read = read_some(stream, &mut buffer, deadline).await?;
        if read == 0 {
            return Err(IngressError::InvalidHead.into());
        }
        received.extend_from_slice(&buffer[..read]);
    };
    if head_end > max_head {
        return Err(IngressError::HeadersTooLarge.into());
    }
    let parser = FiniteHttp1Parser::new(endpoint, limits);
    let parsed = parser.parse_head(&received[..head_end]).map_err(IngressFailure::from)?;
    match parsed.body_framing() {
        BodyFraming::Empty => {
            if received.len() != head_end {
                return Err(IngressError::TrailingBytes.into());
            }
            parsed.finish(&[]).map_err(IngressFailure::from)
        }
        BodyFraming::ContentLength(length) => {
            while received.len() - head_end < length {
                let read = read_some(stream, &mut buffer, deadline).await?;
                if read == 0 {
                    return Err(IngressError::BodyFraming.into());
                }
                received.extend_from_slice(&buffer[..read]);
            }
            parsed.finish(&received[head_end..]).map_err(IngressFailure::from)
        }
        BodyFraming::Chunked => {
            let max_wire = max_transfer_coded_body(limits.max_request_content());
            let mut decoder = ChunkedBodyDecoder::new(limits.max_request_content());
            let mut consumed = 0usize;
            loop {
                let available = &received[head_end + consumed..];
                let (progress, used) = decoder.push(available).map_err(IngressFailure::from)?;
                consumed += used;
                if progress == ChunkedProgress::Complete {
                    return parsed.finish(&received[head_end..]).map_err(IngressFailure::from);
                }
                if received.len() - head_end >= max_wire {
                    return Err(IngressError::ContentTooLarge.into());
                }
                let read = read_some(stream, &mut buffer, deadline).await?;
                if read == 0 {
                    return Err(IngressError::BodyFraming.into());
                }
                received.extend_from_slice(&buffer[..read]);
                if received.len() - head_end > max_wire {
                    return Err(IngressError::ContentTooLarge.into());
                }
            }
        }
    }
}

fn max_transfer_coded_body(max_content: usize) -> usize {
    max_content
        .saturating_mul(CHUNK_WIRE_MULTIPLIER)
        .saturating_add(CHUNK_WIRE_OVERHEAD)
}

fn find_head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

async fn read_some<S>(stream: &mut S, buffer: &mut [u8], deadline: IngressDeadline) -> Result<usize, IngressFailure>
where
    S: AsyncRead + Unpin,
{
    if deadline.is_elapsed() {
        return Err(IngressFailure::InputRejected);
    }
    match tokio::time::timeout_at(deadline.instant(), stream.read(buffer)).await {
        Ok(Ok(read)) => Ok(read),
        _ => Err(IngressFailure::InputRejected),
    }
}

async fn write_response<S>(
    stream: &mut S,
    response: &IngressResponse,
    method: &str,
    deadline: IngressDeadline,
    max_header_section: usize,
) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let fallback;
    let (head, response) = match encode_response(response, method, max_header_section) {
        Some(head) => (head, response),
        None => {
            fallback = IngressResponse::from_failure(IngressFailure::InternalConnectionFailure);
            let head = encode_response(&fallback, method, max_header_section)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "relay response framing failed"))?;
            (head, &fallback)
        }
    };
    write_all_with_deadline(stream, &head, deadline).await?;
    if !response_body_forbidden(response.status(), method) && !response.body().is_empty() {
        write_all_with_deadline(stream, response.body(), deadline).await?;
    }
    if deadline.is_elapsed() {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "relay deadline elapsed"));
    }
    match tokio::time::timeout_at(deadline.instant(), async {
        stream.flush().await?;
        stream.shutdown().await
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "relay deadline elapsed")),
    }
}

fn encode_response(response: &IngressResponse, method: &str, max_header_section: usize) -> Option<Vec<u8>> {
    let status = response.status();
    let body_forbidden = response_body_forbidden(status, method);
    let preserve_content_length = method == "HEAD" || status == 304;
    let mut headers = Vec::new();
    let mut content_length: Option<Vec<u8>> = None;
    for (name, value) in response.headers() {
        if !is_field_name(name) || !is_valid_field_value(value) {
            return None;
        }
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "content-length" => {
                if content_length.is_some() {
                    return None;
                }
                content_length = Some(value.clone());
            }
            "transfer-encoding" | "connection" | "keep-alive" | "trailer" | "upgrade" => {}
            _ => headers.push((lower, value.clone())),
        }
    }

    let mut head = Vec::new();
    head.extend_from_slice(format!("HTTP/1.1 {status} {}\r\n", reason_phrase(status)).as_bytes());
    for (name, value) in &headers {
        head.extend_from_slice(name.as_bytes());
        head.extend_from_slice(b": ");
        head.extend_from_slice(value);
        head.extend_from_slice(b"\r\n");
    }
    if preserve_content_length {
        if let Some(value) = content_length {
            head.extend_from_slice(b"content-length: ");
            head.extend_from_slice(&value);
            head.extend_from_slice(b"\r\n");
        }
    } else if status != 204 && !(100..200).contains(&status) {
        let length = if body_forbidden { 0 } else { response.body().len() };
        head.extend_from_slice(format!("content-length: {length}\r\n").as_bytes());
    }
    head.extend_from_slice(b"connection: close\r\n\r\n");
    if head.len() > max_header_section.saturating_add(RESPONSE_HEAD_SLACK) {
        return None;
    }
    Some(head)
}

fn response_body_forbidden(status: u16, method: &str) -> bool {
    method == "HEAD" || matches!(status, 204 | 205 | 304) || (100..200).contains(&status)
}

const fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        205 => "Reset Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

async fn write_all_with_deadline<S>(stream: &mut S, bytes: &[u8], deadline: IngressDeadline) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    if deadline.is_elapsed() {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "relay deadline elapsed"));
    }
    match tokio::time::timeout_at(deadline.instant(), stream.write_all(bytes)).await {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "relay deadline elapsed")),
    }
}

#[cfg(test)]
mod tests;

mod constants;
use constants::ACCEPT_ERROR_BACKOFF;
use constants::CHUNK_WIRE_MULTIPLIER;
use constants::CHUNK_WIRE_OVERHEAD;
pub use constants::DEFAULT_HANDSHAKE_TIMEOUT;
pub use constants::DEFAULT_MAX_CONNECTIONS;
use constants::REQUEST_LINE_OVERHEAD;
use constants::RESPONSE_HEAD_SLACK;
