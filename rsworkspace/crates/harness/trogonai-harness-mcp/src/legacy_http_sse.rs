//! The 2024 MCP transport: one long-lived event stream, plus a POST per message.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::Either;
use serde_json::Value;
use trogonai_harness_host::{HttpError, HttpRequest, ResponseBody};

use crate::auth_challenge::collect_authenticate_header;
use crate::contract::{HttpHeader, NotificationSink};
use crate::endpoint::{EndpointError, HeaderError, validate_endpoint, validate_static_headers};
use crate::legacy_sse::{self, SseError};
use crate::operation_control::CancellationSources;
use crate::stdio::{build_cancellation, elapsed_millis};
use crate::streamable_http::PostSeams;
use crate::uri;

pub use crate::legacy_streamable_http::PrecommitHandle;

mod constants;
pub use constants::PROTOCOL_VERSION;
use constants::{CANCELLATION_TIMEOUT_MS, MAX_ENDPOINT_EVENT_BYTES, REQUEST_POLL};

/// Why an exchange over the 2024 transport did not produce an answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HttpSseError {
    /// The address is not one the runtime will talk to a server on.
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
    /// A configured header may not be sent as written.
    #[error(transparent)]
    Header(#[from] HeaderError),
    /// The event stream did not hold up.
    #[error(transparent)]
    Sse(#[from] SseError),
    /// The host could not carry the request.
    #[error(transparent)]
    Transport(#[from] HttpError),
    /// A byte ceiling of zero admits no answer at all.
    #[error("the response byte ceiling is zero")]
    InvalidResponseLimit,
    /// Whoever asked has given up.
    #[error("the operation was cancelled")]
    Cancelled,
    /// The answer did not arrive in time.
    #[error("the MCP request ran out of time")]
    McpRequestTimedOut,
    /// The event stream is no longer carrying anything.
    #[error("the MCP connection is closed")]
    McpConnectionClosed,
    /// The server wants credentials first.
    #[error("the MCP server requires authentication")]
    McpAuthenticationRequired {
        /// What the server said it would accept, when it said anything.
        challenge: Option<String>,
    },
    /// The frame is not JSON this transport understands.
    #[error("the MCP response is not JSON this transport understands")]
    McpInvalidJson,
    /// The result is not the shape a result has.
    #[error("the MCP result is not an object")]
    McpInvalidResult,
    /// The answer carried no result at all.
    #[error("the MCP response carries no result")]
    McpNoResult,
    /// The server chose a protocol version this transport does not speak.
    #[error("the MCP server chose a protocol version trogonai does not speak")]
    McpUnsupportedProtocolVersion,
    /// The answer is bigger than the caller said it would accept.
    #[error("the MCP response frame is larger than the caller allows")]
    McpResponseFrameTooLarge,
    /// A request is already in flight under that id.
    #[error("a request is already in flight under that id")]
    McpDuplicateRequestId,
    /// The server asked something back, which this transport cannot answer.
    #[error("the MCP server asked a question this transport cannot answer")]
    UnsupportedServerRequest,
    /// The server answered with a status this exchange has no reading for.
    #[error("the server answered with an unexpected HTTP status")]
    UnexpectedHttpStatus,
    /// The server pointed somewhere else, which is not followed here.
    #[error("the server redirected the request, which is not allowed")]
    RedirectNotAllowed,
    /// The answer did not say what it was.
    #[error("the response carries no content type")]
    MissingContentType,
    /// The answer was not the media type this exchange reads.
    #[error("the response content type is not one this transport reads")]
    UnsupportedContentType,
    /// The answer arrived encoded, which this transport does not decode.
    #[error("the response content encoding is not identity")]
    UnsupportedContentEncoding,
    /// The `endpoint` event did not name somewhere messages can be posted.
    #[error("the endpoint event does not name a message endpoint")]
    InvalidSseEndpointEvent,
    /// The `endpoint` event pointed at another origin.
    #[error("the endpoint event names a different origin")]
    CrossOriginSseEndpoint,
    /// Whoever holds the right to publish request bytes said no.
    #[error("the transport was refused the right to publish: {0}")]
    PrecommitRefused(String),
}

/// When one operation must be given up on, and who may say so.
#[derive(Clone, Copy, Debug)]
pub struct Control<'call> {
    /// The elapsed-clock millisecond at which the operation is abandoned.
    pub deadline_ms: i64,
    /// The caller's give-up flag.
    pub cancel_flag: Option<&'call AtomicBool>,
    /// The runtime's retirement flag.
    pub lifecycle_cancel_flag: Option<&'call AtomicBool>,
}

impl<'call> Control<'call> {
    /// A control that only ever runs out of time.
    #[must_use]
    pub const fn until(deadline_ms: i64) -> Self {
        Self {
            deadline_ms,
            cancel_flag: None,
            lifecycle_cancel_flag: None,
        }
    }

    /// Both flags that say the operation has been given up on.
    #[must_use]
    pub const fn cancellation(&self) -> CancellationSources<'call> {
        CancellationSources {
            caller: self.cancel_flag,
            runtime: self.lifecycle_cancel_flag,
        }
    }

    /// Whether the moment the operation is abandoned has passed.
    #[must_use]
    pub const fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.deadline_ms
    }

    /// Whether the operation may still go on.
    ///
    /// # Errors
    ///
    /// Reports being given up on before reporting having run out of time: an
    /// operation nobody is waiting for is cancelled whatever the clock says.
    pub fn check(&self, now_ms: i64) -> Result<(), HttpSseError> {
        if self.cancellation().cancelled() {
            return Err(HttpSseError::Cancelled);
        }
        if self.expired(now_ms) {
            return Err(HttpSseError::McpRequestTimedOut);
        }
        Ok(())
    }
}

/// Whether a server's answer to `initialize` speaks this protocol.
///
/// # Errors
///
/// Returns [`HttpSseError`] when the answer is not JSON, carries no result,
/// or names a version other than [`PROTOCOL_VERSION`]: this transport has one
/// version and no negotiation.
pub fn validate_initialize_response(body: &str) -> Result<(), HttpSseError> {
    let parsed: Value = serde_json::from_str(body).map_err(|_| HttpSseError::McpInvalidJson)?;
    let object = parsed.as_object().ok_or(HttpSseError::McpInvalidResult)?;
    let result = object.get("result").ok_or(HttpSseError::McpNoResult)?;
    let result = result.as_object().ok_or(HttpSseError::McpInvalidResult)?;
    let selected = result
        .get("protocolVersion")
        .ok_or(HttpSseError::McpUnsupportedProtocolVersion)?;
    if selected.as_str() != Some(PROTOCOL_VERSION) {
        return Err(HttpSseError::McpUnsupportedProtocolVersion);
    }
    Ok(())
}

/// Turns the address in an `endpoint` event into somewhere messages can be sent.
///
/// The event may name a relative reference, so it is resolved against the
/// stream's own address the way a browser would resolve it, and then held to
/// the same origin: a server that hands out somewhere else is handing out
/// somewhere the runtime's credentials for this server do not belong.
fn resolve_message_endpoint(discovery_url: &str, endpoint_event: &str) -> Result<String, HttpSseError> {
    if endpoint_event.is_empty() || endpoint_event.len() > MAX_ENDPOINT_EVENT_BYTES {
        return Err(HttpSseError::InvalidSseEndpointEvent);
    }
    let base = uri::parse(discovery_url).map_err(|_| EndpointError::Invalid)?;
    let resolved = resolve_reference(&base, endpoint_event).ok_or(HttpSseError::InvalidSseEndpointEvent)?;
    let target = uri::parse(&resolved).map_err(|_| HttpSseError::InvalidSseEndpointEvent)?;
    if !same_origin(&base, &target) {
        return Err(HttpSseError::CrossOriginSseEndpoint);
    }
    validate_endpoint(&resolved)?;
    Ok(resolved)
}

/// Resolves `reference` against `base`, following RFC 3986's merge rules.
fn resolve_reference(base: &uri::Uri<'_>, reference: &str) -> Option<String> {
    let base_authority = authority_text(base);
    if let Ok(absolute) = uri::parse(reference) {
        return Some(compose(
            absolute.scheme,
            authority_text(&absolute).as_deref(),
            &remove_dot_segments(absolute.path),
            absolute.query,
            absolute.fragment,
        ));
    }

    let (without_fragment, fragment) = split_once(reference, '#');
    let (path, query) = split_once(without_fragment, '?');

    if let Some(rest) = path.strip_prefix("//") {
        let cut = rest.find('/').unwrap_or(rest.len());
        return Some(compose(
            base.scheme,
            Some(&rest[..cut]),
            &remove_dot_segments(&rest[cut..]),
            query,
            fragment,
        ));
    }
    if path.is_empty() {
        return Some(compose(
            base.scheme,
            base_authority.as_deref(),
            base.path,
            query.or(base.query),
            fragment,
        ));
    }
    let merged = if path.starts_with('/') {
        remove_dot_segments(path)
    } else {
        remove_dot_segments(&merge_paths(base, base_authority.is_some(), path))
    };
    Some(compose(
        base.scheme,
        base_authority.as_deref(),
        &merged,
        query,
        fragment,
    ))
}

/// Splits at the first `separator`, handing back everything before it and the
/// part after it when there was one.
fn split_once(text: &str, separator: char) -> (&str, Option<&str>) {
    match text.split_once(separator) {
        Some((before, after)) => (before, Some(after)),
        None => (text, None),
    }
}

/// Joins a relative path onto the directory the base path names.
fn merge_paths(base: &uri::Uri<'_>, base_has_authority: bool, reference: &str) -> String {
    if base_has_authority && base.path.is_empty() {
        return format!("/{reference}");
    }
    let directory = base.path.rfind('/').map_or("", |index| &base.path[..=index]);
    format!("{directory}{reference}")
}

/// Resolves the `.` and `..` segments of a path, as RFC 3986 defines them.
fn remove_dot_segments(path: &str) -> String {
    let mut input = path.to_owned();
    let mut output = String::new();
    while !input.is_empty() {
        if input.starts_with("../") {
            input.drain(..3);
        } else if input.starts_with("./") {
            input.drain(..2);
        } else if input.starts_with("/./") {
            input.replace_range(..3, "/");
        } else if input == "/." {
            input.replace_range(..2, "/");
        } else if input.starts_with("/../") {
            input.replace_range(..4, "/");
            drop_last_segment(&mut output);
        } else if input == "/.." {
            input.replace_range(..3, "/");
            drop_last_segment(&mut output);
        } else if input == "." || input == ".." {
            input.clear();
        } else {
            let start = usize::from(input.starts_with('/'));
            let end = input[start..].find('/').map_or(input.len(), |index| start + index);
            output.push_str(&input[..end]);
            input.drain(..end);
        }
    }
    output
}

/// Removes the last segment of a path being built, including its `/`.
fn drop_last_segment(output: &mut String) {
    match output.rfind('/') {
        Some(index) => output.truncate(index),
        None => output.clear(),
    }
}

/// Renders the authority of a parsed URI back into text.
fn authority_text(parsed: &uri::Uri<'_>) -> Option<String> {
    let host = parsed.host?;
    let mut text = String::new();
    if let Some(user) = parsed.user {
        text.push_str(user);
        if let Some(password) = parsed.password {
            text.push(':');
            text.push_str(password);
        }
        text.push('@');
    }
    text.push_str(host);
    if let Some(port) = parsed.port {
        text.push(':');
        text.push_str(&port.to_string());
    }
    Some(text)
}

/// Renders the parts of a resolved reference back into a URL.
fn compose(scheme: &str, authority: Option<&str>, path: &str, query: Option<&str>, fragment: Option<&str>) -> String {
    let mut text = String::from(scheme);
    text.push(':');
    if let Some(authority) = authority {
        text.push_str("//");
        text.push_str(authority);
    }
    text.push_str(path);
    if let Some(query) = query {
        text.push('?');
        text.push_str(query);
    }
    if let Some(fragment) = fragment {
        text.push('#');
        text.push_str(fragment);
    }
    text
}

/// Whether two addresses name the same scheme, host and port.
fn same_origin(left: &uri::Uri<'_>, right: &uri::Uri<'_>) -> bool {
    if !left.scheme.eq_ignore_ascii_case(right.scheme) {
        return false;
    }
    let (Some(left_host), Some(right_host)) = (
        left.host_bytes(uri::MAX_HOST_NAME_BYTES),
        right.host_bytes(uri::MAX_HOST_NAME_BYTES),
    ) else {
        return false;
    };
    if !left_host.eq_ignore_ascii_case(right_host.as_ref()) {
        return false;
    }
    effective_port(left) == effective_port(right)
}

/// The port an address reaches, which a URL does not have to spell out.
fn effective_port(parsed: &uri::Uri<'_>) -> Option<u16> {
    if let Some(port) = parsed.port {
        return Some(port);
    }
    if parsed.scheme.eq_ignore_ascii_case("https") {
        return Some(443);
    }
    if parsed.scheme.eq_ignore_ascii_case("http") {
        return Some(80);
    }
    None
}

/// Whether a content type says the body is an event stream.
fn is_event_stream(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim_matches([' ', '\t']);
    media.eq_ignore_ascii_case("text/event-stream")
}

/// Releases the right to publish however the post ends.
struct PrecommitHold<'call> {
    precommit: Option<&'call mut dyn PrecommitHandle>,
}

impl PrecommitHold<'_> {
    async fn acquire(&mut self) -> Result<(), HttpSseError> {
        let Some(precommit) = self.precommit.as_deref_mut() else {
            return Ok(());
        };
        precommit.acquire_now().await.map_err(HttpSseError::PrecommitRefused)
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

/// How far along the one event stream is.
///
/// There is no thread here, so a connection is either still reading or finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionState {
    /// Reading, with no `endpoint` event yet.
    Starting,
    /// The message endpoint is known and requests may be sent.
    Running,
    /// The stream ended badly, and why is kept.
    Failed,
    /// The connection was closed by its owner.
    Stopped,
}

/// Why the event stream stopped carrying anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderFinishReason {
    /// It ended, however it ended.
    Closed,
    /// The server asked for credentials the runtime did not have.
    AuthenticationRequired,
}

/// What has arrived for one request that has not been handed back yet.
#[derive(Clone, Debug, Default)]
struct Pending {
    response: Option<String>,
    failure: Option<HttpSseError>,
}

/// Whether one turn of the reader read anything.
enum PumpStep {
    /// A chunk was read and whatever it held was handled.
    Read,
    /// The operation ran out of time or was given up on while waiting.
    Abandoned,
}

/// What a connection needs before it can be opened.
#[derive(Clone, Copy, Debug)]
pub struct ConnectOptions<'call> {
    /// Where the event stream is opened.
    pub url: &'call str,
    /// The headers every request to this server carries.
    pub static_headers: &'call [HttpHeader],
    /// The largest event the stream may deliver, to begin with.
    pub initial_max_event_bytes: usize,
    /// When opening must be given up on.
    pub control: Control<'call>,
}

/// What one request needs beyond the connection it goes out on.
pub struct RequestOptions<'call> {
    /// The id the request carries, which its answer will name.
    pub request_id: u64,
    /// The JSON-RPC request itself.
    pub body: &'call str,
    /// The largest answer the caller will accept.
    pub max_frame_bytes: usize,
    /// When the request must be given up on.
    pub control: Control<'call>,
    /// Receives notifications that arrive while this request is open.
    pub notifications: Option<&'call dyn NotificationSink>,
    /// Holds the right to publish the request bytes.
    pub precommit: Option<&'call mut dyn PrecommitHandle>,
}

impl std::fmt::Debug for RequestOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestOptions")
            .field("request_id", &self.request_id)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .finish_non_exhaustive()
    }
}

/// One server spoken to over the 2024 transport.
pub struct Connection {
    discovery_url: String,
    static_headers: Vec<HttpHeader>,
    state: ConnectionState,
    endpoint: Option<String>,
    startup_failure: Option<HttpSseError>,
    reader_failure: Option<HttpSseError>,
    auth_challenge: Option<String>,
    max_event_bytes: usize,
    pending: BTreeMap<u64, Pending>,
    parser: legacy_sse::Parser,
    body: ResponseBody,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("discovery_url", &self.discovery_url)
            .field("state", &self.state)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Opens the event stream and waits for the server to name its message
    /// endpoint.
    ///
    /// # Errors
    ///
    /// Returns [`HttpSseError`] when the address or the configured headers do
    /// not hold up, when the stream will not open, and when the server asks
    /// for credentials, which arrives carrying whatever challenge it sent.
    pub async fn connect(seams: PostSeams<'_>, options: ConnectOptions<'_>) -> Result<Self, HttpSseError> {
        validate_endpoint(options.url)?;
        validate_static_headers(options.static_headers)?;
        if options.initial_max_event_bytes == 0 {
            return Err(HttpSseError::InvalidResponseLimit);
        }
        let body = open_stream(seams, options.url, options.static_headers, options.control).await?;
        let mut connection = Self {
            discovery_url: options.url.to_owned(),
            static_headers: options.static_headers.to_vec(),
            state: ConnectionState::Starting,
            endpoint: None,
            startup_failure: None,
            reader_failure: None,
            auth_challenge: None,
            max_event_bytes: options.initial_max_event_bytes,
            pending: BTreeMap::new(),
            parser: legacy_sse::Parser::init(0, options.initial_max_event_bytes, 0),
            body,
        };
        connection.wait_until_ready(seams, options.control).await?;
        Ok(connection)
    }

    /// Where the stream was opened.
    #[must_use]
    pub fn discovery_url(&self) -> &str {
        &self.discovery_url
    }

    /// Where messages are posted, once the server has said.
    #[must_use]
    pub fn message_endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    /// Whether the connection is carrying requests.
    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(self.state, ConnectionState::Running)
    }

    /// Why the stream stopped, or `None` while it is still reading.
    #[must_use]
    pub fn reader_finish_reason(&self) -> Option<ReaderFinishReason> {
        match self.state {
            ConnectionState::Starting | ConnectionState::Running => None,
            ConnectionState::Stopped => Some(ReaderFinishReason::Closed),
            ConnectionState::Failed => Some(match self.reader_failure {
                Some(HttpSseError::McpAuthenticationRequired { .. }) => ReaderFinishReason::AuthenticationRequired,
                _ => ReaderFinishReason::Closed,
            }),
        }
    }

    /// What the server said it would accept as credentials, when it said
    /// anything.
    #[must_use]
    pub fn auth_challenge(&self) -> Option<String> {
        self.auth_challenge.clone()
    }

    /// Stops carrying anything, failing whatever was still waiting.
    pub fn close(&mut self) {
        if matches!(self.state, ConnectionState::Failed | ConnectionState::Stopped) {
            self.fail_pending(&HttpSseError::McpConnectionClosed);
            return;
        }
        self.finish_reader(None);
    }

    /// Sends one request and waits for the answer to come back down the stream.
    ///
    /// # Errors
    ///
    /// Returns [`HttpSseError`] when the request will not go out, when the
    /// answer is bigger than `max_frame_bytes`, when the stream ends first, and
    /// when the caller gives up or runs out of time. A request whose bytes
    /// reached the server and was then abandoned is followed by a best-effort
    /// cancellation notification.
    pub async fn request(
        &mut self,
        seams: PostSeams<'_>,
        mut options: RequestOptions<'_>,
    ) -> Result<String, HttpSseError> {
        if options.max_frame_bytes == 0 {
            return Err(HttpSseError::InvalidResponseLimit);
        }
        if options.control.cancellation().cancelled() {
            return Err(HttpSseError::Cancelled);
        }
        self.max_event_bytes = self.max_event_bytes.max(options.max_frame_bytes);
        let request_id = options.request_id;
        self.register_pending(request_id)?;

        let mut committed = false;
        let posted = post_message_bounded(
            self,
            seams,
            options.body,
            options.control,
            &mut committed,
            options.precommit.take(),
        )
        .await;
        if let Err(error) = posted {
            self.remove_pending(request_id);
            if committed && matches!(error, HttpSseError::Cancelled | HttpSseError::McpRequestTimedOut) {
                self.send_cancellation(seams, request_id, abandonment_reason(&error))
                    .await;
            }
            return Err(error);
        }

        loop {
            if let Some(pending) = self.pending.get_mut(&request_id) {
                if let Some(frame) = pending.response.take() {
                    self.pending.remove(&request_id);
                    if frame.len() > options.max_frame_bytes {
                        return Err(HttpSseError::McpResponseFrameTooLarge);
                    }
                    return Ok(frame);
                }
                if let Some(failure) = pending.failure.clone() {
                    self.pending.remove(&request_id);
                    return Err(failure);
                }
            }

            let cancelled = options.control.cancellation().cancelled();
            let timed_out = options.control.expired(elapsed_millis(seams.clock));
            if cancelled || timed_out {
                self.remove_pending(request_id);
                let error = if cancelled {
                    HttpSseError::Cancelled
                } else {
                    HttpSseError::McpRequestTimedOut
                };
                if committed {
                    self.send_cancellation(seams, request_id, abandonment_reason(&error))
                        .await;
                }
                return Err(error);
            }

            if let Err(error) = self.pump_bounded(seams, options.notifications, options.control).await {
                self.finish_reader(Some(error));
            }
        }
    }

    /// Sends one notification, which the server does not answer.
    ///
    /// # Errors
    ///
    /// Returns [`HttpSseError`] when the connection is not carrying requests,
    /// and whatever posting the message failed with.
    pub async fn send_notification(
        &mut self,
        seams: PostSeams<'_>,
        body: &str,
        control: Control<'_>,
        precommit: Option<&mut dyn PrecommitHandle>,
    ) -> Result<(), HttpSseError> {
        if !self.is_running() {
            return Err(HttpSseError::McpConnectionClosed);
        }
        let mut committed = false;
        post_message_bounded(self, seams, body, control, &mut committed, precommit).await
    }

    /// Reads the stream for whatever the server has to say on its own.
    ///
    /// It returns when the stream ends, and when `control` says to stop waiting.
    ///
    /// # Errors
    ///
    /// Returns [`HttpSseError`] when the stream ends or breaks. Running out of
    /// time is how this call is meant to end, so it is not an error.
    pub async fn pump_notifications(
        &mut self,
        seams: PostSeams<'_>,
        sink: &dyn NotificationSink,
        control: Control<'_>,
    ) -> Result<(), HttpSseError> {
        loop {
            if control.check(elapsed_millis(seams.clock)).is_err() {
                return Ok(());
            }
            match self.pump_bounded(seams, Some(sink), control).await {
                Ok(PumpStep::Read) => {}
                Ok(PumpStep::Abandoned) => return Ok(()),
                Err(error) => {
                    self.finish_reader(Some(error.clone()));
                    return Err(error);
                }
            }
        }
    }

    /// Waits for the `endpoint` event that says where messages go.
    async fn wait_until_ready(&mut self, seams: PostSeams<'_>, control: Control<'_>) -> Result<(), HttpSseError> {
        loop {
            match self.state {
                ConnectionState::Running => return Ok(()),
                ConnectionState::Failed | ConnectionState::Stopped => {
                    return Err(self
                        .startup_failure
                        .clone()
                        .unwrap_or(HttpSseError::McpConnectionClosed));
                }
                ConnectionState::Starting => {}
            }
            control.check(elapsed_millis(seams.clock))?;
            if let Err(error) = self.pump_bounded(seams, None, control).await {
                self.finish_reader(Some(error));
            }
        }
    }

    /// Reads one chunk, giving up when the operation is abandoned first.
    async fn pump_bounded(
        &mut self,
        seams: PostSeams<'_>,
        sink: Option<&dyn NotificationSink>,
        control: Control<'_>,
    ) -> Result<PumpStep, HttpSseError> {
        let pump = Box::pin(self.pump_once(sink));
        let watchdog = Box::pin(watch_for_abandonment(seams, control));
        match futures_util::future::select(pump, watchdog).await {
            Either::Left((result, _)) => result.map(|()| PumpStep::Read),
            Either::Right(_) => Ok(PumpStep::Abandoned),
        }
    }

    /// Reads one chunk off the stream and hands on whatever it completed.
    async fn pump_once(&mut self, sink: Option<&dyn NotificationSink>) -> Result<(), HttpSseError> {
        if !matches!(self.state, ConnectionState::Starting | ConnectionState::Running) {
            return Err(self.reader_failure.clone().unwrap_or(HttpSseError::McpConnectionClosed));
        }
        let chunk = match self.body.next().await {
            Some(Ok(bytes)) => bytes,
            Some(Err(error)) => return Err(HttpSseError::Transport(error)),
            None => {
                self.parser.finish()?;
                return Err(HttpSseError::McpConnectionClosed);
            }
        };
        if chunk.is_empty() {
            return Ok(());
        }
        self.parser.set_max_event_bytes(self.max_event_bytes);
        let mut events = Vec::new();
        self.parser.feed(&chunk, &mut events)?;
        for event in &events {
            self.handle_event(event, sink)?;
        }
        Ok(())
    }

    /// Reads one complete event as the one thing its `event:` field says it is.
    fn handle_event(
        &mut self,
        event: &legacy_sse::Event,
        sink: Option<&dyn NotificationSink>,
    ) -> Result<(), HttpSseError> {
        let kind: &[u8] = event.kind.as_deref().unwrap_or(b"message");
        if kind == b"endpoint" {
            let named = std::str::from_utf8(&event.data).map_err(|_| HttpSseError::InvalidSseEndpointEvent)?;
            let endpoint = resolve_message_endpoint(&self.discovery_url, named)?;
            if self.endpoint.is_some() || self.state != ConnectionState::Starting {
                return Err(HttpSseError::InvalidSseEndpointEvent);
            }
            self.endpoint = Some(endpoint);
            self.state = ConnectionState::Running;
            return Ok(());
        }
        if kind != b"message" {
            return Ok(());
        }
        self.dispatch_message(&event.data, sink)
    }

    /// Gives one JSON-RPC message to whoever it belongs to.
    fn dispatch_message(&mut self, data: &[u8], sink: Option<&dyn NotificationSink>) -> Result<(), HttpSseError> {
        let parsed: Value = serde_json::from_slice(data).map_err(|_| HttpSseError::McpInvalidJson)?;
        let object = parsed.as_object().ok_or(HttpSseError::McpInvalidJson)?;
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(HttpSseError::McpInvalidJson);
        }
        let Some(id) = object.get("id") else {
            if let Some(sink) = sink {
                sink.notify(&parsed);
            }
            return Ok(());
        };
        let Some(named) = id.as_i64().filter(|value| *value >= 0) else {
            return Err(HttpSseError::UnsupportedServerRequest);
        };
        if !object.contains_key("result") && !object.contains_key("error") {
            return Err(HttpSseError::UnsupportedServerRequest);
        }

        let request_id = u64::try_from(named).unwrap_or_default();
        let max_event_bytes = self.max_event_bytes;
        let Some(pending) = self.pending.get_mut(&request_id) else {
            return Ok(());
        };
        if pending.response.is_some() || pending.failure.is_some() {
            return Ok(());
        }
        if data.len() > max_event_bytes {
            pending.failure = Some(HttpSseError::McpResponseFrameTooLarge);
            return Ok(());
        }
        pending.response = Some(String::from_utf8_lossy(data).into_owned());
        Ok(())
    }

    /// Puts one request in the table the reader answers into.
    fn register_pending(&mut self, request_id: u64) -> Result<(), HttpSseError> {
        if !self.is_running() {
            return Err(HttpSseError::McpConnectionClosed);
        }
        if self.pending.contains_key(&request_id) {
            return Err(HttpSseError::McpDuplicateRequestId);
        }
        self.pending.insert(request_id, Pending::default());
        Ok(())
    }

    /// Takes one request back out, whatever had arrived for it.
    fn remove_pending(&mut self, request_id: u64) {
        self.pending.remove(&request_id);
    }

    /// Fails every request still waiting on an answer that will not come.
    fn fail_pending(&mut self, failure: &HttpSseError) {
        for pending in self.pending.values_mut() {
            if pending.response.is_none() && pending.failure.is_none() {
                pending.failure = Some(failure.clone());
            }
        }
    }

    /// Records that the stream stopped, and what everyone waiting gets told.
    fn finish_reader(&mut self, failure: Option<HttpSseError>) {
        match failure {
            Some(error) => {
                if matches!(self.state, ConnectionState::Starting) {
                    self.startup_failure = Some(error.clone());
                }
                self.reader_failure = Some(error.clone());
                self.state = ConnectionState::Failed;
                self.fail_pending(&error);
            }
            None => {
                self.reader_failure = None;
                self.state = ConnectionState::Stopped;
                self.fail_pending(&HttpSseError::McpConnectionClosed);
            }
        }
    }

    /// Keeps what the server said it would accept as credentials.
    fn remember_auth_challenge(&mut self, value: Option<&str>) {
        self.auth_challenge = value.map(str::to_owned);
    }

    /// Tells the server to stop working on a request nobody is waiting for.
    async fn send_cancellation(&mut self, seams: PostSeams<'_>, request_id: u64, reason: &str) {
        let body = build_cancellation(request_id, reason);
        let deadline_ms = elapsed_millis(seams.clock).saturating_add(CANCELLATION_TIMEOUT_MS);
        drop(
            self.send_notification(seams, &body, Control::until(deadline_ms), None)
                .await,
        );
    }
}

fn abandonment_reason(error: &HttpSseError) -> &'static str {
    match error {
        HttpSseError::Cancelled => "Cancelled",
        _ => "McpRequestTimedOut",
    }
}

/// Waits for the one thing that ends an operation without an answer.
async fn watch_for_abandonment(seams: PostSeams<'_>, control: Control<'_>) -> HttpSseError {
    loop {
        if let Err(halt) = control.check(elapsed_millis(seams.clock)) {
            return halt;
        }
        seams.timer.sleep(REQUEST_POLL).await;
    }
}

/// Opens the one long-lived event stream everything the server says arrives on.
async fn open_stream(
    seams: PostSeams<'_>,
    url: &str,
    static_headers: &[HttpHeader],
    control: Control<'_>,
) -> Result<ResponseBody, HttpSseError> {
    control.check(elapsed_millis(seams.clock))?;
    let open = Box::pin(open_stream_core(seams, url, static_headers));
    let watchdog = Box::pin(watch_for_abandonment(seams, control));
    match futures_util::future::select(open, watchdog).await {
        Either::Left((result, _)) => {
            control.check(elapsed_millis(seams.clock))?;
            result
        }
        Either::Right((halt, _)) => Err(halt),
    }
}

async fn open_stream_core(
    seams: PostSeams<'_>,
    url: &str,
    static_headers: &[HttpHeader],
) -> Result<ResponseBody, HttpSseError> {
    let mut request = HttpRequest::get(url)
        .unredirected()
        .header("accept-encoding", "identity")
        .header("Accept", "text/event-stream");
    for header in static_headers {
        request = request.header(&header.name, &header.value);
    }
    let response = seams.http.send(request).await?;
    if (300..400).contains(&response.status) {
        return Err(HttpSseError::RedirectNotAllowed);
    }
    if let Some(rejection) = authentication_rejection(response.status, &response.headers) {
        return Err(rejection);
    }
    if response.status != 200 {
        return Err(HttpSseError::UnexpectedHttpStatus);
    }
    require_identity_encoding(&response.headers)?;
    let content_type = response
        .headers
        .get("content-type")
        .ok_or(HttpSseError::MissingContentType)?;
    if !is_event_stream(content_type) {
        return Err(HttpSseError::UnsupportedContentType);
    }
    Ok(response.body)
}

/// The rejection a status and its headers add up to, when they add up to one.
fn authentication_rejection(status: u16, headers: &BTreeMap<String, String>) -> Option<HttpSseError> {
    let challenge = collect_authenticate_header(headers.iter().map(|(name, value)| (name.as_str(), value.as_str())));
    if status == 401 || (status == 403 && challenge.is_some()) {
        return Some(HttpSseError::McpAuthenticationRequired { challenge });
    }
    None
}

/// Whether the body arrived as it was written.
fn require_identity_encoding(headers: &BTreeMap<String, String>) -> Result<(), HttpSseError> {
    if headers
        .get("content-encoding")
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
    {
        return Err(HttpSseError::UnsupportedContentEncoding);
    }
    Ok(())
}

/// Posts one message, giving up when the operation is abandoned first.
async fn post_message_bounded(
    client: &mut Connection,
    seams: PostSeams<'_>,
    body: &str,
    control: Control<'_>,
    committed: &mut bool,
    precommit: Option<&mut dyn PrecommitHandle>,
) -> Result<(), HttpSseError> {
    control.check(elapsed_millis(seams.clock))?;
    let post = Box::pin(post_message_core(client, seams, body, committed, precommit));
    let watchdog = Box::pin(watch_for_abandonment(seams, control));
    match futures_util::future::select(post, watchdog).await {
        Either::Left((result, _)) => {
            control.check(elapsed_millis(seams.clock))?;
            result
        }
        Either::Right((halt, _)) => Err(halt),
    }
}

/// Posts one message to the endpoint the server named.
async fn post_message_core(
    client: &mut Connection,
    seams: PostSeams<'_>,
    body: &str,
    committed: &mut bool,
    precommit: Option<&mut dyn PrecommitHandle>,
) -> Result<(), HttpSseError> {
    let endpoint = client.endpoint.clone().ok_or(HttpSseError::McpConnectionClosed)?;
    let mut request = HttpRequest::post_json(endpoint, body.to_owned())
        .unredirected()
        .header("accept-encoding", "identity")
        .header("Accept", "application/json, text/event-stream");
    for header in &client.static_headers {
        request = request.header(&header.name, &header.value);
    }

    let mut hold = PrecommitHold { precommit };
    hold.acquire().await?;
    // Dispatch may reach the server before its response headers are available.
    *committed = true;
    let sent = seams.http.send(request).await;
    if matches!(sent, Err(HttpError::InvalidRequest(_))) {
        *committed = false;
    }
    hold.release();

    let response = sent?;
    if (300..400).contains(&response.status) {
        return Err(HttpSseError::RedirectNotAllowed);
    }
    if let Some(rejection) = authentication_rejection(response.status, &response.headers) {
        if let HttpSseError::McpAuthenticationRequired { challenge } = &rejection {
            client.remember_auth_challenge(challenge.as_deref());
        }
        return Err(rejection);
    }
    if response.status != 202 {
        return Err(HttpSseError::UnexpectedHttpStatus);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
