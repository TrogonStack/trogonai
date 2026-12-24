//! A terminal client's own request queue, answer sink, and connection to its
//! host.

use std::future::Future;
use std::num::NonZeroU64;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::{Either, select};
use futures_util::stream::FuturesUnordered;
use trogonai_harness_gateway::bounded::cancellation;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{
    CancelToken, Clock, CurrentProcess, HostLaunchError, HostLauncher, LockError, PrivateConnection, PrivateFileLock,
    PrivateListenerError, PrivateListeners, PrivateRoots, PrivateStore, Timer,
};

use crate::frame::{
    FrameHeader, HEADER_LEN, InvalidFrameHeaderError, UnreadableFrameError, UnsendableFrameError, decode_frame,
    encode_frame,
};
use crate::host::{self, Paths, PathsError};
use crate::host_policy::{
    ConnectionEvidence, LockEvidence, OUTCOME_CAPACITY, PendingRequestRefusedError, PendingRequests, QUEUE_CAPACITY,
    QueueAdmission, QueueFacts, Reconciliation, RunState, classify_queue_admission, classify_reconciliation,
};
use crate::message::{CorrelationId, HostMessage, MessagePayload};
use crate::protocol::{
    COMPATIBILITY_HELLO_REVISION, NegotiatedProtocol, Negotiation, ProtocolCapabilities, ProtocolHello,
    ProtocolIncompatibility, ProtocolRange,
};
use crate::request::ActionRequest;
use crate::ui_projection::{Projection, Row};

#[cfg(test)]
#[path = "client_request_cancel_tests.rs"]
mod request_cancel_tests;

use crate::constants::{
    AUTHORITY_RETRY_INTERVAL, CONNECT_DEADLINE, HANDSHAKE_DEADLINE, MAX_ACTIVE_REQUESTS, RESPONSE_WAIT,
};

/// The parts of the platform a client's connection to its terminal host goes
/// through.
///
/// They travel together here because [`connect_and_handshake`] and everything it calls need all
/// of them at once.
pub struct ClientHost<'host> {
    /// Where a root directory is opened from an absolute path.
    pub roots: &'host dyn PrivateRoots,
    /// Who this process is, for the endpoint path a shared host resolves to.
    pub current_process: &'host dyn CurrentProcess,
    /// Where `HOME` is read from.
    pub environment: &'host dyn Environment,
    /// Where a socket this host or another one bound is dialed.
    pub listeners: &'host dyn PrivateListeners,
    /// Whether a process an identity file names is still the one running.
    pub process_provider: &'host dyn BackgroundProcesses,
    /// Where a fresh, detached copy of this program is started.
    pub host_launcher: &'host dyn HostLauncher,
    /// What a wait for the authority lock or the host's greeting is measured
    /// against.
    pub clock: &'host dyn Clock,
    /// What the wait between lock attempts is spent on.
    pub timer: &'host dyn Timer,
    /// How a caller stops this client: a connection attempt still waiting
    /// on it, and, once a [`Runtime`] exists over this host, admission of new
    /// requests and any exchange still waiting on the host's answer.
    pub cancel: &'host CancelToken,
}

impl std::fmt::Debug for ClientHost<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientHost").finish_non_exhaustive()
    }
}

/// What became of one request a client sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompletionKind {
    /// The host answered.
    Response,
    /// The request was called off before the host answered.
    Cancelled,
    /// The connection to the host was lost.
    Disconnected,
    /// The host and this client could not agree on a protocol.
    Unavailable,
}

/// What a client learned about one exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// What became of the request.
    pub kind: CompletionKind,
    /// Which exchange this answers, when the exchange ever had one.
    pub correlation_id: Option<CorrelationId>,
    /// Why the host and this client could not agree, for [`CompletionKind::Unavailable`].
    pub incompatibility: Option<ProtocolIncompatibility>,
    /// What the host could not do that the request needed, for
    /// [`CompletionKind::Unavailable`].
    pub missing_capabilities: ProtocolCapabilities,
    /// The host's answer, for [`CompletionKind::Response`].
    pub frame: Option<HostMessage>,
}

impl Completion {
    /// Whether this exchange came back short of `capability`.
    #[must_use]
    pub const fn is_missing_capability(&self, capability: ProtocolCapabilities) -> bool {
        matches!(self.kind, CompletionKind::Unavailable) && self.missing_capabilities.holds_any(capability)
    }
}

/// A request admitted but not yet handed to a worker.
#[derive(Debug, Clone)]
struct Intent {
    correlation_id: CorrelationId,
    request: ActionRequest,
    caller_cancel: Option<CancelToken>,
}

#[async_trait::async_trait]
trait CancellationSignal: Send + Sync {
    fn is_cancelled(&self) -> bool;
    async fn wait(&self, timer: &dyn Timer);
}

#[async_trait::async_trait]
impl CancellationSignal for CancelToken {
    fn is_cancelled(&self) -> bool {
        Self::is_cancelled(self)
    }

    async fn wait(&self, timer: &dyn Timer) {
        cancellation(self, timer).await;
    }
}

struct RequestCancellation {
    local: CancelToken,
    caller: Option<CancelToken>,
}

#[async_trait::async_trait]
impl CancellationSignal for RequestCancellation {
    fn is_cancelled(&self) -> bool {
        self.local.is_cancelled() || self.caller.as_ref().is_some_and(CancelToken::is_cancelled)
    }

    async fn wait(&self, timer: &dyn Timer) {
        if let Some(caller) = self.caller.as_ref() {
            let _ = select(
                pin!(cancellation(&self.local, timer)),
                pin!(cancellation(caller, timer)),
            )
            .await;
        } else {
            cancellation(&self.local, timer).await;
        }
    }
}

/// Requests waiting for a worker to pick them up.
///
/// A worker takes from the front and a cancellation may take from the middle, and `Vec::remove`
/// is that shift already written once.
#[derive(Debug, Default)]
struct Queue {
    intents: Vec<Intent>,
}

impl Queue {
    fn admit(&mut self, intent: Intent, run: RunState) -> Result<(), AdmissionError> {
        match classify_queue_admission(QueueFacts {
            queued: self.intents.len(),
            capacity: QUEUE_CAPACITY,
            run,
        }) {
            QueueAdmission::Full => Err(AdmissionError::QueueFull),
            QueueAdmission::Stopping => Err(AdmissionError::RuntimeStopping),
            QueueAdmission::Admit => {
                self.intents.push(intent);
                Ok(())
            }
        }
    }

    fn take(&mut self) -> Option<Intent> {
        if self.intents.is_empty() {
            None
        } else {
            Some(self.intents.remove(0))
        }
    }

    fn cancel(&mut self, correlation_id: CorrelationId) -> Option<Intent> {
        let index = self
            .intents
            .iter()
            .position(|intent| intent.correlation_id == correlation_id)?;
        Some(self.intents.remove(index))
    }
}

/// Answers a worker finished but nobody has taken yet.
#[derive(Debug, Default)]
struct CompletionSink {
    completions: Vec<Completion>,
}

impl CompletionSink {
    fn push(&mut self, completion: Completion) {
        debug_assert!(completion.correlation_id.is_some());
        debug_assert!(self.completions.len() < OUTCOME_CAPACITY);
        self.completions.push(completion);
    }

    fn take(&mut self) -> Option<Completion> {
        if self.completions.is_empty() {
            None
        } else {
            Some(self.completions.remove(0))
        }
    }

    fn take_for_correlation(&mut self, correlation_id: CorrelationId) -> Option<Completion> {
        let index = self
            .completions
            .iter()
            .position(|completion| completion.correlation_id == Some(correlation_id))?;
        Some(self.completions.remove(index))
    }
}

/// Why a client could not admit a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    /// An exchange under that id is already outstanding.
    #[error("an exchange is answered once, so it is outstanding once")]
    DuplicateCorrelation,
    /// As many requests are queued as this client will hold.
    #[error("the terminal request queue is full")]
    QueueFull,
    /// This client is on its way out and is taking no more requests.
    #[error("the terminal client runtime is stopping")]
    RuntimeStopping,
    /// This host cannot reach a terminal host at all.
    #[error("this host cannot open a terminal client connection")]
    TerminalUnavailable,
    /// A worker to carry the request out could not be started.
    #[error("the terminal request worker could not be started")]
    WorkerStartFailed,
}

/// A live connection to a terminal host, greeted or not.
pub struct Connected {
    /// The connection itself.
    pub connection: Box<dyn PrivateConnection>,
    /// What this client and the host agreed on, or why they could not.
    pub negotiation: Result<NegotiatedProtocol, ProtocolIncompatibility>,
}

impl std::fmt::Debug for Connected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connected")
            .field("negotiation", &self.negotiation)
            .finish_non_exhaustive()
    }
}

/// Why the host's reply to a greeting could not be read.
#[derive(Debug, thiserror::Error)]
pub enum HandshakeReadError {
    /// The header itself did not arrive whole before the deadline.
    ///
    /// [`connect_and_handshake`] retries once specifically on this: a host
    /// that closed the connection right after accepting it, such as one
    /// mid-restart, is worth one more attempt.
    #[error(transparent)]
    Header(PrivateListenerError),
    /// The header arrived but the payload it announced did not.
    #[error(transparent)]
    Payload(PrivateListenerError),
    /// The header that did arrive was not one this build can act on.
    #[error(transparent)]
    Frame(#[from] InvalidFrameHeaderError),
    /// The bytes that arrived were not one message.
    #[error(transparent)]
    Decode(#[from] UnreadableFrameError),
}

/// Why a client could not reach a terminal host, or agree with the one it
/// reached.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// This host cannot host a terminal over a unix domain socket, or its
    /// files could not be found or trusted.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// `HOME` is not set, so there is nowhere to look for a host.
    #[error("HOME is not set")]
    HomeNotSet,
    /// The advisory lock over the host's directory could not be read.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// Dialing the socket failed outright, rather than finding nobody there.
    #[error(transparent)]
    Dial(#[from] PrivateListenerError),
    /// Nobody answered the socket before the connect deadline ran out.
    #[error("no host answered before the connect deadline elapsed")]
    ConnectTimeout,
    /// A host is already running under an identity this launch does not own.
    #[error("a host is already running under an identity this launch does not own")]
    IdentityConflict,
    /// The host that should already be reachable here could not be reached.
    #[error("the terminal host could not be reached")]
    HostUnavailable,
    /// A fresh copy of this program could not be launched.
    #[error(transparent)]
    HostLaunch(#[from] HostLaunchError),
    /// The greeting to send could not be built.
    #[error(transparent)]
    Encode(#[from] UnsendableFrameError),
    /// The greeting could not be sent.
    #[error("the greeting could not be sent: {0}")]
    HandshakeWrite(PrivateListenerError),
    /// The host's reply to the greeting could not be read.
    #[error(transparent)]
    Handshake(#[from] HandshakeReadError),
    /// The host's first message was not its own greeting.
    #[error("the host's first message was not its greeting")]
    HandshakeRequired,
}

/// A claim on starting or reaching a terminal host, made while its advisory
/// lock was held or while another holder's own connection answered instead.
enum Authority {
    /// Another launch already answered while this one waited for the lock.
    Reused(Box<dyn PrivateConnection>),
    /// This launch holds the lock and must decide what to do with it.
    Acquired(PrivateFileLock),
}

/// The next frame off `connection`, waiting up to `within` for all of it.
async fn read_handshake_frame(
    connection: &mut dyn PrivateConnection,
    clock: &dyn Clock,
    within: Duration,
) -> Result<HostMessage, HandshakeReadError> {
    let started = clock.elapsed();
    let header_bytes = connection
        .receive_exact(HEADER_LEN, within)
        .await
        .map_err(HandshakeReadError::Header)?;
    let header = FrameHeader::decode(&header_bytes)?;
    let remaining = within.saturating_sub(clock.elapsed().saturating_sub(started));
    let payload_bytes = connection
        .receive_exact(header.payload_len() as usize, remaining)
        .await
        .map_err(HandshakeReadError::Payload)?;
    let mut bytes = header_bytes;
    bytes.extend_from_slice(&payload_bytes);
    Ok(decode_frame(&bytes)?)
}

/// Whether the endpoint at `paths` is a socket somebody already bound.
async fn endpoint_exists(paths: &Paths) -> bool {
    matches!(
        paths.endpoint_dir().stat_child(&host::endpoint_leaf_name()).await,
        Ok(Some(stat)) if host::is_socket_shaped(&stat)
    )
}

/// Acquires the host's advisory lock, or the right to reuse a connection
/// another launch's holder answered with while this one waited.
///
/// The retry loop `connectOrStart` runs by hand around a busy lock in the
/// reference: a one-shot lock attempt, then a one-shot dial as a fallback,
/// bounded overall by [`CONNECT_DEADLINE`].
async fn acquire_authority(host: &ClientHost<'_>, paths: &Paths) -> Result<Authority, ConnectError> {
    let store = PrivateStore::new(Arc::clone(paths.host_dir()));
    let started = host.clock.elapsed();
    loop {
        match store
            .lock(
                &host::lock_leaf_name(),
                Duration::ZERO,
                host.clock,
                host.timer,
                host.cancel,
            )
            .await
        {
            Ok(lock) => return Ok(Authority::Acquired(lock)),
            Err(LockError::Busy) => {
                if let Ok(connection) = host.listeners.connect(&paths.endpoint_path, Duration::ZERO).await {
                    return Ok(Authority::Reused(connection));
                }
                if host.clock.elapsed().saturating_sub(started) >= CONNECT_DEADLINE {
                    return Err(ConnectError::ConnectTimeout);
                }
                host.timer.sleep(AUTHORITY_RETRY_INTERVAL).await;
            }
            Err(other) => return Err(other.into()),
        }
    }
}

/// Connects to the host already running at `paths`, or starts one and waits
/// for it to answer.
///
/// # Errors
///
/// See [`ConnectError`].
async fn connect_or_start(host: &ClientHost<'_>, paths: &Paths) -> Result<Box<dyn PrivateConnection>, ConnectError> {
    let lock = match acquire_authority(host, paths).await? {
        Authority::Reused(connection) => return Ok(connection),
        Authority::Acquired(lock) => lock,
    };

    let connection_evidence = if endpoint_exists(paths).await {
        ConnectionEvidence::Refused
    } else {
        ConnectionEvidence::EndpointMissing
    };
    let identity = host::identity_evidence(paths.host_dir().as_ref(), host.process_provider).await;
    let decision = classify_reconciliation(connection_evidence, LockEvidence::Acquired, identity);

    match decision {
        Reconciliation::RemoveStaleThenStart => {
            host::remove_stale_artifacts(paths.host_dir().as_ref(), paths.endpoint_dir().as_ref()).await;
            lock.release();
        }
        Reconciliation::StartHost => {
            lock.release();
        }
        Reconciliation::PreserveIdentityConflict => {
            lock.release();
            return Err(ConnectError::IdentityConflict);
        }
        Reconciliation::ReuseConnected | Reconciliation::WaitForAuthority | Reconciliation::Unavailable => {
            lock.release();
            return Err(ConnectError::HostUnavailable);
        }
    }

    host.host_launcher.launch(&[host::INTERNAL_MODE]).await?;
    match host.listeners.connect(&paths.endpoint_path, CONNECT_DEADLINE).await {
        Ok(connection) => Ok(connection),
        Err(PrivateListenerError::NoListener) => Err(ConnectError::ConnectTimeout),
        Err(other) => Err(other.into()),
    }
}

/// Connects to this client's terminal host, starting one if it is missing,
/// and exchanges greetings with it.
///
/// # Errors
///
/// See [`ConnectError`].
async fn connect_and_handshake_once(host: &ClientHost<'_>) -> Result<Connected, ConnectError> {
    let profile = trogonai_harness_host::selected_profile(host.environment)
        .map_err(|_| crate::host::PathsError::Host(trogonai_harness_host::HostFailureError::WrongKind))?
        .ok_or(ConnectError::HomeNotSet)?;
    let paths = Paths::open_profile(host.roots, host.current_process, &profile).await?;

    let mut connection = connect_or_start(host, &paths).await?;

    #[expect(
        clippy::expect_used,
        reason = "the client's own hello is built from constants that are always consistent"
    )]
    let hello = ProtocolHello::new(
        ProtocolRange::LOCAL,
        ProtocolCapabilities::KNOWN,
        ProtocolCapabilities::from_bits(0),
    )
    .expect("the client's own hello is always internally consistent");
    let hello_frame = encode_frame(
        COMPATIBILITY_HELLO_REVISION,
        ProtocolCapabilities::from_bits(0),
        None,
        &MessagePayload::Hello(hello),
    )?;
    connection
        .respond(&hello_frame)
        .await
        .map_err(ConnectError::HandshakeWrite)?;

    let reply = read_handshake_frame(&mut *connection, host.clock, HANDSHAKE_DEADLINE).await?;
    let MessagePayload::Hello(host_hello) = reply.payload() else {
        return Err(ConnectError::HandshakeRequired);
    };

    let negotiation = match hello.negotiate(*host_hello) {
        Negotiation::Compatible(negotiated) => Ok(negotiated),
        Negotiation::Incompatible(incompatibility) => Err(incompatibility),
    };
    Ok(Connected {
        connection,
        negotiation,
    })
}

/// Connects to this client's terminal host, retrying once if a host closed
/// the connection right after accepting it.
///
/// A host that is actually gone fails the same way on the retry, so this only changes how many
/// attempts a mid-restart window costs a caller, never whether an absent host is ever reported
/// reachable.
///
/// # Errors
///
/// See [`ConnectError`].
pub async fn connect_and_handshake(host: &ClientHost<'_>) -> Result<Connected, ConnectError> {
    match connect_and_handshake_once(host).await {
        Err(ConnectError::Handshake(HandshakeReadError::Header(_))) => connect_and_handshake_once(host).await,
        outcome => outcome,
    }
}

/// What became of something raced against cancellation.
enum CancellableOutcome<T> {
    /// The operation finished first.
    Ready(T),
    /// This request was called off before the operation finished.
    Cancelled,
    /// This client was stopping before the operation finished.
    Stopping,
}

/// Runs `operation`, giving up when `cancel` or `stop` fires first.
///
/// It stays its own function rather than a call to `run_bounded` because a live response has no
/// deadline to race, and a stopping client and a called-off request are not the same outcome
/// here the way `BoundedFailure`'s `Cancelled`/`TimedOut` are.
async fn race_cancellable<T>(
    cancel: &dyn CancellationSignal,
    stop: &CancelToken,
    timer: &dyn Timer,
    operation: impl Future<Output = T>,
) -> CancellableOutcome<T> {
    if stop.is_cancelled() {
        return CancellableOutcome::Stopping;
    }
    if cancel.is_cancelled() {
        return CancellableOutcome::Cancelled;
    }

    let cancelled = pin!(cancel.wait(timer));
    let stopping = pin!(cancellation(stop, timer));
    let control = select(cancelled, stopping);
    match select(pin!(control), pin!(operation)).await {
        Either::Left((Either::Left(_), _)) => CancellableOutcome::Cancelled,
        Either::Left((Either::Right(_), _)) => CancellableOutcome::Stopping,
        Either::Right((value, _)) => {
            if stop.is_cancelled() {
                CancellableOutcome::Stopping
            } else if cancel.is_cancelled() {
                CancellableOutcome::Cancelled
            } else {
                CancellableOutcome::Ready(value)
            }
        }
    }
}

/// Why an exchange with an already-greeted host did not produce an answer.
#[derive(Debug, thiserror::Error)]
enum ExchangeError {
    /// The request could not be written down as a frame.
    #[error(transparent)]
    Encode(#[from] UnsendableFrameError),
    /// The request could not be sent.
    #[error("the request could not be sent: {0}")]
    Write(PrivateListenerError),
    /// The host's reply began with a head this build cannot act on.
    #[error(transparent)]
    Header(#[from] InvalidFrameHeaderError),
    /// The bytes that arrived were not one message.
    #[error(transparent)]
    Decode(#[from] UnreadableFrameError),
    /// The read itself failed.
    #[error("the read failed: {0}")]
    Read(PrivateListenerError),
    /// The host's answer named a different exchange.
    #[error("the host's answer named a different exchange")]
    InvalidResponseCorrelation,
    /// The host sent something other than an answer.
    #[error("the host sent something other than an answer")]
    InvalidHostMessage,
    /// This client is on its way out.
    #[error("the terminal client is stopping")]
    RuntimeStopping,
    /// The request was called off.
    ///
    /// Handled inside [`exchange_connected`] itself, which sends a best
    /// effort cancellation frame and reports [`CompletionKind::Cancelled`];
    /// never seen outside it.
    #[error("the request was called off")]
    Cancelled,
}

async fn receive_cancellable(
    connection: &mut dyn PrivateConnection,
    cancel: &dyn CancellationSignal,
    stop: &CancelToken,
    timer: &dyn Timer,
    len: usize,
) -> CancellableOutcome<Result<Vec<u8>, PrivateListenerError>> {
    race_cancellable(cancel, stop, timer, connection.receive_exact(len, RESPONSE_WAIT)).await
}

fn resolve_read(outcome: CancellableOutcome<Result<Vec<u8>, PrivateListenerError>>) -> Result<Vec<u8>, ExchangeError> {
    match outcome {
        CancellableOutcome::Ready(Ok(bytes)) => Ok(bytes),
        CancellableOutcome::Ready(Err(error)) => Err(ExchangeError::Read(error)),
        CancellableOutcome::Cancelled => Err(ExchangeError::Cancelled),
        CancellableOutcome::Stopping => Err(ExchangeError::RuntimeStopping),
    }
}

/// The next frame off `connection`, giving up if `cancel` or `stop` fires
/// first.
async fn read_cancellable_frame(
    connection: &mut dyn PrivateConnection,
    cancel: &dyn CancellationSignal,
    stop: &CancelToken,
    timer: &dyn Timer,
) -> Result<HostMessage, ExchangeError> {
    let header_bytes = resolve_read(receive_cancellable(connection, cancel, stop, timer, HEADER_LEN).await)?;
    let header = FrameHeader::decode(&header_bytes)?;
    let payload_bytes =
        resolve_read(receive_cancellable(connection, cancel, stop, timer, header.payload_len() as usize).await)?;
    let mut bytes = header_bytes;
    bytes.extend_from_slice(&payload_bytes);
    Ok(decode_frame(&bytes)?)
}

/// One request-answer exchange over a connection that already agreed on a
/// protocol with the host.
struct ExchangeTime<'a> {
    timer: &'a dyn Timer,
    clock: &'a dyn Clock,
}

async fn read_start_response(
    connection: &mut dyn PrivateConnection,
    cancel: &dyn CancellationSignal,
    stop: &CancelToken,
    clock: &dyn Clock,
    cancel_frame: &[u8],
) -> Result<HostMessage, ExchangeError> {
    let mut bytes = Vec::new();
    let mut cancelled_at = None;
    loop {
        if (cancel.is_cancelled() || stop.is_cancelled()) && cancelled_at.is_none() {
            connection.respond(cancel_frame).await.map_err(ExchangeError::Write)?;
            cancelled_at = Some(clock.elapsed());
        }
        let remaining =
            cancelled_at.map(|started| HANDSHAKE_DEADLINE.saturating_sub(clock.elapsed().saturating_sub(started)));
        if remaining.is_some_and(|within| within.is_zero()) {
            return Err(ExchangeError::Read(PrivateListenerError::Failed(
                "Start cancellation did not settle within its startup ceiling".to_owned(),
            )));
        }
        let poll = Duration::from_millis(crate::native_session::CONTROL_POLL_MS as u64);
        match connection
            .receive(remaining.map_or(poll, |within| within.min(poll)))
            .await
            .map_err(ExchangeError::Read)?
        {
            trogonai_harness_host::Received::Bytes(chunk) => {
                if chunk.len() > (HEADER_LEN + crate::limits::MAX_HOST_FRAME_BYTES).saturating_sub(bytes.len()) {
                    return Err(ExchangeError::Read(PrivateListenerError::Failed(
                        "Start settlement exceeded the host frame limit".to_owned(),
                    )));
                }
                bytes.extend_from_slice(&chunk);
            }
            trogonai_harness_host::Received::TimedOut => continue,
            trogonai_harness_host::Received::Closed => {
                return Err(ExchangeError::Read(PrivateListenerError::Failed(
                    "the host closed before Start settlement".to_owned(),
                )));
            }
        }
        if bytes.len() >= HEADER_LEN {
            let header = FrameHeader::decode(&bytes)?;
            let frame_len = HEADER_LEN + header.payload_len() as usize;
            if bytes.len() >= frame_len {
                return Ok(decode_frame(&bytes)?);
            }
        }
    }
}

async fn exchange_connected(
    connection: &mut dyn PrivateConnection,
    cancel: &dyn CancellationSignal,
    stop: &CancelToken,
    time: ExchangeTime<'_>,
    correlation_id: CorrelationId,
    request: &ActionRequest,
    negotiated: NegotiatedProtocol,
) -> Result<Completion, ExchangeError> {
    let ExchangeTime { timer, clock } = time;
    let required = request.required_capabilities();
    let missing = required.missing_from(negotiated.capabilities);
    if missing.any() {
        return Ok(Completion {
            kind: CompletionKind::Unavailable,
            correlation_id: Some(correlation_id),
            incompatibility: None,
            missing_capabilities: missing,
            frame: None,
        });
    }

    let request_frame = encode_frame(
        negotiated.revision,
        required,
        Some(correlation_id),
        &MessagePayload::Request(Box::new(request.clone())),
    )?;
    connection.respond(&request_frame).await.map_err(ExchangeError::Write)?;

    let response = if matches!(request, ActionRequest::Start(_)) {
        let cancel_frame = encode_frame(
            negotiated.revision,
            ProtocolCapabilities::from_bits(0),
            Some(correlation_id),
            &MessagePayload::Cancel,
        )?;
        // A cancelled Start still owns its reply until the host settles its child.
        read_start_response(connection, cancel, stop, clock, &cancel_frame).await
    } else {
        read_cancellable_frame(connection, cancel, stop, timer).await
    };
    match response {
        Ok(message) => match message.payload() {
            MessagePayload::Response(_) => {
                if message.envelope().kind().correlation_id() != Some(correlation_id) {
                    return Err(ExchangeError::InvalidResponseCorrelation);
                }
                Ok(Completion {
                    kind: CompletionKind::Response,
                    correlation_id: Some(correlation_id),
                    incompatibility: None,
                    missing_capabilities: ProtocolCapabilities::default(),
                    frame: Some(message),
                })
            }
            MessagePayload::Hello(_) | MessagePayload::Request(_) | MessagePayload::Cancel => {
                Err(ExchangeError::InvalidHostMessage)
            }
        },
        Err(ExchangeError::Cancelled) => {
            let cancel_frame = encode_frame(
                negotiated.revision,
                ProtocolCapabilities::from_bits(0),
                Some(correlation_id),
                &MessagePayload::Cancel,
            )?;
            let _ = connection.respond(&cancel_frame).await;
            Ok(Completion {
                kind: CompletionKind::Cancelled,
                correlation_id: Some(correlation_id),
                incompatibility: None,
                missing_capabilities: ProtocolCapabilities::default(),
                frame: None,
            })
        }
        Err(other) => Err(other),
    }
}

fn disconnected(correlation_id: CorrelationId) -> Completion {
    Completion {
        kind: CompletionKind::Disconnected,
        correlation_id: Some(correlation_id),
        incompatibility: None,
        missing_capabilities: ProtocolCapabilities::default(),
        frame: None,
    }
}

/// One request-answer exchange with this client's terminal host, from a
/// fresh connection through to what became of it.
async fn exchange(
    host: &ClientHost<'_>,
    cancel: &dyn CancellationSignal,
    correlation_id: CorrelationId,
    request: &ActionRequest,
) -> Completion {
    if host.cancel.is_cancelled() || cancel.is_cancelled() {
        return Completion {
            kind: CompletionKind::Cancelled,
            correlation_id: Some(correlation_id),
            incompatibility: None,
            missing_capabilities: ProtocolCapabilities::default(),
            frame: None,
        };
    }

    let connected = match connect_and_handshake(host).await {
        Ok(connected) => connected,
        Err(_) => return disconnected(correlation_id),
    };
    let negotiated = match connected.negotiation {
        Ok(negotiated) => negotiated,
        Err(incompatibility) => {
            return Completion {
                kind: CompletionKind::Unavailable,
                correlation_id: Some(correlation_id),
                incompatibility: Some(incompatibility),
                missing_capabilities: ProtocolCapabilities::default(),
                frame: None,
            };
        }
    };
    let mut connection = connected.connection;
    exchange_connected(
        connection.as_mut(),
        cancel,
        host.cancel,
        ExchangeTime {
            timer: host.timer,
            clock: host.clock,
        },
        correlation_id,
        request,
        negotiated,
    )
    .await
    .unwrap_or_else(|_| disconnected(correlation_id))
}

/// One request presently running as a future, tracked so [`Runtime::cancel`]
/// can flag it.
struct ActiveRequest {
    correlation_id: CorrelationId,
    cancel: CancelToken,
}

/// One admitted request's exchange, running to completion.
type ExchangeFuture<'host> = Pin<Box<dyn Future<Output = (ActionRequest, Completion)> + Send + 'host>>;

/// A terminal client's request queue, its answer sink, and the exchanges
/// presently in flight over its connection to the host.
///
/// There are no threads here: an admitted request becomes a future in `Self::drive`'s own set,
/// and `drive` is what a caller's own select loop awaits to learn when one of them is done.
/// `drive` waits forever rather than return when there is truly nothing in flight, so it never
/// resolves needlessly inside that loop.
pub struct Runtime<'host> {
    host: &'host ClientHost<'host>,
    queue: Queue,
    completions: CompletionSink,
    live_correlations: PendingRequests,
    active: Vec<ActiveRequest>,
    futures: FuturesUnordered<ExchangeFuture<'host>>,
    next_correlation_value: u64,
    projection: Projection,
}

impl std::fmt::Debug for Runtime<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime").finish_non_exhaustive()
    }
}

impl<'host> Runtime<'host> {
    /// Constructs the default value.
    pub fn new(host: &'host ClientHost<'host>) -> Self {
        Self {
            host,
            queue: Queue::default(),
            completions: CompletionSink::default(),
            live_correlations: PendingRequests::default(),
            active: Vec::new(),
            futures: FuturesUnordered::new(),
            next_correlation_value: 1,
            projection: Projection::default(),
        }
    }

    /// Allocates the next correlation identifier.
    pub fn next_correlation_id(&mut self) -> CorrelationId {
        let value = self.next_correlation_value;
        self.next_correlation_value = self.next_correlation_value.wrapping_add(1);
        if self.next_correlation_value == 0 {
            self.next_correlation_value = 1;
        }
        // The value starts at 1 and skips 0 when it wraps.
        CorrelationId::new(NonZeroU64::new(value).unwrap_or(NonZeroU64::MIN))
    }

    fn run_state(&self) -> RunState {
        if self.host.cancel.is_cancelled() {
            RunState::Stopping
        } else {
            RunState::Running
        }
    }

    /// # Errors
    ///
    /// See [`AdmissionError`].
    pub fn admit(&mut self, correlation_id: CorrelationId, request: ActionRequest) -> Result<(), AdmissionError> {
        self.admit_cancellable(correlation_id, request, None)
    }

    /// Admits a request whose exchange also observes its caller's cancellation.
    ///
    /// Cancelling this correlation never cancels the caller or stops the client,
    /// so a separate cleanup request can still settle owned work.
    ///
    /// # Errors
    ///
    /// See [`AdmissionError`].
    pub fn admit_cancellable(
        &mut self,
        correlation_id: CorrelationId,
        request: ActionRequest,
        caller_cancel: Option<&CancelToken>,
    ) -> Result<(), AdmissionError> {
        self.live_correlations
            .add(correlation_id)
            .map_err(|error| match error {
                PendingRequestRefusedError::DuplicateCorrelation => AdmissionError::DuplicateCorrelation,
                PendingRequestRefusedError::CapacityExceeded => AdmissionError::QueueFull,
            })?;
        let run = self.run_state();
        let intent = Intent {
            correlation_id,
            request,
            caller_cancel: caller_cancel.cloned(),
        };
        if let Err(error) = self.queue.admit(intent, run) {
            self.live_correlations.cancel(correlation_id);
            return Err(error);
        }
        Ok(())
    }

    /// Cancels the request with the given correlation identifier.
    pub fn cancel(&mut self, correlation_id: CorrelationId) -> bool {
        if self.queue.cancel(correlation_id).is_some() {
            self.completions.push(Completion {
                kind: CompletionKind::Cancelled,
                correlation_id: Some(correlation_id),
                incompatibility: None,
                missing_capabilities: ProtocolCapabilities::default(),
                frame: None,
            });
            return true;
        }
        if let Some(active) = self
            .active
            .iter()
            .find(|active| active.correlation_id == correlation_id)
        {
            active.cancel.cancel();
            return true;
        }
        false
    }

    /// Takes the next completed request result.
    pub fn take_completion(&mut self) -> Option<Completion> {
        let completion = self.completions.take()?;
        self.consume(&completion);
        Some(completion)
    }

    /// Takes the completed result for one correlation identifier.
    pub fn take_completion_for(&mut self, correlation_id: CorrelationId) -> Option<Completion> {
        let completion = self.completions.take_for_correlation(correlation_id)?;
        self.consume(&completion);
        Some(completion)
    }

    fn consume(&mut self, completion: &Completion) {
        if let Some(correlation_id) = completion.correlation_id {
            self.live_correlations.complete(correlation_id);
        }
    }

    /// The current terminal rows presented to the caller.
    pub fn terminal_projection(&self) -> &[Row] {
        self.projection.rows()
    }

    fn fill_active(&mut self) {
        while self.active.len() < MAX_ACTIVE_REQUESTS {
            let Some(intent) = self.queue.take() else {
                break;
            };
            let Intent {
                correlation_id,
                request,
                caller_cancel,
            } = intent;
            let cancel = CancelToken::new();
            self.active.push(ActiveRequest {
                correlation_id,
                cancel: cancel.clone(),
            });
            let host = self.host;
            self.futures.push(Box::pin(async move {
                let cancellation = RequestCancellation {
                    local: cancel,
                    caller: caller_cancel,
                };
                let completion = exchange(host, &cancellation, correlation_id, &request).await;
                (request, completion)
            }));
        }
    }

    /// Drives every exchange presently in flight until one of them finishes,
    /// admitting as many queued requests as there is room for first.
    ///
    /// Pending with nothing in flight rather than resolving, so a caller cannot busy-loop on
    /// this waiting for `admit` to give it something to do.
    pub async fn drive(&mut self) -> Completion {
        self.fill_active();
        let (request, completion) = loop {
            if self.futures.is_empty() {
                std::future::pending::<()>().await;
            } else if let Some(resolved) = self.futures.next().await {
                break resolved;
            }
        };
        self.finish_active(request, completion.clone());
        completion
    }

    fn finish_active(&mut self, request: ActionRequest, completion: Completion) {
        if let Some(index) = self
            .active
            .iter()
            .position(|active| Some(active.correlation_id) == completion.correlation_id)
        {
            self.active.remove(index);
        }
        self.observe_projection(&request, &completion);
        self.completions.push(completion);
    }

    fn observe_projection(&mut self, request: &ActionRequest, completion: &Completion) {
        let Some(frame) = &completion.frame else {
            return;
        };
        if let MessagePayload::Response(outcome) = frame.payload() {
            self.projection.observe(request, outcome);
        }
    }
}

#[cfg(test)]
mod tests;
