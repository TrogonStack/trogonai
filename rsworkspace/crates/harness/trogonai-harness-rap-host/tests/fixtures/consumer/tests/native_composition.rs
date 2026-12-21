//! Real native HTTPS dispatch composed with fenced callback intake and native storage.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "test support reads the variables the test runner and the developer set to locate artifacts and to opt out; there is no injected environment in a test binary"
    )
)]

use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{FutureExt, StreamExt};
use http_body::{Body, Frame, SizeHint};
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose};
use rustls::ServerConfig;
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{
    DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalOperationId,
    ExternalTransportError, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::http::{HttpRequest, HttpTransport};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::http::{AdmittedTlsRoots, NativeHttpTransport};
use trogonai_harness_host_native::{BlockingTimer, SystemClock, open_private_dir};
use trogonai_harness_rap_host::http::{CallbackHttp, ReadFence};
use trogonai_harness_rap_host::outbound::{
    AdmittedRapEndpoint, CallbackDestination, ControlledStatusQuery, ControlledStatusService, MAX_INVOCATION_BYTES,
    MAX_TOOLSET_BYTES, OutboundBinding, RapOutbound,
};
use trogonai_harness_rap_host::{
    AuthenticationRejectedError, CallbackVerifier, MAX_CALLBACK_BODY_BYTES, ProducerBinding, RapHost, ReadOnlyTool,
};
use trogonai_harness_types::{
    ContentHash, PersistedToolStatus, SecretBytes, ToolCall, ToolCallId, ToolName, UnixMillis,
};

const PEER_LIMIT: Duration = Duration::from_secs(2);
const CLIENT_LIMIT: Duration = Duration::from_secs(3);
const TEXT: &str = "sample is ready";

fn ensure(condition: bool, message: &'static str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn producer() -> ProducerId {
    ProducerId::new("native-read-service").unwrap()
}
fn group() -> JournalId {
    JournalId::new("native-rap-session").unwrap()
}
fn tool() -> ToolName {
    ToolName::new("read_status").unwrap()
}

fn fresh_credential() -> SecretBytes {
    let mut entropy = [0_u8; 32];
    getrandom::fill(&mut entropy).expect("fixture entropy");
    let mut bytes = b"Bearer ".to_vec();
    for byte in &mut entropy {
        bytes.push(b'A' + (*byte & 15));
        bytes.push(b'A' + (*byte >> 4));
        *byte = 0;
    }
    SecretBytes::new(bytes)
}

fn digest(url: &str, body: &[u8]) -> ContentHash {
    let mut bytes = url.as_bytes().to_vec();
    bytes.push(b'\n');
    bytes.extend_from_slice(body);
    ContentHash::of(&bytes)
}

struct NativeDirectory {
    path: PathBuf,
    clock: Arc<SystemClock>,
}

impl NativeDirectory {
    fn new() -> Self {
        let parent = std::fs::canonicalize(std::env::temp_dir()).expect("fixture temporary root");
        loop {
            let mut nonce = [0_u8; 16];
            getrandom::fill(&mut nonce).expect("fixture directory entropy");
            let name: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
            let path = parent.join(format!("trogonai-rap-native-{name}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    return Self {
                        path,
                        clock: Arc::new(SystemClock::new()),
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => panic!("private fixture directory unavailable"),
            }
        }
    }

    fn store(&self) -> Arc<DurableJournalStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(open_private_dir(&self.path).expect("admitted fixture directory")),
                self.clock.clone(),
                Arc::new(BlockingTimer),
                CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .expect("bounded native fixture store"),
        )
    }
}

impl Drop for NativeDirectory {
    fn drop(&mut self) {
        let removed = std::fs::remove_dir_all(&self.path);
        if !std::thread::panicking() {
            assert!(removed.is_ok(), "private fixture directory cleanup failed");
        }
    }
}

fn tls_material() -> (Arc<ServerConfig>, Vec<u8>) {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::CommonName, "native-composition-fixture-root");
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::CrlSign,
    ];
    let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let leaf_params = CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()]).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = leaf_params.signed_by(&leaf_key, &ca).unwrap();
    let private = SecretBytes::new(leaf_key.serialize_der());
    let config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivatePkcs8KeyDer::from(private.expose().to_vec()).into(),
        )
        .unwrap();
    (Arc::new(config), ca.der().as_ref().to_vec())
}

struct Verifier {
    credential: SecretBytes,
    calls: AtomicUsize,
}

impl CallbackVerifier for Verifier {
    fn verify(
        &self,
        supplied_producer: &ProducerId,
        supplied: Option<&SecretBytes>,
    ) -> Result<(), AuthenticationRejectedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if supplied_producer == &producer() && supplied == Some(&self.credential) {
            Ok(())
        } else {
            Err(AuthenticationRejectedError)
        }
    }
}

#[derive(Default)]
struct Observation {
    discovery: AtomicUsize,
    invocations: AtomicUsize,
    attempted_before_post: AtomicBool,
    callback_connections: AtomicUsize,
    adapter_calls: AtomicUsize,
    body_polls_before_auth: AtomicUsize,
    body_bytes: AtomicUsize,
    socket_reads: AtomicUsize,
    socket_reads_at_fence: AtomicUsize,
    fenced: AtomicBool,
    acknowledged_pending_before_wire_reply: AtomicBool,
    callback_status: Mutex<Option<(u16, usize)>>,
}

#[derive(Clone)]
struct Fence(Arc<Observation>);

impl ReadFence for Fence {
    fn close(&self) {
        if !self.0.fenced.swap(true, Ordering::SeqCst) {
            self.0
                .socket_reads_at_fence
                .store(self.0.socket_reads.load(Ordering::SeqCst), Ordering::SeqCst);
        }
    }
}

struct FencedIo<I> {
    inner: I,
    fence: Fence,
}

impl<I: AsyncRead + Unpin> AsyncRead for FencedIo<I> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.fence.0.fenced.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        self.fence.0.socket_reads.fetch_add(1, Ordering::SeqCst);
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for FencedIo<I> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct ProbedBody<B> {
    inner: B,
    verifier: Arc<Verifier>,
    observed: Arc<Observation>,
}

impl<B: Body<Data = Bytes> + Unpin> Body for ProbedBody<B> {
    type Data = Bytes;
    type Error = B::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.verifier.calls.load(Ordering::SeqCst) == 0 {
            self.observed.body_polls_before_auth.fetch_add(1, Ordering::SeqCst);
        }
        let frame = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &frame
            && let Some(data) = frame.data_ref()
        {
            self.observed.body_bytes.fetch_add(data.len(), Ordering::SeqCst);
        }
        frame
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

struct Evidence {
    operation: RegisteredOperation,
    invocation_url: String,
    callback_url: String,
    base_url: String,
    accepted: Mutex<Option<ExternalAcceptance>>,
    queries: AtomicUsize,
}

#[async_trait(?Send)]
impl ControlledStatusService for Evidence {
    async fn lookup(&self, query: ControlledStatusQuery<'_>) -> Result<ExternalLookup, ExternalTransportError> {
        if query.producer != &producer()
            || query.group != &group()
            || query.operation != &self.operation
            || query.endpoint.base_url() != self.base_url
            || query.endpoint.invocation_url() != self.invocation_url
            || query.callback.as_str() != self.callback_url
        {
            return Err(ExternalTransportError::Conflict);
        }
        self.queries.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .accepted
            .lock()
            .unwrap()
            .clone()
            .map(ExternalLookup::Accepted)
            .unwrap_or(ExternalLookup::Unknown))
    }
}

async fn seed(
    store: Arc<DurableJournalStore>,
    clock: Arc<SystemClock>,
    operation: &RegisteredOperation,
) -> io::Result<WorkerClaim> {
    let mut journal = Journal::open(store.clone(), group())
        .await
        .map_err(|_| io::Error::other("native journal open failed"))?;
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
    ))
    .map_err(|_| io::Error::other("existing progress fixture invalid"))?;
    let checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
        &fixture["plain"]["events"][0]["data"],
    )
    .map_err(|_| io::Error::other("existing progress checkpoint invalid"))?;
    journal
        .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
            checkpoint,
            placed: Vec::new(),
            model: None,
            turn_id: None,
        })))
        .await
        .map_err(|_| io::Error::other("native progress persistence failed"))?;
    journal
        .append(JournalEvent::ToolIntent(vec![operation.call.clone()]))
        .await
        .map_err(|_| io::Error::other("native tool-intent persistence failed"))?;
    let claim = store
        .claim(ClaimRequest {
            journal_id: group(),
            worker: WorkerId::new("native-composition-worker").unwrap(),
            predecessor: None,
            deadline: UnixMillis::from_system_time(clock.now() + Duration::from_secs(60))
                .ok_or_else(|| io::Error::other("fixture claim deadline invalid"))?,
            recovery_limit: RecoveryLimit::new(4).unwrap(),
        })
        .await
        .map_err(|_| io::Error::other("native worker claim failed"))?;
    ExternalInbox::new(store, group(), producer())
        .register(&claim, operation.clone())
        .await
        .map_err(|_| io::Error::other("native claimed registration failed"))?;
    Ok(claim)
}

fn authorized(request: &Request<hyper::body::Incoming>, credential: &SecretBytes) -> bool {
    let mut values = request.headers().get_all("authorization").iter();
    values
        .next()
        .is_some_and(|value| value.as_bytes() == credential.expose())
        && values.next().is_none()
}

async fn bounded_body(mut body: hyper::body::Incoming, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| io::Error::other("fixture request body failed"))?;
        if let Some(data) = frame.data_ref() {
            ensure(
                data.len() <= limit.saturating_sub(bytes.len()),
                "fixture request body cap",
            )?;
            bytes.extend_from_slice(data);
        } else {
            return Err(io::Error::other("fixture request trailers refused"));
        }
    }
    Ok(bytes)
}

fn response(body: Vec<u8>) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::OK)
        .header("connection", "close")
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap()
}

struct OutgoingPeer {
    store: Arc<DurableJournalStore>,
    evidence: Arc<Evidence>,
    authorization: SecretBytes,
    expected: Vec<u8>,
    manifest: Vec<u8>,
    observed: Arc<Observation>,
}

async fn serve_outgoing(listener: TcpListener, tls: Arc<ServerConfig>, peer: OutgoingPeer) -> io::Result<()> {
    let OutgoingPeer {
        store,
        evidence,
        authorization,
        expected,
        manifest,
        observed,
    } = peer;
    for index in 0..2 {
        let (socket, _) = tokio::time::timeout(PEER_LIMIT, listener.accept())
            .await
            .map_err(|_| io::Error::other("outgoing peer accept deadline"))?
            .map_err(|_| io::Error::other("outgoing peer accept failed"))?;
        let stream = tokio::time::timeout(PEER_LIMIT, TlsAcceptor::from(tls.clone()).accept(socket))
            .await
            .map_err(|_| io::Error::other("outgoing peer TLS deadline"))?
            .map_err(|_| io::Error::other("outgoing peer TLS failed"))?;
        let store = store.clone();
        let evidence = evidence.clone();
        let expected = expected.clone();
        let manifest = manifest.clone();
        let observed = observed.clone();
        let credential = SecretBytes::new(authorization.expose().to_vec());
        let connection_observed = observed.clone();
        let service = service_fn(move |request: Request<hyper::body::Incoming>| {
            let store = store.clone();
            let evidence = evidence.clone();
            let expected = expected.clone();
            let manifest = manifest.clone();
            let observed = observed.clone();
            let credential = SecretBytes::new(credential.expose().to_vec());
            async move {
                ensure(authorized(&request, &credential), "outgoing peer credential mismatch")?;
                ensure(request.uri().query().is_none(), "outgoing peer query refused")?;
                ensure(
                    request.headers().get("accept").is_some_and(|v| v == "application/json"),
                    "outgoing peer accept media mismatch",
                )?;
                let method = request.method().clone();
                let path = request.uri().path().to_owned();
                let content_type = request.headers().get("content-type").cloned();
                let body = tokio::time::timeout(PEER_LIMIT, bounded_body(request.into_body(), MAX_INVOCATION_BYTES))
                    .await
                    .map_err(|_| io::Error::other("outgoing body deadline"))??;
                if index == 0 {
                    ensure(
                        method == hyper::Method::GET && path == "/.well-known/rap-toolset" && body.is_empty(),
                        "actual discovery route mismatch",
                    )?;
                    observed.discovery.fetch_add(1, Ordering::SeqCst);
                    return Ok::<_, io::Error>(response(manifest));
                }
                ensure(
                    method == hyper::Method::POST && path == "/invoke",
                    "actual invocation route mismatch",
                )?;
                ensure(
                    content_type.as_ref().is_some_and(|v| v == "application/json"),
                    "actual invocation media mismatch",
                )?;
                ensure(body == expected, "actual invocation canonical bytes mismatch")?;
                ensure(
                    digest(&evidence.invocation_url, &body) == evidence.operation.request_digest,
                    "actual invocation digest mismatch",
                )?;
                let inbox = ExternalInbox::new(store, group(), producer());
                ensure(
                    inbox
                        .dispatch_status(&evidence.operation.id)
                        .await
                        .map_err(|_| io::Error::other("native attempt read failed"))?
                        == DispatchState::Attempted,
                    "native attempt must be durable before invocation",
                )?;
                observed.attempted_before_post.store(true, Ordering::SeqCst);
                observed.invocations.fetch_add(1, Ordering::SeqCst);
                let wire: Value =
                    serde_json::from_slice(&body).map_err(|_| io::Error::other("actual invocation JSON invalid"))?;
                let id = wire["id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("actual invocation identity missing"))?;
                let acceptance = ExternalAcceptance {
                    producer: producer(),
                    operation: ExternalOperationId::new(id)
                        .map_err(|_| io::Error::other("actual invocation identity invalid"))?,
                    request_digest: digest(&evidence.invocation_url, &body),
                    id: ExternalAcceptanceId::new("fixture-service-acceptance").unwrap(),
                };
                *evidence.accepted.lock().unwrap() = Some(acceptance);
                Ok(response(Vec::new()))
            }
        });
        http1::Builder::new()
            .keep_alive(false)
            .max_buf_size(32 * 1024)
            .timer(TokioTimer::new())
            .header_read_timeout(PEER_LIMIT)
            .serve_connection(TokioIo::new(stream), service)
            .await
            .map_err(|error| {
                let mut source = std::error::Error::source(&error);
                let mut io_sources = Vec::new();
                for _ in 0..8 {
                    let Some(current) = source else { break };
                    if let Some(io) = current.downcast_ref::<io::Error>() {
                        io_sources.push((io.kind(), io.raw_os_error()));
                    }
                    source = current.source();
                }
                io::Error::other(format!(
                    "outgoing peer HTTP failed: connection={index} parse={} user={} canceled={} closed={} incomplete={} body_write_aborted={} shutdown={} timeout={} io_sources={io_sources:?} discovery={} invocations={} attempted_before_post={}",
                    error.is_parse(), error.is_user(), error.is_canceled(), error.is_closed(),
                    error.is_incomplete_message(), error.is_body_write_aborted(), error.is_shutdown(),
                    error.is_timeout(), connection_observed.discovery.load(Ordering::SeqCst),
                    connection_observed.invocations.load(Ordering::SeqCst),
                    connection_observed.attempted_before_post.load(Ordering::SeqCst),
                ))
            })?;
    }
    drop(listener);
    Ok(())
}

async fn serve_callback(
    start: oneshot::Receiver<()>,
    listener: TcpListener,
    tls: Arc<ServerConfig>,
    store: Arc<DurableJournalStore>,
    operation: RegisteredOperation,
    verifier: Arc<Verifier>,
    observed: Arc<Observation>,
) -> io::Result<()> {
    start
        .await
        .map_err(|_| io::Error::other("callback was not authorized after dispatch"))?;
    let (socket, _) = tokio::time::timeout(PEER_LIMIT, listener.accept())
        .await
        .map_err(|_| io::Error::other("callback accept deadline"))?
        .map_err(|_| io::Error::other("callback accept failed"))?;
    drop(listener);
    observed.callback_connections.fetch_add(1, Ordering::SeqCst);
    let fence = Fence(observed.clone());
    let stream = tokio::time::timeout(
        PEER_LIMIT,
        TlsAcceptor::from(tls).accept(FencedIo {
            inner: socket,
            fence: fence.clone(),
        }),
    )
    .await
    .map_err(|_| io::Error::other("callback TLS deadline"))?
    .map_err(|_| io::Error::other("callback TLS failed"))?;
    let host = Arc::new(RapHost::new(
        ProducerBinding::new(
            store.clone(),
            producer(),
            group(),
            ReadOnlyTool::admitted(tool()),
            verifier.clone(),
        ),
        operation.clone(),
    ));
    let adapter = Arc::new(CallbackHttp::new(host));
    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
        let route_matches = request.uri().path() == "/rap/callback" && request.uri().query().is_none();
        let request = request.map(|inner| ProbedBody {
            inner,
            verifier: verifier.clone(),
            observed: observed.clone(),
        });
        observed.adapter_calls.fetch_add(1, Ordering::SeqCst);
        let response = adapter.handle(request, Arc::new(fence.clone()));
        let store = store.clone();
        let operation = operation.clone();
        let observed = observed.clone();
        async move {
            ensure(route_matches, "callback fixture route mismatch")?;
            let response = response
                .await
                .map_err(|_| io::Error::other("outer callback adapter refused"))?;
            if response.status() == StatusCode::OK {
                let inbox = ExternalInbox::new(store.clone(), group(), producer());
                let pending = inbox
                    .pending()
                    .await
                    .map_err(|_| io::Error::other("callback pending read failed"))?;
                let journal = Journal::open(store, group())
                    .await
                    .map_err(|_| io::Error::other("callback acknowledged journal read failed"))?;
                let entry = journal
                    .state()
                    .external_operations()
                    .iter()
                    .find(|entry| entry.registration().id == operation.id)
                    .ok_or_else(|| io::Error::other("callback registration missing"))?;
                ensure(
                    pending.len() == 1
                        && pending[0].receipt.producer == producer()
                        && pending[0].receipt.operation == operation.id
                        && pending[0].receipt.delivery.as_str() == operation.id.as_str()
                        && pending[0].result.call == operation.call.id
                        && pending[0].result.tool_name == operation.call.name
                        && pending[0].result.output == TEXT
                        && pending[0].result.status == PersistedToolStatus::Success
                        && pending[0].result.images.is_empty()
                        && pending[0].result.stored_images.is_empty()
                        && entry.registration() == &operation
                        && !entry.is_applied(),
                    "wire reply preceded exact pending persistence",
                )?;
                observed
                    .acknowledged_pending_before_wire_reply
                    .store(true, Ordering::SeqCst);
            }
            Ok::<_, io::Error>(response)
        }
    });
    http1::Builder::new()
        .keep_alive(false)
        .max_buf_size(32 * 1024)
        .timer(TokioTimer::new())
        .header_read_timeout(PEER_LIMIT)
        .serve_connection(TokioIo::new(stream), service)
        .await
        .map_err(|_| io::Error::other("callback HTTP failed"))
}

async fn send_callback(
    native: NativeHttpTransport,
    url: String,
    credential: SecretBytes,
    body: Vec<u8>,
) -> io::Result<(u16, usize)> {
    let request = HttpRequest::post_json(url, body)
        .header("authorization", credential.expose_text())
        .unredirected();
    let mut response = native
        .send(request)
        .await
        .map_err(|_| io::Error::other("actual native callback request failed"))?;
    let mut bytes = 0_usize;
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.map_err(|_| io::Error::other("actual native callback body failed"))?;
        ensure(
            chunk.len() <= 32_usize.saturating_sub(bytes),
            "callback response body cap",
        )?;
        bytes += chunk.len();
    }
    Ok((response.status, bytes))
}

async fn drain(mut peer: JoinHandle<io::Result<()>>) -> (bool, io::Result<()>) {
    match tokio::time::timeout(PEER_LIMIT, &mut peer).await {
        Ok(joined) => (
            false,
            joined.unwrap_or_else(|_| Err(io::Error::other("owned peer panicked"))),
        ),
        Err(_) => {
            peer.abort();
            let joined = peer.await;
            let reaped = joined.is_err_and(|error| error.is_cancelled());
            (
                true,
                Err(io::Error::other(if reaped {
                    "owned peer drain deadline"
                } else {
                    "owned peer late completion"
                })),
            )
        }
    }
}

#[test]
fn actual_native_https_claimed_dispatch_reaches_same_durable_callback_operation() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        assert!(
            std::env::var_os(name).is_none(),
            "fixture must unset proxy variable: {name}"
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let directory = NativeDirectory::new();
        let store = directory.store();
        let (tls, root) = tls_material();
        let native = NativeHttpTransport::with_admitted_roots(
            Duration::from_secs(1), AdmittedTlsRoots::admitted(vec![root]),
        ).expect("public native explicit-root constructor");
        assert!(!native.uses_pool());
        let outgoing_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let outgoing_address = outgoing_listener.local_addr().unwrap();
        let callback_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let callback_address = callback_listener.local_addr().unwrap();
        let base_url = format!("https://127.0.0.1:{}", outgoing_address.port());
        let invocation_url = format!("{base_url}/invoke");
        let callback_url = format!("https://127.0.0.1:{}/rap/callback", callback_address.port());
        let expected = format!(
            "{{\"operation\":\"read_status\",\"arguments\":{{\"resource\":\"sample\"}},\"id\":\"native-operation\",\"call_id\":\"provider-call-original\",\"callback_url\":\"{callback_url}\",\"group_id\":\"native-rap-session\"}}"
        ).into_bytes();
        assert!(expected.len() <= MAX_INVOCATION_BYTES);
        let operation = RegisteredOperation {
            id: ExternalOperationId::new("native-operation").unwrap(),
            call: ToolCall::local(ToolCallId::new("provider-call-original").unwrap(), tool(),
                r#"{"resource":"sample"}"#.to_owned()),
            request_digest: digest(&invocation_url, &expected),
        };
        let owner = seed(store.clone(), directory.clock.clone(), &operation).await.unwrap();
        let outbound_credential = fresh_credential();
        let verifier = Arc::new(Verifier { credential: fresh_credential(), calls: AtomicUsize::new(0) });
        assert!(outbound_credential != verifier.credential, "independent fixture credentials required");
        let observed = Arc::new(Observation::default());
        let evidence = Arc::new(Evidence {
            operation: operation.clone(), base_url: base_url.clone(), invocation_url: invocation_url.clone(),
            callback_url: callback_url.clone(), accepted: Mutex::new(None), queries: AtomicUsize::new(0),
        });
        let manifest = serde_json::to_vec(&json!({
            "name":"native-status-tools", "endpoint":invocation_url,
            "tools":[{"name":"read_status", "description":"Read one status",
                "inputSchema":{"type":"object","properties":{"resource":{"type":"string"}},
                    "required":["resource"],"additionalProperties":false}}]
        })).unwrap();
        assert!(manifest.len() <= MAX_TOOLSET_BYTES);
        let callback_body = serde_json::to_vec(&json!({
            "type":"tool_result", "group_id":group().as_str(), "id":operation.id.as_str(),
            "call_id":operation.call.id.as_str(), "text":TEXT,
        })).unwrap();
        assert!(callback_body.len() <= MAX_CALLBACK_BODY_BYTES);
        let callback_body_len = callback_body.len();
        let outbound = RapOutbound::new(OutboundBinding::new(
            producer(), group(), AdmittedRapEndpoint::admitted(base_url, invocation_url),
            CallbackDestination::admitted(callback_url.clone()), ReadOnlyTool::admitted(tool()),
            SecretBytes::new(outbound_credential.expose().to_vec()),
        ), Arc::new(native.clone()), Some(evidence.clone()));
        let (release, released) = oneshot::channel();
        let (callback_start, callback_started) = oneshot::channel();
        let callback = tokio::spawn(serve_callback(
            callback_started, callback_listener, tls.clone(), store.clone(), operation.clone(),
            verifier.clone(), observed.clone(),
        ));
        let outgoing_store = store.clone();
        let outgoing_evidence = evidence.clone();
        let outgoing_observed = observed.clone();
        let callback_credential = SecretBytes::new(verifier.credential.expose().to_vec());
        let outgoing = tokio::spawn(async move {
            serve_outgoing(outgoing_listener, tls, OutgoingPeer {
                store: outgoing_store,
                evidence: outgoing_evidence,
                authorization: outbound_credential,
                expected,
                manifest,
                observed: outgoing_observed.clone(),
            }).await?;
            released.await.map_err(|_| io::Error::other("dispatch did not authorize callback"))?;
            callback_start.send(()).map_err(|_| io::Error::other("callback owner disappeared"))?;
            let result = tokio::time::timeout(CLIENT_LIMIT,
                send_callback(native, callback_url, callback_credential, callback_body)).await
                .map_err(|_| io::Error::other("native callback client deadline"))??;
            *outgoing_observed.callback_status.lock().unwrap() = Some(result);
            Ok(())
        });
        let inbox = ExternalInbox::new(store.clone(), group(), producer());
        let phase = AssertUnwindSafe(async {
            let dispatch = tokio::time::timeout(CLIENT_LIMIT, inbox.dispatch(&owner, &operation.id, &outbound)).await;
            let before_callback = if matches!(&dispatch, Ok(Ok(DispatchState::Accepted(_)))) {
                Some(inbox.pending().await)
            } else { None };
            if before_callback.as_ref().is_some_and(|pending| pending.as_ref().is_ok_and(Vec::is_empty)) {
                let _ = release.send(());
            } else {
                drop(release);
            }
            (dispatch, before_callback)
        }).catch_unwind().await;
        let outgoing_joined = drain(outgoing).await;
        let callback_joined = drain(callback).await;
        assert!(!outgoing_joined.0 && !callback_joined.0, "all owned peers must drain before product assertions");
        outgoing_joined.1.expect("outgoing peer setup/exchange failed");
        callback_joined.1.expect("callback peer setup/exchange failed");
        let (dispatch, before_callback) = phase.unwrap_or_else(|_| panic!("dispatch phase panicked after owned peer cleanup"));
        let accepted = dispatch.expect("claimed dispatch deadline").expect("claimed dispatch failed");
        let DispatchState::Accepted(acceptance) = accepted else { panic!("controlled acceptance required") };
        assert_eq!(acceptance.producer, producer());
        assert_eq!(acceptance.operation, operation.id);
        assert_eq!(acceptance.request_digest, operation.request_digest);
        assert_eq!(before_callback.unwrap().unwrap().len(), 0);
        assert_eq!(evidence.queries.load(Ordering::SeqCst), 1);
        assert_eq!(*observed.callback_status.lock().unwrap(), Some((200, 0)));
        assert!(observed.acknowledged_pending_before_wire_reply.load(Ordering::SeqCst));
        assert_eq!(observed.discovery.load(Ordering::SeqCst), 1);
        assert_eq!(observed.invocations.load(Ordering::SeqCst), 1);
        assert!(observed.attempted_before_post.load(Ordering::SeqCst));
        assert_eq!(observed.callback_connections.load(Ordering::SeqCst), 1);
        assert_eq!(observed.adapter_calls.load(Ordering::SeqCst), 1);
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 2);
        assert_eq!(observed.body_polls_before_auth.load(Ordering::SeqCst), 0);
        assert_eq!(observed.body_bytes.load(Ordering::SeqCst), callback_body_len);
        assert!(observed.fenced.load(Ordering::SeqCst));
        assert_eq!(observed.socket_reads.load(Ordering::SeqCst),
            observed.socket_reads_at_fence.load(Ordering::SeqCst));
        let pending = inbox.pending().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].receipt.producer, producer());
        assert_eq!(pending[0].receipt.operation, operation.id);
        assert_eq!(pending[0].receipt.delivery.as_str(), operation.id.as_str());
        assert_eq!(pending[0].result.call, operation.call.id);
        assert_eq!(pending[0].result.tool_name, operation.call.name);
        assert_eq!(pending[0].result.output, TEXT);
        assert_eq!(pending[0].result.status, PersistedToolStatus::Success);
        assert!(pending[0].result.images.is_empty() && pending[0].result.stored_images.is_empty());
        assert_eq!(inbox.dispatch_status(&operation.id).await.unwrap(), DispatchState::Completed);
        assert_eq!(inbox.dispatch(&owner, &operation.id, &outbound).await.unwrap(), DispatchState::Completed);
        let reopened = directory.store();
        let reopened_inbox = ExternalInbox::new(reopened.clone(), group(), producer());
        let retained = reopened_inbox.pending().await.unwrap();
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].receipt, pending[0].receipt);
        assert_eq!(retained[0].result, pending[0].result);
        let journal = Journal::open(reopened, group()).await.unwrap();
        assert_eq!(journal.state().external_operations().len(), 1);
        let entry = &journal.state().external_operations()[0];
        assert_eq!(entry.registration(), &operation);
        assert!(!entry.is_applied());
        assert!(journal.state().open_turn().is_some());
        assert_eq!(observed.invocations.load(Ordering::SeqCst), 1);
        assert_eq!(evidence.queries.load(Ordering::SeqCst), 1);
    });
}

#[path = "support/direct_environment.rs"]
mod direct_environment;

#[path = "support/restart_acceptance_tests.rs"]
mod restart_acceptance_tests;
