//! External-consumer tests for the public callback HTTP boundary.

#![allow(clippy::expect_used, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "test support reads the variables the test runner and the developer set to locate artifacts and to opt out; there is no injected environment in a test binary"
    )
)]

use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use http_body_util::Full;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{ExternalOperationId, ProducerId, RegisteredOperation};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalProgress};
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryTarget, Settlement, WorkerAdmissionId,
    WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
};
use trogonai_harness_host::handoff::{RecoveryLimit, WorkerId};
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_host::scope_lifecycle::ScopeStatus;
use trogonai_harness_rap_host::MAX_CALLBACK_BODY_BYTES;
use trogonai_harness_rap_host::http::{CallbackHttp, CallbackHttpError, ReadFence};
use trogonai_harness_rap_host::{
    AuthenticationRejectedError, CallbackVerifier, ProducerBinding, RapHost, ReadOnlyTool,
};
use trogonai_harness_types::{ContentHash, SecretBytes, ToolCall, ToolCallId, ToolName, UnixMillis};

#[derive(Default)]
struct NoAccessStore(AtomicUsize);

impl NoAccessStore {
    fn touched(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl JournalStore for NoAccessStore {
    async fn load(&self, _: &JournalId, _: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
    async fn append(&self, _: &JournalId, _: JournalCursor, _: &[u8]) -> Result<JournalCursor, JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
    async fn checkpoint(&self, _: &JournalId, _: JournalCursor, _: &[u8]) -> Result<(), JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
    async fn put_blob(&self, _: &JournalId, _: &ContentHash, _: &[u8]) -> Result<(), JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
    async fn get_blob(&self, _: &JournalId, _: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
    async fn put_blob_at_epoch(
        &self,
        _: &JournalId,
        _: JournalEpoch,
        _: &ContentHash,
        _: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
    async fn get_blob_at_epoch(
        &self,
        _: &JournalId,
        _: JournalEpoch,
        _: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
}

#[async_trait]
impl HandoffStore for NoAccessStore {
    async fn scope_status(&self, _: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn prepare_worker_admission(
        &self,
        _: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn admit_worker_admission(&self, _: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn worker_admission(
        &self,
        _: &JournalId,
        _: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn claim(&self, _: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn claim_terminal(&self, _: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn start(&self, _: &WorkerClaim) -> Result<(), HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    fn check(&self, _: &WorkerClaim) -> Result<(), HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    fn check_journal(&self, _: &WorkerClaim) -> Result<(), HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn confirm_claim(&self, _: &WorkerClaim, _: ClaimAccess) -> Result<(), HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn load_claimed(&self, _: &WorkerClaim, _: ClaimAccess, _: LoadBounds) -> Result<JournalLoad, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn revoked(&self, _: &WorkerClaim) {
        self.touched();
    }
    async fn recovery_target(&self, _: &WorkerClaim, _: RecoveryTarget) -> Result<RecoveryTarget, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn bound_recovery_target(&self, _: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn settle(&self, _: &WorkerClaim, _: Settlement) -> Result<(), HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn settlement(&self, _: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.touched();
        Err(HandoffError::Unsupported)
    }
    async fn append_claimed(
        &self,
        _: &WorkerClaim,
        _: JournalCursor,
        _: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
    async fn checkpoint_claimed(&self, _: &WorkerClaim, _: JournalCursor, _: &[u8]) -> Result<(), JournalStoreError> {
        self.touched();
        Err(JournalStoreError::Unavailable)
    }
}

struct Verifier {
    producer: ProducerId,
    credential: SecretBytes,
    calls: AtomicUsize,
}

impl CallbackVerifier for Verifier {
    fn verify(
        &self,
        producer: &ProducerId,
        authorization: Option<&SecretBytes>,
    ) -> Result<(), AuthenticationRejectedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if producer == &self.producer && authorization == Some(&self.credential) {
            Ok(())
        } else {
            Err(AuthenticationRejectedError)
        }
    }
}

fn fresh_credential() -> SecretBytes {
    let mut entropy = [0_u8; 32];
    getrandom::fill(&mut entropy).expect("test entropy");
    let mut bytes = b"Bearer ".to_vec();
    for byte in &mut entropy {
        bytes.push(b'A' + (*byte & 15));
        bytes.push(b'A' + (*byte >> 4));
        *byte = 0;
    }
    SecretBytes::new(bytes)
}

#[derive(Default)]
struct Counters {
    body_polls: AtomicUsize,
    body_polls_before_auth: AtomicUsize,
    socket_read_polls: AtomicUsize,
    blocked_read_polls: AtomicUsize,
    adapter_calls: AtomicUsize,
    fenced: AtomicBool,
    reads_at_close: AtomicUsize,
    body_bytes: AtomicUsize,
    accepted_connections: AtomicUsize,
}

#[derive(Clone)]
struct ReadControl(Arc<AtomicBool>, Arc<Counters>);

impl ReadFence for ReadControl {
    fn close(&self) {
        if !self.0.swap(true, Ordering::SeqCst) {
            self.1
                .reads_at_close
                .store(self.1.socket_read_polls.load(Ordering::SeqCst), Ordering::SeqCst);
            self.1.fenced.store(true, Ordering::SeqCst);
        }
    }
}

struct GatedIo<I> {
    inner: I,
    control: ReadControl,
    counters: Arc<Counters>,
}

impl<I: AsyncRead + Unpin> AsyncRead for GatedIo<I> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.control.0.load(Ordering::SeqCst) {
            self.counters.blocked_read_polls.fetch_add(1, Ordering::SeqCst);
            return Poll::Ready(Ok(()));
        }
        self.counters.socket_read_polls.fetch_add(1, Ordering::SeqCst);
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for GatedIo<I> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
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
    counters: Arc<Counters>,
}

impl<B: Body<Data = Bytes> + Unpin> Body for ProbedBody<B> {
    type Data = Bytes;
    type Error = B::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.counters.body_polls.fetch_add(1, Ordering::SeqCst);
        if self.verifier.calls.load(Ordering::SeqCst) == 0 {
            self.counters.body_polls_before_auth.fetch_add(1, Ordering::SeqCst);
        }
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let Some(data) = frame.data_ref()
        {
            self.counters.body_bytes.fetch_add(data.len(), Ordering::SeqCst);
        }
        polled
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

fn tls_material() -> (Arc<ServerConfig>, Arc<ClientConfig>) {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA parameters");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::CrlSign,
    ];
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().expect("CA key")).expect("test-owned CA");
    let leaf_params =
        CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()]).expect("server SANs");
    let leaf_key = KeyPair::generate().expect("server key");
    let leaf = leaf_params
        .signed_by(&leaf_key, &ca)
        .expect("signed server certificate");
    let private = SecretBytes::new(leaf_key.serialize_der());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("TLS protocols")
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivatePkcs8KeyDer::from(private.expose().to_vec()).into(),
        )
        .expect("test server TLS configuration");
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).expect("admitted test root");
    let client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS protocols")
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(server), Arc::new(client))
}

#[derive(Clone, Copy)]
enum BodyCase {
    Withheld,
    Exact,
    Overflow,
}

struct Exchange {
    public_result: Result<StatusCode, CallbackHttpError>,
    wire_status: io::Result<u16>,
    counters: Arc<Counters>,
}

fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("status-operation").unwrap(),
        call: ToolCall::local(
            ToolCallId::new("provider-call-original").unwrap(),
            ToolName::new("read_status").unwrap(),
            "{}".to_owned(),
        ),
        request_digest: ContentHash::of(b"test-owned read-only request"),
    }
}

fn producer() -> ProducerId {
    ProducerId::new("configured-status-service").unwrap()
}
fn journal_id() -> JournalId {
    JournalId::new("rap-session").unwrap()
}

fn host(store: Arc<dyn HandoffStore>, verifier: Arc<Verifier>) -> Arc<RapHost> {
    Arc::new(RapHost::new(
        ProducerBinding::new(
            store,
            producer(),
            journal_id(),
            ReadOnlyTool::admitted(operation().call.name),
            verifier,
        ),
        operation(),
    ))
}

fn verifier() -> Arc<Verifier> {
    Arc::new(Verifier {
        producer: producer(),
        credential: fresh_credential(),
        calls: AtomicUsize::new(0),
    })
}

async fn seeded() -> Arc<MemoryJournalStore> {
    let store = Arc::new(MemoryJournalStore::default());
    let mut journal = Journal::open(store.clone(), journal_id()).await.unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
    ))
    .unwrap();
    let checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
        &fixture["plain"]["events"][0]["data"],
    )
    .unwrap();
    journal
        .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
            checkpoint,
            placed: Vec::new(),
            model: None,
            turn_id: None,
        })))
        .await
        .unwrap();
    journal
        .append(JournalEvent::ToolIntent(vec![operation().call]))
        .await
        .unwrap();
    let owner = store
        .claim(ClaimRequest {
            journal_id: journal_id(),
            worker: WorkerId::new("registering-worker").unwrap(),
            predecessor: None,
            deadline: UnixMillis::new(1000),
            recovery_limit: RecoveryLimit::new(4).unwrap(),
        })
        .await
        .unwrap();
    ExternalInbox::new(store.clone(), journal_id(), producer())
        .register(&owner, operation())
        .await
        .unwrap();
    store
}

fn exact_body() -> Vec<u8> {
    let mut body = serde_json::to_vec(&serde_json::json!({
        "type": "tool_result", "group_id": journal_id().as_str(), "id": operation().id.as_str(),
        "call_id": operation().call.id.as_str(), "text": "sample is ready",
    }))
    .unwrap();
    body.resize(MAX_CALLBACK_BODY_BYTES, b' ');
    body
}

async fn wire_request(
    address: std::net::SocketAddr,
    client_tls: Arc<ClientConfig>,
    authorization: Option<SecretBytes>,
    case: BodyCase,
) -> io::Result<u16> {
    let socket = TcpStream::connect(address).await?;
    let name =
        ServerName::try_from("localhost".to_owned()).map_err(|_| io::Error::other("invalid fixture server name"))?;
    let mut tls = TlsConnector::from(client_tls).connect(name, socket).await?;
    tls.write_all(
        b"POST /rap/callback HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nConnection: close\r\n",
    )
    .await?;
    if let Some(authorization) = authorization {
        tls.write_all(b"Authorization: ").await?;
        tls.write_all(authorization.expose()).await?;
        tls.write_all(b"\r\n").await?;
    }
    match case {
        BodyCase::Withheld => tls.write_all(b"Content-Length: 4\r\n\r\n").await?,
        BodyCase::Exact => {
            let header = format!("Content-Length: {}\r\n\r\n", MAX_CALLBACK_BODY_BYTES);
            tls.write_all(header.as_bytes()).await?;
            tls.write_all(&exact_body()).await?;
        }
        BodyCase::Overflow => {
            tls.write_all(b"Transfer-Encoding: chunked\r\n\r\n").await?;
            let chunk = format!("{:x}\r\n", MAX_CALLBACK_BODY_BYTES + 2);
            tls.write_all(chunk.as_bytes()).await?;
            let mut prefix = exact_body();
            prefix.push(b' ');
            tls.write_all(&prefix).await?;
            // Withhold one data byte and the chunk terminator. Refusal must not wait.
        }
    }
    tls.flush().await?;
    let mut bytes = [0_u8; 8192];
    let mut used = 0;
    loop {
        if used == bytes.len() {
            return Err(io::Error::other("response head limit"));
        }
        let count = tls.read(&mut bytes[used..]).await?;
        if count == 0 {
            return Err(io::Error::other("response head missing"));
        }
        used += count;
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut response = httparse::Response::new(&mut headers);
        if response
            .parse(&bytes[..used])
            .map_err(|_| io::Error::other("invalid response head"))?
            .is_complete()
        {
            return response.code.ok_or_else(|| io::Error::other("response status missing"));
        }
    }
}

async fn exchange(host: Arc<RapHost>, verifier: Arc<Verifier>, case: BodyCase, authenticated: bool) -> Exchange {
    let counters = Arc::new(Counters::default());
    let (server_tls, client_tls) = tls_material();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let public_result = Arc::new(Mutex::new(None));
    let outcome = public_result.clone();
    let server_counters = counters.clone();
    let server_verifier = verifier.clone();
    let authorization = authenticated.then(|| SecretBytes::new(verifier.credential.expose().to_vec()));
    let adapter = Arc::new(CallbackHttp::new(host));
    let mut server = tokio::spawn(async move {
        let (socket, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .map_err(|_| io::Error::other("accept deadline"))??;
        drop(listener);
        server_counters.accepted_connections.fetch_add(1, Ordering::SeqCst);
        let control = ReadControl(Arc::new(AtomicBool::new(false)), server_counters.clone());
        let socket = GatedIo {
            inner: socket,
            control: control.clone(),
            counters: server_counters.clone(),
        };
        let tls = tokio::time::timeout(Duration::from_secs(2), TlsAcceptor::from(server_tls).accept(socket))
            .await
            .map_err(|_| io::Error::other("handshake deadline"))??;
        let service = service_fn(move |request: Request<hyper::body::Incoming>| {
            let request = request.map(|inner| ProbedBody {
                inner,
                verifier: server_verifier.clone(),
                counters: server_counters.clone(),
            });
            server_counters.adapter_calls.fetch_add(1, Ordering::SeqCst);
            let response = adapter.handle(request, Arc::new(control.clone()));
            let outcome = outcome.clone();
            async move {
                let response = match response.await {
                    Ok(response) => {
                        *outcome.lock().unwrap() = Some(Ok(response.status()));
                        response
                    }
                    Err(error) => {
                        *outcome.lock().unwrap() = Some(Err(error));
                        // Fixture teardown sentinel. It is not the feature assertion.
                        Response::builder()
                            .status(StatusCode::SERVICE_UNAVAILABLE)
                            .header("connection", "close")
                            .body(Full::new(Bytes::new()))
                            .unwrap()
                    }
                };
                Ok::<_, Infallible>(response)
            }
        });
        http1::Builder::new()
            .keep_alive(false)
            .max_buf_size(32 * 1024)
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(2))
            .serve_connection(TokioIo::new(tls), service)
            .await
            .map_err(|_| io::Error::other("HTTP connection failed"))
    });
    let wire_status = match tokio::time::timeout(
        Duration::from_secs(3),
        wire_request(address, client_tls, authorization, case),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(io::Error::other("exchange deadline")),
    };
    let joined = tokio::time::timeout(Duration::from_secs(2), &mut server).await;
    let forced_cleanup = joined.is_err();
    if forced_cleanup {
        server.abort();
        let _ = server.await;
    }
    assert!(
        !forced_cleanup,
        "owned connection did not drain before semantic assertion"
    );
    joined
        .unwrap()
        .expect("connection task panicked")
        .expect("connection setup/drain failed");
    assert!(
        wire_status.is_ok(),
        "fixture client must parse an HTTP response before the product assertion"
    );
    let public_result = public_result
        .lock()
        .unwrap()
        .take()
        .expect("public adapter was not reached");
    Exchange {
        public_result,
        wire_status,
        counters,
    }
}

fn require_direct_fixture_environment() {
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
            "fixture child must remove proxy variable by name: {name}"
        );
    }
}

fn runtime() -> tokio::runtime::Runtime {
    require_direct_fixture_environment();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn missing_credentials_are_verified_before_withheld_body_or_storage() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let verifier = verifier();
        let result = exchange(
            host(store.clone(), verifier.clone()),
            verifier.clone(),
            BodyCase::Withheld,
            false,
        )
        .await;
        assert_eq!(result.counters.accepted_connections.load(Ordering::SeqCst), 1);
        assert_eq!(result.counters.adapter_calls.load(Ordering::SeqCst), 1);
        assert_eq!(result.counters.body_polls.load(Ordering::SeqCst), 0);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert!(result.counters.fenced.load(Ordering::SeqCst));
        assert_eq!(
            result.counters.socket_read_polls.load(Ordering::SeqCst),
            result.counters.reads_at_close.load(Ordering::SeqCst)
        );
        // Intended first RED is the exported product seam's typed NotImplemented.
        assert_eq!(result.public_result, Ok(StatusCode::UNAUTHORIZED));
        assert_eq!(result.wire_status.expect("actual HTTP refusal"), 401);
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 1);
        assert_eq!(result.counters.body_polls_before_auth.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn exact_capped_stream_reaches_real_durable_registered_operation() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = seeded().await;
        let verifier = verifier();
        let result = exchange(
            host(store.clone(), verifier.clone()),
            verifier.clone(),
            BodyCase::Exact,
            true,
        )
        .await;
        assert_eq!(result.public_result, Ok(StatusCode::OK));
        assert_eq!(result.wire_status.expect("actual bounded HTTP acceptance"), 200);
        assert_eq!(
            result.counters.body_bytes.load(Ordering::SeqCst),
            MAX_CALLBACK_BODY_BYTES
        );
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 2);
        assert_eq!(result.counters.body_polls_before_auth.load(Ordering::SeqCst), 0);
        let pending = ExternalInbox::new(store.clone(), journal_id(), producer())
            .pending()
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].receipt.operation, operation().id);
        assert_eq!(pending[0].result.call, operation().call.id);
        assert_eq!(pending[0].result.tool_name, operation().call.name);
        assert_eq!(pending[0].result.output, "sample is ready");
        let journal = Journal::open(store, journal_id()).await.unwrap();
        assert_eq!(journal.state().external_operations().len(), 1);
        assert!(journal.state().open_turn().is_some());
        assert!(!journal.state().external_operations()[0].is_applied());
    });
}

#[test]
fn chunked_overflow_refuses_without_waiting_for_withheld_data_or_terminator() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    runtime().block_on(async {
        let store = Arc::new(NoAccessStore::default());
        let verifier = verifier();
        let result = exchange(
            host(store.clone(), verifier.clone()),
            verifier.clone(),
            BodyCase::Overflow,
            true,
        )
        .await;
        assert_eq!(result.public_result, Ok(StatusCode::PAYLOAD_TOO_LARGE));
        assert_eq!(result.wire_status.expect("actual early overflow refusal"), 413);
        assert!(result.counters.body_bytes.load(Ordering::SeqCst) > MAX_CALLBACK_BODY_BYTES);
        assert!(result.counters.fenced.load(Ordering::SeqCst));
        assert_eq!(
            result.counters.socket_read_polls.load(Ordering::SeqCst),
            result.counters.reads_at_close.load(Ordering::SeqCst)
        );
        assert_eq!(verifier.calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);
        assert_eq!(result.counters.body_polls_before_auth.load(Ordering::SeqCst), 0);
    });
}

#[path = "support/direct_environment.rs"]
mod direct_environment;

#[path = "support/additional_outer_controls_tests.rs"]
mod additional_outer_controls_tests;
