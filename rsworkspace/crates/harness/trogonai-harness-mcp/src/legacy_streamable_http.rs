//! The Streamable HTTP transport as the three 2025 protocol revisions speak it.
//!
//! The modern transport in [`crate::streamable_http`] talks to servers that
//! answer one request with one response. The revisions here may instead hold a
//! stream open, hand back an event that resumes a stream the runtime already lost, ask
//! The runtime a question of their own, or carry a session that the server can retire
//! from under the client. Everything those revisions share with the modern
//! transport is taken from next door rather than written twice: the endpoint
//! and header rules, the media type, the shape of a final response, and the way
//! a JSON number becomes a progress figure.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::StreamExt;
use serde_json::Value;
use trogonai_harness_host::{HttpError, HttpRequest, Method, ResponseBody};

use crate::auth_challenge::collect_authenticate_header;
use crate::contract::{HttpHeader, NotificationSink, PrecommitGuard, Progress, ProgressSink, TransportPrecommit};
pub use crate::contract::{ResponseObserver, ServerRequestSink};
use crate::endpoint::{EndpointError, HeaderError, validate_endpoint, validate_header_value, validate_static_headers};
use crate::legacy_sse::{self, SseError};
use crate::operation_control::{CancellationSources, DeadlineGate};
use crate::stdio::elapsed_millis;
use crate::streamable_http::{
    MediaType, PostSeams, ResponseError, ResponseLimits, json_number_as_f64, parse_media_type, validate_final_response,
};

mod constants;
use constants::{CANCELLATION_TIMEOUT_MS, TRACE_SCOPE};
pub use constants::{CLOSE_TIMEOUT_MS, MAX_SSE_EVENTS, PREFERRED_VERSION, SUPPORTED_VERSIONS};

/// A protocol revision that speaks this transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// `2025-11-25`.
    V20251125,
    /// `2025-06-18`.
    V20250618,
    /// `2025-03-26`.
    V20250326,
    /// `2024-11-05`.
    ///
    /// The revision predates this transport, so the runtime never opens with it.
    /// Server libraries in wide use settle on it here anyway, and a reconnect
    /// asks again for whatever the server settled on.
    V20241105,
}

impl Version {
    /// The revision as it goes over the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V20251125 => "2025-11-25",
            Self::V20250618 => "2025-06-18",
            Self::V20250326 => "2025-03-26",
            Self::V20241105 => "2024-11-05",
        }
    }

    /// Whether the revision expects `MCP-Protocol-Version` on every request.
    ///
    /// The two oldest revisions predate the header, and a server speaking one
    /// may refuse a request that carries it.
    #[must_use]
    pub const fn sends_protocol_header(self) -> bool {
        !matches!(self, Self::V20250326 | Self::V20241105)
    }

    /// Whether the revision lets a stream close and be picked up again with
    /// nothing but a priming event to go on.
    #[must_use]
    pub const fn allows_polling_close(self) -> bool {
        matches!(self, Self::V20251125)
    }
}

fn parse_version(value: &str) -> Option<Version> {
    SUPPORTED_VERSIONS.into_iter().find(|version| version.as_str() == value)
}

/// What can go wrong between asking a legacy server something and believing its
/// answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LegacyError {
    /// The URL is not somewhere the runtime will talk to a server.
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
    /// A configured header is not one the runtime will send.
    #[error(transparent)]
    Header(#[from] HeaderError),
    /// The event stream broke its own rules.
    #[error(transparent)]
    Sse(#[from] SseError),
    /// The host could not carry the request.
    #[error(transparent)]
    Transport(#[from] HttpError),
    /// A byte budget of zero leaves no room for any answer at all.
    #[error("a response limit of zero admits no answer")]
    InvalidResponseLimit,
    /// The session id is not one that can be sent as a header.
    #[error("the session id is not one that can be sent")]
    InvalidMcpSessionId,
    /// Whoever asked for this gave up on it.
    #[error("the operation was cancelled")]
    Cancelled,
    /// The deadline passed before the server answered.
    #[error("the request ran past its deadline")]
    McpRequestTimedOut,
    /// The client has been retired and takes no further requests.
    #[error("the connection is closed")]
    McpConnectionClosed,
    /// The server will not answer until the runtime authenticates, and said how.
    #[error("the server requires authentication")]
    McpAuthenticationRequired {
        /// The `WWW-Authenticate` challenge, when the server sent one.
        challenge: Option<String>,
    },
    /// The server no longer knows the session this client was using.
    #[error("the server retired the session")]
    McpSessionExpired,
    /// The server does not hold a stream open for notifications.
    #[error("the server does not take a notification listener")]
    McpNotificationListenerUnsupported,
    /// The body does not parse as JSON.
    #[error("the response is not JSON")]
    McpInvalidJson,
    /// The body parses, but is not a result object.
    #[error("the response carries no usable result")]
    McpInvalidResult,
    /// The initialize response carries no `result` at all.
    #[error("the response carries no result")]
    McpNoResult,
    /// The server settled on a revision the runtime does not speak.
    #[error("the server chose a protocol revision trogonai does not speak")]
    McpUnsupportedProtocolVersion,
    /// A response was asked for without saying which request it answers.
    #[error("the operation carries no request id")]
    MissingRequestId,
    /// A notification listener was started with nowhere to put what arrives.
    #[error("the listener has no notification sink")]
    MissingNotificationSink,
    /// A stream was read without knowing which revision it speaks.
    #[error("the stream carries no protocol revision")]
    MissingLegacyVersion,
    /// The server did not say what its body is.
    #[error("the response carries no content type")]
    MissingContentType,
    /// The stream ended without answering the request.
    #[error("the stream ended before answering")]
    MissingFinalResponse,
    /// The server answered in something other than JSON or an event stream.
    #[error("the response is in an unsupported content type")]
    UnsupportedContentType,
    /// The server compressed a body the runtime asked it not to compress.
    #[error("the response is in an unsupported content encoding")]
    UnsupportedContentEncoding,
    /// The transport was asked for a verb it does not speak.
    #[error("the transport does not speak that HTTP method")]
    UnsupportedHttpMethod,
    /// The server answered with a status this transport makes nothing of.
    #[error("the server answered with an unexpected status")]
    UnexpectedHttpStatus,
    /// The server pointed somewhere else, which the runtime will not follow.
    #[error("the server answered with a redirect")]
    RedirectNotAllowed,
    /// The body went past its byte budget.
    #[error("the response is larger than the caller allowed")]
    ResponseTooLarge,
    /// One event on the stream is not a JSON-RPC frame.
    #[error("the event is not a JSON-RPC frame")]
    InvalidSseEvent,
    /// The answer names a request other than the one that was asked.
    #[error("the response answers a different request")]
    MismatchedResponseId,
    /// The server asked the runtime a question with nowhere to send the answer.
    #[error("the server asked a question this caller cannot answer")]
    UnsupportedServerRequest,
    /// The precommit guard would not let the request bytes go out.
    #[error("the request was not authorized to be sent: {0}")]
    PrecommitRefused(String),
    /// The observer refused the response on its way past.
    #[error("the response was refused by its observer: {0}")]
    ObserverRefused(String),
    /// The server request sink could not take the frame.
    #[error("the server request could not be handled: {0}")]
    ServerRequestRefused(String),
}

impl From<ResponseError> for LegacyError {
    fn from(error: ResponseError) -> Self {
        match error {
            ResponseError::InvalidJsonResponse => Self::McpInvalidJson,
            ResponseError::MismatchedResponseId => Self::MismatchedResponseId,
        }
    }
}

/// Observes a response without naming what observing can fail with.
///
/// [`ResponseObserver`] carries the failure as a type, which keeps it from
/// being object safe. Every observer is one of these, carrying the refusal as
/// the message it reads as.
pub trait ResponseWatcher {
    /// Looks at one response on its way past.
    ///
    /// # Errors
    ///
    /// Returns what the observer said when it refused the response.
    fn watch(&self, response: &Value) -> Result<(), String>;
}

impl<O> ResponseWatcher for O
where
    O: ResponseObserver,
    O::Error: std::fmt::Display,
{
    fn watch(&self, response: &Value) -> Result<(), String> {
        self.observe(response).map_err(|refusal| refusal.to_string())
    }
}

/// Answers a server's question without naming what answering can fail with.
#[async_trait::async_trait(?Send)]
pub trait ServerRequestRouter {
    /// Readies whatever the frame will need, still on the reader.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when it could not take the frame.
    fn ready(&self, frame: &str) -> Result<(), String>;

    /// Handles one frame and works out the answer to put back on the wire.
    ///
    /// What comes back is the frame to send, when the router made one. Only
    /// the caller holds the connection the question arrived over, so sending
    /// is left to it.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when it could not answer.
    async fn route(&self, frame: &str) -> Result<Option<String>, String>;

    /// Handles a request until its server withdraws that exact request.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when it could not answer.
    async fn route_cancellable(&self, frame: &str, cancelled: &AtomicBool) -> Result<Option<String>, String> {
        let mut answer = Box::pin(self.route(frame));
        futures_util::future::poll_fn(|cx| {
            if cancelled.load(Ordering::Acquire) {
                std::task::Poll::Ready(Ok(None))
            } else {
                answer.as_mut().poll(cx)
            }
        })
        .await
    }
}

pub(crate) struct ServerRequestWait<'call> {
    request_id: Value,
    cancelled: std::rc::Rc<AtomicBool>,
    pub(crate) answer: std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<String>, String>> + 'call>>,
}

impl<'call> ServerRequestWait<'call> {
    pub(crate) fn new(router: &'call dyn ServerRequestRouter, frame: String) -> Result<Self, String> {
        router.ready(&frame)?;
        let request_id = trogonai_harness_jsonrpc::request_id_of(&frame);
        let cancelled = std::rc::Rc::new(AtomicBool::new(false));
        let flag = std::rc::Rc::clone(&cancelled);
        Ok(Self {
            request_id,
            cancelled,
            answer: Box::pin(async move { router.route_cancellable(&frame, &flag).await }),
        })
    }

    pub(crate) fn cancel_from(&self, frame: &str) -> bool {
        let Ok(parsed) = serde_json::from_str::<Value>(frame) else {
            return false;
        };
        let matches = parsed.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && parsed.get("id").is_none()
            && parsed.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
            && parsed.get("params").and_then(|params| params.get("requestId")) == Some(&self.request_id);
        if matches {
            self.cancelled.store(true, Ordering::Release);
        }
        matches
    }

    pub(crate) fn was_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[async_trait::async_trait(?Send)]
impl<S> ServerRequestRouter for S
where
    S: ServerRequestSink,
    S::Error: std::fmt::Display,
{
    fn ready(&self, frame: &str) -> Result<(), String> {
        self.prepare(frame).map_err(|refusal| refusal.to_string())
    }

    async fn route(&self, frame: &str) -> Result<Option<String>, String> {
        self.dispatch(frame)
            .map(|()| None)
            .map_err(|refusal| refusal.to_string())
    }
}

/// Holds the right to publish request bytes without naming what refusing looks
/// like.
#[async_trait::async_trait(?Send)]
pub trait PrecommitHandle {
    /// Takes the right to publish.
    ///
    /// # Errors
    ///
    /// Returns what the guard said when it declined.
    async fn acquire_now(&mut self) -> Result<(), String>;

    /// Gives the right to publish back.
    fn release_now(&mut self);
}

#[async_trait::async_trait(?Send)]
impl<G> PrecommitHandle for TransportPrecommit<G>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    async fn acquire_now(&mut self) -> Result<(), String> {
        self.acquire().await.map_err(|refusal| refusal.to_string())
    }

    fn release_now(&mut self) {
        self.release();
    }
}

/// Releases the right to publish however the request ends.
struct PrecommitHold<'call> {
    precommit: Option<&'call mut dyn PrecommitHandle>,
}

impl PrecommitHold<'_> {
    async fn acquire(&mut self) -> Result<(), LegacyError> {
        let Some(precommit) = self.precommit.as_deref_mut() else {
            return Ok(());
        };
        precommit.acquire_now().await.map_err(LegacyError::PrecommitRefused)
    }

    fn release(&mut self) {
        if let Some(precommit) = self.precommit.as_deref_mut() {
            precommit.release_now();
        }
    }
}

impl Drop for PrecommitHold<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

/// When one operation must be given up on, and who may say so.
///
/// A paused operation is one whose deadline is being moved while it waits, so
/// the gate rather than the timestamp is the deadline whenever there is one.
#[derive(Clone, Copy, Debug)]
pub struct Control<'call> {
    /// The elapsed-clock millisecond at which the operation is abandoned.
    pub deadline_ms: i64,
    /// The deadline that is being moved, when the operation can be paused.
    pub deadline_gate: Option<&'call DeadlineGate>,
    /// The flags that say the operation has been given up on.
    pub cancellation: CancellationSources<'call>,
}

impl Control<'_> {
    /// A control that only ever runs out of time.
    #[must_use]
    pub const fn until(deadline_ms: i64) -> Self {
        Self {
            deadline_ms,
            deadline_gate: None,
            cancellation: CancellationSources {
                caller: None,
                runtime: None,
            },
        }
    }

    /// The moment the operation is abandoned, as it stands right now.
    #[must_use]
    pub fn current_deadline_ms(&self) -> i64 {
        self.deadline_gate
            .map_or(self.deadline_ms, DeadlineGate::current_deadline_ms)
    }

    /// Whether that moment has passed.
    #[must_use]
    pub fn expired(&self, now_ms: i64) -> bool {
        self.deadline_gate
            .map_or(now_ms >= self.deadline_ms, |gate| gate.expired(now_ms))
    }

    /// Whether the operation may still go on.
    ///
    /// # Errors
    ///
    /// Reports being given up on before reporting having run out of time: an
    /// operation nobody is waiting for is cancelled whatever the clock says.
    pub fn check(&self, now_ms: i64) -> Result<(), LegacyError> {
        if self.cancellation.cancelled() {
            return Err(LegacyError::Cancelled);
        }
        if self.expired(now_ms) {
            return Err(LegacyError::McpRequestTimedOut);
        }
        Ok(())
    }
}

/// Everywhere one operation reports what it saw along the way.
#[derive(Clone, Copy, Default)]
pub struct RequestSinks<'call> {
    /// Receives progress reports naming this request.
    pub progress: Option<&'call dyn ProgressSink>,
    /// Receives notifications that arrive while this request is open.
    pub notifications: Option<&'call dyn NotificationSink>,
    /// Sees the final response before whoever asked for it does.
    pub response_observer: Option<&'call dyn ResponseWatcher>,
    /// Answers questions the server asks back.
    pub server_requests: Option<&'call dyn ServerRequestRouter>,
}

impl std::fmt::Debug for RequestSinks<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RequestSinks").finish_non_exhaustive()
    }
}

/// A client that has finished its handshake, and what the server said doing it.
#[derive(Debug)]
pub struct Initialized {
    /// The client, ready to carry requests.
    pub client: Client,
    /// The body of the initialize response.
    pub response_body: String,
}

/// What one handshake needs to know.
#[derive(Clone, Copy, Debug)]
pub struct InitializeOptions<'call> {
    /// Where the server listens.
    pub url: &'call str,
    /// Headers every request to this server carries.
    pub static_headers: &'call [HttpHeader],
    /// The initialize request.
    pub request_body: &'call str,
    /// The id the initialize request names itself by.
    pub request_id: i64,
    /// How much of an answer the runtime will read.
    pub limits: ResponseLimits,
    /// When to give up.
    pub control: Control<'call>,
}

/// What one request to an initialized client needs to know.
pub struct RequestOptions<'call> {
    /// The id the request names itself by.
    pub request_id: i64,
    /// The request.
    pub request_body: &'call str,
    /// How much of an answer the runtime will read.
    pub limits: ResponseLimits,
    /// Everywhere the request reports what it saw.
    pub sinks: RequestSinks<'call>,
    /// When to give up.
    pub control: Control<'call>,
    /// Set once the request bytes have gone out and cannot be taken back.
    pub committed: Option<&'call AtomicBool>,
    /// Holds the right to publish those bytes.
    pub precommit: Option<&'call mut dyn PrecommitHandle>,
}

impl std::fmt::Debug for RequestOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestOptions")
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

/// One server the runtime has finished its handshake with.
#[derive(Debug)]
pub struct Client {
    url: String,
    static_headers: Vec<HttpHeader>,
    version: Version,
    stopping: AtomicBool,
    /// Set when the server rejected this session id with 404.
    ///
    /// The id itself stays so an in-flight request that already cloned it can
    /// keep sending it; only teardown consults this flag to skip a DELETE that
    /// would 404 again.
    session_retired: AtomicBool,
    session_id: Mutex<Option<String>>,
    auth_challenge: Mutex<Option<String>>,
}

impl Client {
    /// Where the server listens.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The revision the handshake settled on.
    #[must_use]
    pub const fn version(&self) -> Version {
        self.version
    }

    /// The session the server handed out, when it handed one out.
    #[must_use]
    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().map_or(None, |session_id| session_id.clone())
    }

    /// Retires the client, telling the server the session is over.
    ///
    /// Asking for the client exclusively is what makes this safe: no request
    /// can be in flight while the caller holds it this way.
    ///
    /// # Errors
    ///
    /// Returns whatever went wrong retiring the session. The client is closed
    /// either way.
    pub async fn close(&mut self, seams: PostSeams<'_>) -> Result<(), LegacyError> {
        self.stopping.store(true, Ordering::Release);
        self.terminate_session(seams).await
    }

    /// Stops new work and records that the server rejected this session id.
    ///
    /// The id stays owned by the client because requests already in flight may
    /// still be sending it as a header. Teardown skips its DELETE for a
    /// retired session rather than spending a request that would 404 again.
    pub fn retire_expired_session(&self) {
        self.session_retired.store(true, Ordering::Release);
        self.stopping.store(true, Ordering::Release);
    }

    /// Whether teardown should still send the session DELETE.
    ///
    /// Split out so a test can assert both directions; [`Self::close`] is the
    /// production path that consults it.
    #[must_use]
    pub fn should_terminate_session(&self) -> bool {
        if self.session_id().is_none() {
            return false;
        }
        !self.session_retired.load(Ordering::Acquire)
    }

    /// Asks the server one question and reads its answer.
    ///
    /// # Errors
    ///
    /// Returns why the server could not be asked, or why its answer could not
    /// be believed.
    pub async fn request(&self, seams: PostSeams<'_>, options: RequestOptions<'_>) -> Result<String, LegacyError> {
        if self.stopping.load(Ordering::Acquire) {
            return Err(LegacyError::McpConnectionClosed);
        }
        let session_id = self.session_id();
        let response = run_bounded(
            seams,
            OperationOptions {
                method: Method::Post,
                url: &self.url,
                static_headers: &self.static_headers,
                version: Some(self.version),
                session_id: session_id.as_deref(),
                request_body: options.request_body,
                request_id: Some(options.request_id),
                limits: options.limits,
                sinks: options.sinks,
                control: options.control,
                committed: options.committed,
                auth_client: Some(self),
                ..OperationOptions::to(&self.url, &self.static_headers, options.control)
            },
            options.precommit,
        )
        .await?;
        self.answer_or_challenge(response)
    }

    /// Tells the server something without expecting an answer.
    ///
    /// # Errors
    ///
    /// Returns why the server could not be told.
    pub async fn send_notification(
        &self,
        seams: PostSeams<'_>,
        body: &str,
        control: Control<'_>,
    ) -> Result<(), LegacyError> {
        if self.stopping.load(Ordering::Acquire) {
            return Err(LegacyError::McpConnectionClosed);
        }
        let session_id = self.session_id();
        let response = run_bounded(
            seams,
            OperationOptions {
                method: Method::Post,
                version: Some(self.version),
                session_id: session_id.as_deref(),
                request_body: body,
                expected_notification: true,
                limits: ResponseLimits {
                    max_response_bytes: 1,
                    max_event_bytes: 1,
                },
                auth_client: Some(self),
                ..OperationOptions::to(&self.url, &self.static_headers, control)
            },
            None,
        )
        .await?;
        self.answer_or_challenge(response).map(|_| ())
    }

    /// Holds a stream open, handing every notification that arrives to `sink`.
    ///
    /// This only ever returns because something went wrong or because the
    /// operation was given up on.
    ///
    /// # Errors
    ///
    /// Returns why the listener stopped.
    pub async fn listen_notifications(
        &self,
        seams: PostSeams<'_>,
        max_event_bytes: usize,
        sink: &dyn NotificationSink,
        control: Control<'_>,
    ) -> Result<(), LegacyError> {
        if self.stopping.load(Ordering::Acquire) {
            return Err(LegacyError::McpConnectionClosed);
        }
        let session_id = self.session_id();
        run_bounded(
            seams,
            OperationOptions {
                method: Method::Get,
                version: Some(self.version),
                session_id: session_id.as_deref(),
                limits: ResponseLimits {
                    max_response_bytes: 1,
                    max_event_bytes,
                },
                sinks: RequestSinks {
                    notifications: Some(sink),
                    ..RequestSinks::default()
                },
                auth_client: Some(self),
                ..OperationOptions::to(&self.url, &self.static_headers, control)
            },
            None,
        )
        .await
        .map(|_| ())
    }

    /// The `WWW-Authenticate` challenge the server last answered with.
    #[must_use]
    pub fn copy_auth_challenge(&self) -> Option<String> {
        self.auth_challenge.lock().map_or(None, |challenge| challenge.clone())
    }

    fn remember_auth_challenge(&self, value: Option<&str>) {
        if let Ok(mut challenge) = self.auth_challenge.lock() {
            *challenge = value.map(str::to_owned);
        }
    }

    fn answer_or_challenge(&self, response: OperationResponse) -> Result<String, LegacyError> {
        if response.authentication_rejected {
            self.remember_auth_challenge(response.www_authenticate.as_deref());
            return Err(LegacyError::McpAuthenticationRequired {
                challenge: response.www_authenticate,
            });
        }
        Ok(response.body)
    }

    async fn terminate_session(&self, seams: PostSeams<'_>) -> Result<(), LegacyError> {
        if !self.should_terminate_session() {
            return Ok(());
        }
        let Some(session_id) = self.session_id() else {
            return Ok(());
        };
        let control = Control::until(elapsed_millis(seams.clock).saturating_add(CLOSE_TIMEOUT_MS));
        run_bounded(
            seams,
            OperationOptions {
                method: Method::Delete,
                version: Some(self.version),
                session_id: Some(&session_id),
                limits: ResponseLimits {
                    max_response_bytes: 1,
                    max_event_bytes: 1,
                },
                ..OperationOptions::to(&self.url, &self.static_headers, control)
            },
            None,
        )
        .await
        .map(|_| ())
    }
}

/// Tells a server to stop working on a request nobody is waiting for.
///
/// Nothing is waiting for the server to agree, so a cancellation that cannot
/// be sent is traced rather than returned: the caller has already given up on
/// the request, and there is nothing left for it to do about the failure. The
/// short deadline is what keeps giving up from becoming its own wait.
pub async fn send_cancellation(
    client: &Client,
    seams: PostSeams<'_>,
    server_name: &str,
    request_id: u64,
    reason: &str,
    tracer: &trogonai_harness_host::Tracer,
) {
    let body = crate::stdio::build_cancellation(request_id, reason);
    let deadline_ms = elapsed_millis(seams.clock).saturating_add(CANCELLATION_TIMEOUT_MS);
    if let Err(error) = client
        .send_notification(seams, &body, Control::until(deadline_ms))
        .await
    {
        trogonai_harness_host::trace_log!(
            tracer,
            TRACE_SCOPE,
            "failed to send legacy HTTP cancellation server={server_name} request_id={request_id} err={error}"
        );
    }
}

/// Shakes hands with a server and hands back the client that came out of it.
///
/// # Errors
///
/// Returns why the handshake could not be finished. An authentication refusal
/// carries the challenge the server answered with, so the caller can go and
/// satisfy it.
pub async fn initialize(seams: PostSeams<'_>, options: InitializeOptions<'_>) -> Result<Initialized, LegacyError> {
    validate_endpoint(options.url)?;
    let mut response = run_bounded(
        seams,
        OperationOptions {
            method: Method::Post,
            request_body: options.request_body,
            request_id: Some(options.request_id),
            capture_session: true,
            limits: options.limits,
            ..OperationOptions::to(options.url, options.static_headers, options.control)
        },
        None,
    )
    .await?;
    transfer_initialize_auth_challenge(&mut response)?;

    let version = initialized_version(&response.body)?;
    if let Some(session_id) = response.session_id.as_deref() {
        validate_session_id(session_id)?;
    }

    Ok(Initialized {
        client: Client {
            url: options.url.to_owned(),
            static_headers: options.static_headers.to_vec(),
            version,
            stopping: AtomicBool::new(false),
            session_retired: AtomicBool::new(false),
            session_id: Mutex::new(response.session_id),
            auth_challenge: Mutex::new(None),
        },
        response_body: response.body,
    })
}

fn transfer_initialize_auth_challenge(response: &mut OperationResponse) -> Result<(), LegacyError> {
    if !response.authentication_rejected {
        return Ok(());
    }
    Err(LegacyError::McpAuthenticationRequired {
        challenge: response.www_authenticate.take(),
    })
}

/// Checks that a session id is one that can be sent back as a header.
///
/// # Errors
///
/// Returns [`LegacyError::InvalidMcpSessionId`] for an empty id, an id past a
/// kilobyte, or an id carrying anything but visible ASCII.
pub fn validate_session_id(value: &str) -> Result<(), LegacyError> {
    if value.is_empty() || value.len() > 1024 {
        return Err(LegacyError::InvalidMcpSessionId);
    }
    if value.bytes().any(|byte| !(0x21..=0x7e).contains(&byte)) {
        return Err(LegacyError::InvalidMcpSessionId);
    }
    Ok(())
}

fn initialized_version(body: &str) -> Result<Version, LegacyError> {
    let parsed: Value = serde_json::from_str(body).map_err(|_| LegacyError::McpInvalidJson)?;
    let object = parsed.as_object().ok_or(LegacyError::McpInvalidResult)?;
    // A reply that is both a success and a failure is neither.
    if object.contains_key("result") && object.contains_key("error") {
        return Err(LegacyError::McpInvalidResult);
    }
    let result = object.get("result").ok_or(LegacyError::McpNoResult)?;
    let result = result.as_object().ok_or(LegacyError::McpInvalidResult)?;
    result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .and_then(parse_version)
        .ok_or(LegacyError::McpUnsupportedProtocolVersion)
}

#[derive(Clone, Copy)]
struct OperationOptions<'call> {
    method: Method,
    url: &'call str,
    static_headers: &'call [HttpHeader],
    version: Option<Version>,
    session_id: Option<&'call str>,
    last_event_id: Option<&'call str>,
    request_body: &'call str,
    request_id: Option<i64>,
    capture_session: bool,
    expected_notification: bool,
    limits: ResponseLimits,
    sinks: RequestSinks<'call>,
    control: Control<'call>,
    committed: Option<&'call AtomicBool>,
    auth_client: Option<&'call Client>,
}

impl<'call> OperationOptions<'call> {
    fn to(url: &'call str, static_headers: &'call [HttpHeader], control: Control<'call>) -> Self {
        Self {
            method: Method::Post,
            url,
            static_headers,
            version: None,
            session_id: None,
            last_event_id: None,
            request_body: "",
            request_id: None,
            capture_session: false,
            expected_notification: false,
            limits: ResponseLimits {
                max_response_bytes: 1,
                max_event_bytes: 1,
            },
            sinks: RequestSinks::default(),
            control,
            committed: None,
            auth_client: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct OperationResponse {
    body: String,
    session_id: Option<String>,
    authentication_rejected: bool,
    www_authenticate: Option<String>,
}

async fn run_bounded(
    seams: PostSeams<'_>,
    options: OperationOptions<'_>,
    precommit: Option<&mut dyn PrecommitHandle>,
) -> Result<OperationResponse, LegacyError> {
    validate_endpoint(options.url)?;
    validate_static_headers(options.static_headers)?;
    if options.limits.max_response_bytes == 0 || options.limits.max_event_bytes == 0 {
        return Err(LegacyError::InvalidResponseLimit);
    }
    if let Some(session_id) = options.session_id {
        validate_session_id(session_id)?;
    }
    options.control.check(elapsed_millis(seams.clock))?;

    let operation = Box::pin(run_core(seams, options, precommit));
    let watchdog = Box::pin(watch_for_abandonment(seams, options.control));
    match futures_util::future::select(operation, watchdog).await {
        futures_util::future::Either::Left((answer, _)) => {
            if options.control.cancellation.cancelled() {
                return Err(LegacyError::Cancelled);
            }
            answer
        }
        futures_util::future::Either::Right((halt, _)) => Err(halt),
    }
}

/// Waits for the one thing that ends an operation without an answer.
async fn watch_for_abandonment(seams: PostSeams<'_>, control: Control<'_>) -> LegacyError {
    loop {
        if let Err(halt) = control.check(elapsed_millis(seams.clock)) {
            return halt;
        }
        seams.timer.sleep(std::time::Duration::from_millis(5)).await;
    }
}

async fn run_core(
    seams: PostSeams<'_>,
    options: OperationOptions<'_>,
    precommit: Option<&mut dyn PrecommitHandle>,
) -> Result<OperationResponse, LegacyError> {
    match options.method {
        Method::Post => post_core(seams, options, precommit).await,
        Method::Get => notification_get_core(seams, options).await,
        Method::Delete => delete_core(seams, options).await,
        Method::Put => Err(LegacyError::UnsupportedHttpMethod),
    }
}

async fn notification_get_core(
    seams: PostSeams<'_>,
    options: OperationOptions<'_>,
) -> Result<OperationResponse, LegacyError> {
    let sink = options
        .sinks
        .notifications
        .ok_or(LegacyError::MissingNotificationSink)?;
    let mut last_event_id: Option<String> = None;

    loop {
        let mut next = options;
        next.last_event_id = last_event_id.as_deref();
        let resumed = notification_get_once_core(seams, next, sink).await?;
        last_event_id = resumed.last_event_id;
        if resumed.retry_ms > 0 {
            wait_before_resuming(seams, options.control, resumed.retry_ms).await?;
        }
    }
}

struct NotificationResume {
    last_event_id: Option<String>,
    retry_ms: u32,
}

async fn notification_get_once_core(
    seams: PostSeams<'_>,
    options: OperationOptions<'_>,
    sink: &dyn NotificationSink,
) -> Result<NotificationResume, LegacyError> {
    let headers = append_headers(options, false)?;
    let response = seams
        .http
        .send(build_request(Method::Get, options.url, None, headers))
        .await?;
    if (300..400).contains(&response.status) {
        return Err(LegacyError::RedirectNotAllowed);
    }
    if let Some(rejection) = authentication_rejection(response.status, &response.headers) {
        if let Some(auth_client) = options.auth_client {
            auth_client.remember_auth_challenge(rejection.www_authenticate.as_deref());
        }
        return Err(LegacyError::McpAuthenticationRequired {
            challenge: rejection.www_authenticate,
        });
    }
    if response.status == 405 {
        return Err(LegacyError::McpNotificationListenerUnsupported);
    }
    if response.status == 404 && options.session_id.is_some() {
        return Err(LegacyError::McpSessionExpired);
    }
    if response.status != 200 {
        return Err(LegacyError::UnexpectedHttpStatus);
    }
    require_event_stream(&response.headers)?;
    read_notification_stream(response.body, options.limits.max_event_bytes, sink).await
}

async fn read_notification_stream(
    mut body: ResponseBody,
    max_event_bytes: usize,
    sink: &dyn NotificationSink,
) -> Result<NotificationResume, LegacyError> {
    let mut parser = legacy_sse::Parser::init(0, max_event_bytes, 0);
    let mut events = Vec::new();
    let mut last_event_id: Option<String> = None;
    let mut retry_ms: u32 = 0;

    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        parser.feed(&chunk, &mut events)?;
        for event in events.drain(..) {
            if let Some(id) = event.id {
                last_event_id = Some(event_id_text(id)?);
            }
            if let Some(value) = event.retry_ms {
                retry_ms = value;
            }
            if !event.data.is_empty() {
                route_notification(&String::from_utf8_lossy(&event.data), sink)?;
            }
        }
    }
    parser.finish()?;
    Ok(NotificationResume {
        last_event_id,
        retry_ms,
    })
}

fn route_notification(data: &str, sink: &dyn NotificationSink) -> Result<(), LegacyError> {
    let parsed: Value = serde_json::from_str(data).map_err(|_| LegacyError::InvalidSseEvent)?;
    let object = parsed.as_object().ok_or(LegacyError::InvalidSseEvent)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(LegacyError::InvalidSseEvent);
    }
    if object.contains_key("id") {
        return Ok(());
    }
    let method = object.get("method").ok_or(LegacyError::InvalidSseEvent)?;
    if !method.is_string() {
        return Err(LegacyError::InvalidSseEvent);
    }
    sink.notify(&parsed);
    Ok(())
}

async fn post_core(
    seams: PostSeams<'_>,
    options: OperationOptions<'_>,
    precommit: Option<&mut dyn PrecommitHandle>,
) -> Result<OperationResponse, LegacyError> {
    let headers = append_headers(options, true)?;
    let request = build_request(Method::Post, options.url, Some(options.request_body), headers);

    let mut hold = PrecommitHold { precommit };
    hold.acquire().await?;
    let response = seams.http.send(request).await;
    if let Some(committed) = options.committed {
        // A transport failure can follow a dispatched body. Only rejection before
        // dialing proves that retrying cannot repeat a side effect.
        if !matches!(response, Err(HttpError::InvalidRequest(_))) {
            committed.store(true, Ordering::Release);
        }
    }
    hold.release();
    let response = response?;

    if (300..400).contains(&response.status) {
        return Err(LegacyError::RedirectNotAllowed);
    }
    if let Some(rejection) = authentication_rejection(response.status, &response.headers) {
        return Ok(rejection);
    }
    if options.expected_notification {
        if response.status != 202 {
            return Err(LegacyError::UnexpectedHttpStatus);
        }
        return Ok(OperationResponse::default());
    }
    if response.status == 404 && options.session_id.is_some() {
        return Err(LegacyError::McpSessionExpired);
    }
    if response.status != 200 {
        return Err(LegacyError::UnexpectedHttpStatus);
    }
    require_identity_encoding(&response.headers)?;

    let session_id = if options.capture_session {
        find_header_value(&response.headers, "mcp-session-id").map(str::to_owned)
    } else {
        None
    };
    let request_id = options.request_id.ok_or(LegacyError::MissingRequestId)?;
    let media_type = response_media_type(&response.headers)?;
    let body = match media_type {
        MediaType::Json => read_json_response(response.body, request_id, options.limits.max_response_bytes).await?,
        MediaType::Sse => read_sse_with_resumption(seams, response.body, options, request_id).await?,
    };
    if let Some(observer) = options.sinks.response_observer {
        let parsed: Value = serde_json::from_str(&body).map_err(|_| LegacyError::McpInvalidJson)?;
        observer.watch(&parsed).map_err(LegacyError::ObserverRefused)?;
    }
    Ok(OperationResponse {
        body,
        session_id,
        ..OperationResponse::default()
    })
}

fn authentication_rejection(status: u16, headers: &BTreeMap<String, String>) -> Option<OperationResponse> {
    if status != 401 && status != 403 {
        return None;
    }
    let challenge = collect_authenticate_header(headers.iter().map(|(name, value)| (name.as_str(), value.as_str())));
    if status != 401 && challenge.is_none() {
        // A plain 403 with nothing to say is the server refusing the request
        // rather than the credentials, and reporting it as an authentication
        // problem would send the runtime off to re-authenticate for no reason.
        return None;
    }
    Some(OperationResponse {
        authentication_rejected: true,
        www_authenticate: challenge,
        ..OperationResponse::default()
    })
}

async fn resume_once_core<'call>(
    seams: PostSeams<'_>,
    options: OperationOptions<'call>,
    request_id: i64,
    last_event_id: &str,
    waiting: &mut Option<ServerRequestWait<'call>>,
) -> Result<StreamResult, LegacyError> {
    let mut resume_options = options;
    resume_options.last_event_id = Some(last_event_id);
    let headers = append_headers(resume_options, false)?;
    let opening = async {
        seams
            .http
            .send(build_request(Method::Get, options.url, None, headers))
            .await
            .map_err(LegacyError::from)
    };
    let response = drive_server_request_while(seams, options, waiting, opening).await?;
    if (300..400).contains(&response.status) {
        return Err(LegacyError::RedirectNotAllowed);
    }
    if let Some(rejection) = authentication_rejection(response.status, &response.headers) {
        if let Some(auth_client) = options.auth_client {
            auth_client.remember_auth_challenge(rejection.www_authenticate.as_deref());
        }
        return Err(LegacyError::McpAuthenticationRequired {
            challenge: rejection.www_authenticate,
        });
    }
    if response.status == 404 && options.session_id.is_some() {
        return Err(LegacyError::McpSessionExpired);
    }
    if response.status != 200 {
        return Err(LegacyError::UnexpectedHttpStatus);
    }
    require_event_stream(&response.headers)?;
    read_sse_stream(seams, response.body, options, request_id, waiting).await
}

async fn delete_core(seams: PostSeams<'_>, options: OperationOptions<'_>) -> Result<OperationResponse, LegacyError> {
    let headers = append_headers(options, false)?;
    let response = seams
        .http
        .send(build_request(Method::Delete, options.url, None, headers))
        .await?;
    if (300..400).contains(&response.status) {
        return Err(LegacyError::RedirectNotAllowed);
    }
    match response.status {
        200 | 204 | 405 => Ok(OperationResponse::default()),
        _ => Err(LegacyError::UnexpectedHttpStatus),
    }
}

fn append_headers(options: OperationOptions<'_>, accepts_json: bool) -> Result<Vec<HttpHeader>, LegacyError> {
    let mut headers = vec![HttpHeader {
        name: "Accept".to_owned(),
        value: if accepts_json {
            "application/json, text/event-stream".to_owned()
        } else {
            "text/event-stream".to_owned()
        },
    }];
    if let Some(version) = options.version
        && version.sends_protocol_header()
    {
        headers.push(HttpHeader {
            name: "MCP-Protocol-Version".to_owned(),
            value: version.as_str().to_owned(),
        });
    }
    if let Some(session_id) = options.session_id {
        headers.push(HttpHeader {
            name: "MCP-Session-Id".to_owned(),
            value: session_id.to_owned(),
        });
    }
    if let Some(last_event_id) = options.last_event_id {
        validate_header_value(last_event_id)?;
        headers.push(HttpHeader {
            name: "Last-Event-ID".to_owned(),
            value: last_event_id.to_owned(),
        });
    }
    headers.extend(options.static_headers.iter().cloned());
    Ok(headers)
}

fn build_request(method: Method, url: &str, body: Option<&str>, headers: Vec<HttpHeader>) -> HttpRequest {
    let mut request = match body {
        Some(payload) => HttpRequest::post_json(url, payload.to_owned()),
        None => HttpRequest::get(url),
    };
    request.method = method;
    request = request.unredirected().header("accept-encoding", "identity");
    for header in headers {
        request = request.header(header.name, header.value);
    }
    request
}

fn require_identity_encoding(headers: &BTreeMap<String, String>) -> Result<(), LegacyError> {
    if headers
        .get("content-encoding")
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
    {
        return Err(LegacyError::UnsupportedContentEncoding);
    }
    Ok(())
}

fn response_media_type(headers: &BTreeMap<String, String>) -> Result<MediaType, LegacyError> {
    let content_type = headers.get("content-type").ok_or(LegacyError::MissingContentType)?;
    parse_media_type(content_type).ok_or(LegacyError::UnsupportedContentType)
}

fn require_event_stream(headers: &BTreeMap<String, String>) -> Result<(), LegacyError> {
    require_identity_encoding(headers)?;
    if response_media_type(headers)? != MediaType::Sse {
        return Err(LegacyError::UnsupportedContentType);
    }
    Ok(())
}

fn event_id_text(id: Vec<u8>) -> Result<String, LegacyError> {
    String::from_utf8(id).map_err(|_| LegacyError::InvalidSseEvent)
}

async fn wait_before_resuming(seams: PostSeams<'_>, control: Control<'_>, retry_ms: u32) -> Result<(), LegacyError> {
    let now = elapsed_millis(seams.clock);
    if control.expired(now) {
        return Err(LegacyError::McpRequestTimedOut);
    }
    let wake = now
        .saturating_add(i64::from(retry_ms))
        .min(control.current_deadline_ms());
    let delay = u64::try_from(wake.saturating_sub(now)).unwrap_or(0);
    seams.timer.sleep(std::time::Duration::from_millis(delay)).await;
    Ok(())
}

async fn read_json_response(
    mut body: ResponseBody,
    request_id: i64,
    max_response_bytes: usize,
) -> Result<String, LegacyError> {
    let mut collected: Vec<u8> = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if collected.len().saturating_add(chunk.len()) > max_response_bytes {
            return Err(LegacyError::ResponseTooLarge);
        }
        collected.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&collected).into_owned();
    validate_final_response(&body, request_id, false)?;
    Ok(body)
}

/// Puts an answer to a server's question back over the same session.
async fn answer_on_stream(
    seams: PostSeams<'_>,
    options: OperationOptions<'_>,
    answer: &str,
) -> Result<(), LegacyError> {
    let client = options
        .auth_client
        .ok_or_else(|| LegacyError::ServerRequestRefused("no connection to answer over".to_owned()))?;
    let sending: Pin<Box<dyn Future<Output = Result<(), LegacyError>> + '_>> =
        Box::pin(client.send_notification(seams, answer, options.control));
    sending.await
}

/// What one read of a stream came to.
enum StreamResult {
    /// The stream answered the request.
    Final(String),
    /// The stream closed with the answer still to come.
    Resumable { last_event_id: String, retry_ms: u32 },
}

async fn read_sse_with_resumption<'call>(
    seams: PostSeams<'_>,
    body: ResponseBody,
    options: OperationOptions<'call>,
    request_id: i64,
) -> Result<String, LegacyError> {
    let mut waiting = None;
    let mut stream = read_sse_stream(seams, body, options, request_id, &mut waiting).await?;
    loop {
        match stream {
            StreamResult::Final(body) => return Ok(body),
            StreamResult::Resumable {
                last_event_id,
                retry_ms,
            } => {
                if retry_ms > 0 {
                    drive_server_request_while(
                        seams,
                        options,
                        &mut waiting,
                        wait_before_resuming(seams, options.control, retry_ms),
                    )
                    .await?;
                }
                stream = resume_once_core(seams, options, request_id, &last_event_id, &mut waiting).await?;
            }
        }
    }
}

async fn drive_server_request_while<'call, T>(
    seams: PostSeams<'_>,
    options: OperationOptions<'call>,
    waiting: &mut Option<ServerRequestWait<'call>>,
    task: impl Future<Output = Result<T, LegacyError>>,
) -> Result<T, LegacyError> {
    let mut task = Box::pin(task);
    loop {
        let Some(request) = waiting.as_mut() else {
            return task.await;
        };
        let answered = match futures_util::future::select(request.answer.as_mut(), task.as_mut()).await {
            futures_util::future::Either::Left((answered, _)) => answered,
            futures_util::future::Either::Right((result, _)) => return result,
        };
        let request = waiting.take().expect("the request was being answered");
        if !request.was_cancelled()
            && let Some(answer) = answered.map_err(LegacyError::ServerRequestRefused)?
        {
            answer_on_stream(seams, options, &answer).await?;
        }
    }
}

async fn read_sse_stream<'call>(
    seams: PostSeams<'_>,
    mut body: ResponseBody,
    options: OperationOptions<'call>,
    request_id: i64,
    waiting: &mut Option<ServerRequestWait<'call>>,
) -> Result<StreamResult, LegacyError> {
    let mut parser = legacy_sse::Parser::init(
        options.limits.max_response_bytes,
        options.limits.max_event_bytes,
        MAX_SSE_EVENTS,
    );
    let mut events: std::collections::VecDeque<legacy_sse::Event> = std::collections::VecDeque::new();
    let mut last_event_id: Option<String> = None;
    let mut retry_ms: u32 = 0;
    let mut saw_polling_priming = false;
    let mut final_body = None;
    let mut body_ended = false;

    loop {
        while let Some(event) = events.pop_front() {
            let data = String::from_utf8_lossy(&event.data).into_owned();
            if let Some(id) = event.id {
                if id.is_empty() && event.data.is_empty() {
                    saw_polling_priming = true;
                }
                last_event_id = Some(event_id_text(id)?);
            }
            if let Some(value) = event.retry_ms {
                retry_ms = value;
            }
            let outcome = match classify_event(&data, request_id, options.sinks.progress) {
                Ok(outcome) => outcome,
                Err(_) if final_body.is_some() => continue,
                Err(error) => return Err(error),
            };
            match outcome {
                EventOutcome::Empty | EventOutcome::Progress => {}
                EventOutcome::Notification => {
                    let withdrawn = waiting.as_ref().is_some_and(|request| request.cancel_from(&data));
                    if !withdrawn && let Some(sink) = options.sinks.notifications {
                        route_notification(&data, sink)?;
                    }
                }
                EventOutcome::ServerRequest => {
                    if final_body.is_some() {
                        continue;
                    }
                    if waiting.is_some() {
                        let parsed: Value = serde_json::from_str(&data).map_err(|_| LegacyError::InvalidSseEvent)?;
                        let answer = crate::legacy_server_request::legacy_server_request_error(
                            parsed.get("id").unwrap_or(&Value::Null),
                            -32603,
                            "Server request busy",
                        );
                        answer_on_stream(seams, options, &answer).await?;
                        continue;
                    }
                    let sink = options
                        .sinks
                        .server_requests
                        .ok_or(LegacyError::UnsupportedServerRequest)?;
                    *waiting = Some(ServerRequestWait::new(sink, data).map_err(LegacyError::ServerRequestRefused)?);
                }
                EventOutcome::Final => {
                    if final_body.is_none() {
                        validate_final_response(&data, request_id, false)?;
                        final_body = Some(data);
                    }
                    if waiting.is_none() {
                        return Ok(StreamResult::Final(
                            final_body.take().expect("the final response was retained"),
                        ));
                    }
                }
            }
        }
        if waiting.is_none()
            && let Some(data) = final_body.take()
        {
            return Ok(StreamResult::Final(data));
        }
        if body_ended {
            if let Some(request) = waiting.as_mut() {
                let answered = request.answer.as_mut().await;
                let request = waiting.take().expect("the request was being answered");
                if !request.was_cancelled()
                    && let Some(answer) = answered.map_err(LegacyError::ServerRequestRefused)?
                {
                    answer_on_stream(seams, options, &answer).await?;
                }
                continue;
            }
            break;
        }
        let chunk = if let Some(request) = waiting.as_mut() {
            let read = Box::pin(body.next());
            match futures_util::future::select(request.answer.as_mut(), read).await {
                futures_util::future::Either::Left((answered, _)) => {
                    let request = waiting.take().expect("the request was being answered");
                    if !request.was_cancelled()
                        && let Some(answer) = answered.map_err(LegacyError::ServerRequestRefused)?
                    {
                        answer_on_stream(seams, options, &answer).await?;
                    }
                    continue;
                }
                futures_util::future::Either::Right((chunk, _)) => chunk,
            }
        } else {
            body.next().await
        };
        let Some(chunk) = chunk else {
            if final_body.is_some() {
                body_ended = true;
                continue;
            }
            break;
        };
        let mut parsed_events = Vec::new();
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) if final_body.is_some() => {
                body_ended = true;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if let Err(error) = parser.feed(&chunk, &mut parsed_events) {
            if final_body.is_none() {
                return Err(error.into());
            }
            body_ended = true;
        }
        events.extend(parsed_events);
    }
    parser.finish()?;
    let version = options.version.ok_or(LegacyError::MissingLegacyVersion)?;
    if close_is_resumable(version, last_event_id.as_deref(), saw_polling_priming) {
        return Ok(StreamResult::Resumable {
            last_event_id: last_event_id.unwrap_or_default(),
            retry_ms,
        });
    }
    Err(LegacyError::MissingFinalResponse)
}

fn close_is_resumable(version: Version, last_event_id: Option<&str>, saw_polling_priming: bool) -> bool {
    if last_event_id.is_some_and(|value| !value.is_empty()) {
        return true;
    }
    version.allows_polling_close() && saw_polling_priming
}

/// What one event on a legacy stream turned out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventOutcome {
    /// A keep-alive or priming event, carrying nothing.
    Empty,
    /// Something the server wanted to say, unrelated to this request.
    Notification,
    /// A progress report on this request.
    Progress,
    /// A question the server is asking back.
    ServerRequest,
    /// The answer to this request.
    Final,
}

fn classify_event(
    data: &str,
    request_id: i64,
    progress_sink: Option<&dyn ProgressSink>,
) -> Result<EventOutcome, LegacyError> {
    if data.is_empty() {
        return Ok(EventOutcome::Empty);
    }
    let parsed: Value = serde_json::from_str(data).map_err(|_| LegacyError::InvalidSseEvent)?;
    let object = parsed.as_object().ok_or(LegacyError::InvalidSseEvent)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(LegacyError::InvalidSseEvent);
    }

    if let Some(id_value) = object.get("id") {
        if let Some(method) = object.get("method") {
            if method.as_str().is_none_or(str::is_empty) {
                return Err(LegacyError::InvalidSseEvent);
            }
            return Ok(EventOutcome::ServerRequest);
        }
        if !names_request(id_value, request_id) {
            return Err(LegacyError::MismatchedResponseId);
        }
        match (object.contains_key("result"), object.contains_key("error")) {
            (true, false) | (false, true) => return Ok(EventOutcome::Final),
            // A reply that is both a success and a failure is neither.
            (true, true) => return Err(LegacyError::InvalidSseEvent),
            (false, false) => {}
        }
        return Err(LegacyError::UnsupportedServerRequest);
    }

    let method = object.get("method").ok_or(LegacyError::InvalidSseEvent)?;
    let Some(method) = method.as_str() else {
        return Err(LegacyError::InvalidSseEvent);
    };
    if method != "notifications/progress" {
        return Ok(EventOutcome::Notification);
    }
    let Some(params) = object.get("params").and_then(Value::as_object) else {
        return Ok(EventOutcome::Notification);
    };
    let Some(token) = params.get("progressToken") else {
        return Ok(EventOutcome::Notification);
    };
    if !names_request(token, request_id) {
        return Ok(EventOutcome::Notification);
    }
    let Some(progress) = params.get("progress").and_then(json_number_as_f64) else {
        return Ok(EventOutcome::Notification);
    };
    if let Some(sink) = progress_sink {
        sink.report(&Progress {
            progress,
            total: params.get("total").and_then(json_number_as_f64),
            message: params.get("message").and_then(Value::as_str).map(str::to_owned),
        });
    }
    Ok(EventOutcome::Progress)
}

fn names_request(value: &Value, request_id: i64) -> bool {
    value.as_i64().is_some_and(|id| id >= 0 && id == request_id)
}

fn find_header_value<'headers>(headers: &'headers BTreeMap<String, String>, name: &str) -> Option<&'headers str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim_matches([' ', '\t', '\r', '\n']))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod transport_tests;
