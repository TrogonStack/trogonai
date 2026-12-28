//! Native streaming HTTP transport.
//!
//! [`HttpTransport`] resolves when response headers arrive, while body chunks continue on a channel
//! so the caller can render a streaming model response. Blocking network work runs on a dedicated
//! thread. A request-owned drop guard interrupts idle socket reads, keeping cancellation
//! independent of another provider body chunk.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures_channel::{mpsc, oneshot};
use futures_core::Stream;
use trogonai_harness_host::http::ResponseCompletion;
use trogonai_harness_host::{HttpError, HttpRequest, HttpResponse, HttpTransport, Redirects};

use crate::http_agent::{RequestCancellation, RequestScope, cancellable_agent};
use crate::http_pool::HttpPool;

mod constants;
use constants::{
    CHUNK_BACKLOG, CHUNK_BYTES, MAX_ADMITTED_TLS_ROOT_BYTES, MAX_ADMITTED_TLS_ROOT_SET_BYTES, MAX_ADMITTED_TLS_ROOTS,
    POOL_DRAIN_BUDGET,
};

#[derive(Clone, Copy)]
struct DrainBudget {
    time: Duration,
    bytes: usize,
}

impl DrainBudget {
    fn after_discarding(self, bytes: usize) -> Self {
        Self {
            bytes: self.bytes.saturating_sub(bytes),
            ..self
        }
    }
}

struct CancelOnDrop {
    request: Arc<RequestCancellation>,
    completion: ResponseCompletion,
    pooled: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let budget = if self.pooled && self.completion.is_successful() {
            POOL_DRAIN_BUDGET.time
        } else {
            self.request.abort();
            Duration::ZERO
        };
        let _ = self.request.deadline.set(Instant::now() + budget);
    }
}

struct ResponseBody {
    receiver: mpsc::Receiver<Result<Bytes, HttpError>>,
    _cancel: CancelOnDrop,
}

impl Stream for ResponseBody {
    type Item = Result<Bytes, HttpError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.receiver).poll_next(context)
    }
}

/// The head of a response, sent back before the body is read.
struct ResponseHead {
    status: u16,
    headers: BTreeMap<String, String>,
}

/// Root certificates explicitly admitted by the embedding host.
///
/// Supplying this value must never disable certificate or hostname validation.
#[derive(Clone)]
pub struct AdmittedTlsRoots(Vec<Vec<u8>>);

impl AdmittedTlsRoots {
    /// Records owned DER certificates without installing global trust.
    #[must_use]
    pub fn admitted(der_certificates: Vec<Vec<u8>>) -> Self {
        Self(der_certificates)
    }
}

impl std::fmt::Debug for AdmittedTlsRoots {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdmittedTlsRoots")
            .field("certificates", &self.0.len())
            .finish_non_exhaustive()
    }
}

/// Sanitized refusal while configuring explicit native TLS trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NativeTlsConfigurationError {
    /// No explicit trust root was supplied.
    #[error("admitted TLS roots are empty")]
    EmptyRoots,
    /// At least one supplied certificate is not a usable DER trust anchor.
    #[error("invalid admitted TLS root certificate")]
    InvalidCertificate,
    /// More than 64 certificates were supplied.
    #[error("too many admitted TLS root certificates")]
    TooManyCertificates,
    /// A certificate exceeds 64 KiB or the complete set exceeds 1 MiB.
    #[error("admitted TLS root certificates exceed the size limit")]
    CertificatesTooLarge,
}

/// An HTTP client that uses the machine's network.
#[derive(Clone)]
pub struct NativeHttpTransport {
    /// How long a whole request may take, when the caller imposes a ceiling.
    timeout: Option<Duration>,
    /// Process-long pooled client for gateway chat traffic, when installed.
    pool: Option<Arc<HttpPool>>,
    admitted_tls_config: Option<ureq::tls::TlsConfig>,
}

impl std::fmt::Debug for NativeHttpTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeHttpTransport")
            .field("timeout", &self.timeout)
            .field("pool", &self.pool.as_ref().map(|_| "installed"))
            .finish()
    }
}

impl Default for NativeHttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeHttpTransport {
    /// A transport with no deadline of its own.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            timeout: None,
            pool: None,
            admitted_tls_config: None,
        }
    }

    /// A transport that borrows keep-alive connections from `pool`.
    #[must_use]
    pub fn with_pool(pool: Arc<HttpPool>) -> Self {
        Self {
            timeout: None,
            pool: Some(pool),
            admitted_tls_config: None,
        }
    }

    /// A transport that abandons a request that outlives `timeout`.
    #[must_use]
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
            pool: None,
            admitted_tls_config: None,
        }
    }

    /// A pooled transport that abandons a request that outlives `timeout`.
    #[must_use]
    pub fn pooled_with_timeout(pool: Arc<HttpPool>, timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
            pool: Some(pool),
            admitted_tls_config: None,
        }
    }

    /// Configures an unpooled client with exactly the host-admitted TLS roots.
    ///
    /// Existing constructors keep their existing trust policy. This constructor
    /// must reject invalid/empty/oversized root sets without fallback trust.
    pub fn with_admitted_roots(
        timeout: Duration,
        roots: AdmittedTlsRoots,
    ) -> Result<Self, NativeTlsConfigurationError> {
        if roots.0.is_empty() {
            return Err(NativeTlsConfigurationError::EmptyRoots);
        }
        if roots.0.len() > MAX_ADMITTED_TLS_ROOTS {
            return Err(NativeTlsConfigurationError::TooManyCertificates);
        }
        let mut total_bytes = 0_usize;
        for certificate in &roots.0 {
            total_bytes = total_bytes.saturating_add(certificate.len());
            if certificate.len() > MAX_ADMITTED_TLS_ROOT_BYTES || total_bytes > MAX_ADMITTED_TLS_ROOT_SET_BYTES {
                return Err(NativeTlsConfigurationError::CertificatesTooLarge);
            }
        }
        let mut validated_roots = rustls::RootCertStore::empty();
        for certificate in &roots.0 {
            validated_roots
                .add(rustls::pki_types::CertificateDer::from(certificate.as_slice()))
                .map_err(|_| NativeTlsConfigurationError::InvalidCertificate)?;
        }
        let certificates = roots
            .0
            .iter()
            .map(|certificate| ureq::tls::Certificate::from_der(certificate).to_owned());
        let admitted_tls_config = crate::tls_roots::client_tls_config(certificates.into());
        Ok(Self {
            timeout: Some(timeout),
            pool: None,
            admitted_tls_config: Some(admitted_tls_config),
        })
    }

    /// Trusts `roots` in addition to the bundled public roots on this transport.
    ///
    /// Applies to unpooled requests; a pooled transport uses its pool's client,
    /// so build the pool with [`HttpPool::with_extra_roots`] instead. Replaces
    /// any root set admitted earlier on this value.
    #[must_use]
    pub fn with_extra_roots(mut self, roots: &crate::tls_roots::ExtraTlsRoots) -> Self {
        self.admitted_tls_config = Some(roots.tls_config().clone());
        self
    }

    /// Whether this transport reuses a shared connection pool.
    #[must_use]
    pub fn uses_pool(&self) -> bool {
        self.pool.is_some()
    }

    /// The shared pool, when one is installed.
    #[must_use]
    pub fn pool(&self) -> Option<&Arc<HttpPool>> {
        self.pool.as_ref()
    }

    fn agent(&self, request: &HttpRequest) -> ureq::Agent {
        if let Some(pool) = &self.pool {
            return pool.agent_for(&request.url);
        }
        build_ephemeral_agent(self.timeout, request.redirects, self.admitted_tls_config.as_ref())
    }

    fn request_for_send(&self, mut request: HttpRequest) -> HttpRequest {
        if self.pool.is_some() {
            request = request.header("connection", "keep-alive");
        }
        request
    }
}

fn build_ephemeral_agent(
    timeout: Option<Duration>,
    redirects: Redirects,
    admitted_tls_config: Option<&ureq::tls::TlsConfig>,
) -> ureq::Agent {
    // An explicitly admitted set means exactly that set; only a transport
    // without one picks up the process's extra roots.
    let tls_config = admitted_tls_config.map_or_else(crate::tls_roots::process_tls_config, Clone::clone);
    let mut config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(tls_config);
    if matches!(redirects, Redirects::Returned) {
        config = config.max_redirects(0);
    }
    if let Some(timeout) = timeout {
        config = config.timeout_global(Some(timeout));
    }
    cancellable_agent(config.build())
}

/// Whether a failed request may already have reached the other end.
fn possibly_delivered(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::BadUri(_) => false,
        ureq::Error::Io(io) => !matches!(
            io.kind(),
            io::ErrorKind::ConnectionRefused
                | io::ErrorKind::AddrNotAvailable
                | io::ErrorKind::NetworkUnreachable
                | io::ErrorKind::HostUnreachable
        ),
        _ => true,
    }
}

fn transport_failure(error: &ureq::Error) -> HttpError {
    if matches!(error, ureq::Error::Timeout(_)) {
        return HttpError::Timeout;
    }
    HttpError::Transport {
        message: error.to_string(),
        possibly_delivered: possibly_delivered(error),
    }
}

struct BodyWriterWake(std::thread::Thread);

impl Wake for BodyWriterWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn send_body_chunk(
    sender: &mut mpsc::Sender<Result<Bytes, HttpError>>,
    chunk: Result<Bytes, HttpError>,
    waker: &Waker,
    cancellation: &RequestCancellation,
) -> Result<(), ()> {
    let mut context = Context::from_waker(waker);
    loop {
        if cancellation.aborted.load(Ordering::Acquire) {
            return Err(());
        }
        match sender.poll_ready(&mut context) {
            Poll::Ready(result) => {
                result.map_err(|_| ())?;
                return sender.start_send(chunk).map_err(|_| ());
            }
            Poll::Pending => std::thread::park(),
        }
    }
}

/// Performs the request and reports the head, then streams the body.
fn perform(
    agent: ureq::Agent,
    request: HttpRequest,
    pool: Option<Arc<HttpPool>>,
    head: oneshot::Sender<Result<ResponseHead, HttpError>>,
    mut body: mpsc::Sender<Result<Bytes, HttpError>>,
    cancellation: Arc<RequestCancellation>,
    timeout: Option<Duration>,
) {
    let _ = cancellation.worker.set(std::thread::current());
    let _worker = pool.as_ref().map(|pool| pool.track_request(&cancellation));
    let _scope = RequestScope::enter(Arc::clone(&cancellation));
    if cancellation.aborted.load(Ordering::Acquire) {
        let _ = head.send(Err(HttpError::Cancelled));
        return;
    }
    let response = match send_blocking(&agent, request, timeout) {
        Ok(response) => response,
        Err(error) => {
            let _ = head.send(Err(error));
            return;
        }
    };

    let status = response.status().as_u16();
    let mut headers = BTreeMap::new();
    for (name, value) in response.headers() {
        if let Ok(value) = value.to_str() {
            headers.insert(name.as_str().to_ascii_lowercase(), value.to_owned());
        }
    }

    if head.send(Ok(ResponseHead { status, headers })).is_err() {
        return;
    }

    let mut reader = response.into_body().into_reader();
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    let waker = Waker::from(Arc::new(BodyWriterWake(std::thread::current())));
    loop {
        if cancellation.aborted.load(Ordering::Acquire) {
            return;
        }
        match reader.read(&mut buffer) {
            Ok(0) => {
                if let Some(pool) = &pool {
                    pool.note_activity();
                }
                return;
            }
            Ok(read) => {
                if send_body_chunk(
                    &mut body,
                    Ok(Bytes::copy_from_slice(&buffer[..read])),
                    &waker,
                    &cancellation,
                )
                .is_err()
                {
                    if let Some(pool) = &pool
                        && !cancellation.aborted.load(Ordering::Acquire)
                        && drain_remaining(&mut reader, POOL_DRAIN_BUDGET.after_discarding(read))
                    {
                        pool.note_activity();
                    }
                    return;
                }
            }
            Err(error) => {
                let _ = send_body_chunk(
                    &mut body,
                    Err(HttpError::Transport {
                        message: error.to_string(),
                        possibly_delivered: true,
                    }),
                    &waker,
                    &cancellation,
                );
                return;
            }
        }
    }
}

/// Drains an unread body so a keep-alive connection can return to the pool.
fn drain_remaining(reader: &mut dyn Read, budget: DrainBudget) -> bool {
    let deadline = Instant::now() + budget.time;
    let mut remaining = budget.bytes;
    let mut scratch = [0_u8; CHUNK_BYTES];
    while remaining > 0 && Instant::now() < deadline {
        let read_limit = remaining.min(scratch.len());
        match reader.read(&mut scratch[..read_limit]) {
            Ok(0) => return true,
            Ok(read) => remaining -= read,
            Err(_) => return false,
        }
    }
    false
}

fn send_blocking(
    agent: &ureq::Agent,
    request: HttpRequest,
    timeout: Option<Duration>,
) -> Result<ureq::http::Response<ureq::Body>, HttpError> {
    let mut builder = ureq::http::Request::builder()
        .method(request.method.as_str())
        .uri(&request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let body = request.body.unwrap_or_default();
    let built = builder
        .body(body.as_ref())
        .map_err(|error| HttpError::InvalidRequest(error.to_string()))?;
    let built = if let Some(timeout) = timeout {
        agent.configure_request(built).timeout_global(Some(timeout)).build()
    } else {
        built
    };
    agent.run(built).map_err(|error| transport_failure(&error))
}

#[async_trait]
impl HttpTransport for NativeHttpTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.send_with_completion(request, ResponseCompletion::default()).await
    }

    async fn send_with_completion(
        &self,
        request: HttpRequest,
        completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        if request.url.is_empty() {
            return Err(HttpError::InvalidRequest("no url".to_owned()));
        }

        let request = self.request_for_send(request);
        let agent = self.agent(&request);
        self.send_via(agent, request, completion).await
    }
}

/// Only POST to the configured loopback proxy. Never follows redirects or environment proxies.
#[derive(Clone)]
pub struct LoopbackTransport {
    url: String,
    agent: ureq::Agent,
}

impl LoopbackTransport {
    /// Pins a single model route before the host starts reading requests.
    ///
    /// # Errors
    /// Rejects any endpoint other than the three supported local model routes.
    pub fn new(url: String) -> Result<Self, &'static str> {
        let (port, path) = url
            .strip_prefix("http://127.0.0.1:")
            .and_then(|rest| rest.split_once('/'))
            .ok_or("expected a loopback URL")?;
        let number = port
            .parse::<std::num::NonZeroU16>()
            .map_err(|_| "expected a proxy port")?;
        if port != number.to_string() || !matches!(path, "v1/messages" | "v1/chat/completions" | "v1/responses") {
            return Err("expected a local model route");
        }
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(120)))
            .build();
        Ok(Self {
            url,
            agent: cancellable_agent(config),
        })
    }
}

#[async_trait]
impl HttpTransport for LoopbackTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.send_with_completion(request, ResponseCompletion::default()).await
    }

    async fn send_with_completion(
        &self,
        request: HttpRequest,
        completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        if request.url != self.url || request.method.as_str() != "POST" {
            return Err(HttpError::InvalidRequest("unadmitted hosted request".to_owned()));
        }
        NativeHttpTransport::default()
            .send_via(self.agent.clone(), request, completion)
            .await
    }
}

impl NativeHttpTransport {
    async fn send_via(
        &self,
        agent: ureq::Agent,
        request: HttpRequest,
        completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        let pool = self.pool.clone();
        let (head_tx, head_rx) = oneshot::channel();
        let (body_tx, body_rx) = mpsc::channel(CHUNK_BACKLOG);
        let cancellation = Arc::new(RequestCancellation::default());
        let cancel = CancelOnDrop {
            request: Arc::clone(&cancellation),
            completion,
            pooled: self.pool.is_some(),
        };
        let timeout = self.timeout;

        std::thread::Builder::new()
            .name("trogonai-http".to_owned())
            .spawn(move || perform(agent, request, pool, head_tx, body_tx, cancellation, timeout))
            .map_err(|error| HttpError::Transport {
                message: format!("could not start a thread for the request: {error}"),
                possibly_delivered: false,
            })?;

        let head = head_rx.await.map_err(|_| HttpError::Transport {
            message: "the request ended without reporting a response".to_owned(),
            possibly_delivered: true,
        })??;

        Ok(HttpResponse {
            status: head.status,
            headers: head.headers,
            body: Box::pin(ResponseBody {
                receiver: body_rx,
                _cancel: cancel,
            }),
        })
    }
}

#[cfg(test)]
mod tests;
