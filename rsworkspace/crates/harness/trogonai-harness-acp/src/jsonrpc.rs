//! The framing an editor and the runtime exchange: one JSON-RPC object per line.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Error data combines dynamic hosted metadata with protocol fields."
    )
)]
//!
//! Two things about this transport shape drive the whole module. A frame is
//! delimited by a newline, so a frame is read by scanning for one rather than
//! by parsing as it goes, and a frame that never ends must not be allowed to
//! grow without bound. And a frame is written whole or not at all, so the
//! rendering happens into a buffer first and reaches the sink in one call.

use std::fmt::Write as _;

use async_trait::async_trait;

use crate::wire::UnsupportedProtocolVersionError;

/// The JSON-RPC error codes this server answers with.
pub mod error_code;

/// What a caller labelled a request with, so its answer can be matched to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestId {
    /// A number, which is what most clients send.
    Integer(i64),
    /// A string, which the protocol allows just as well.
    Text(String),
    /// An explicit null, which is distinct from a frame carrying no id at all.
    Null,
}

impl RequestId {
    /// The id as it is written into a frame.
    fn render(id: Option<&Self>, out: &mut String) {
        match id {
            Some(Self::Integer(number)) => {
                let _ = write!(out, "{number}");
            }
            Some(Self::Text(text)) => out.push_str(&render_json_string(text)),
            Some(Self::Null) | None => out.push_str("null"),
        }
    }
}

/// One frame read off the wire, before anything has been decided about it.
///
/// The three payload slots are kept apart rather than collapsed into one,
/// because which of them is filled is what says whether this frame is a
/// request, a notification or an answer to something this server asked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Message {
    /// What the caller labelled it with, if anything.
    pub id: Option<RequestId>,
    /// The method named, empty when the frame is an answer rather than an ask.
    pub method: String,
    /// The parameters, present on a request or a notification.
    pub params: Option<serde_json::Value>,
    /// The result, present on a successful answer.
    pub result: Option<serde_json::Value>,
    /// The error, present on a failed answer.
    pub error: Option<serde_json::Value>,
}

impl Message {
    /// Whether this frame answers something rather than asking for something.
    ///
    /// An answer names no method, carries the id of what it answers, and says
    /// either how it went well or how it went badly.
    #[must_use]
    pub fn is_response(&self) -> bool {
        self.method.is_empty() && self.id.is_some() && (self.result.is_some() || self.error.is_some())
    }
}

/// What a failed answer says went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    /// One of [`error_code`].
    pub code: i64,
    /// What to tell the person reading the client's logs.
    pub message: String,
    /// What a client can act on without parsing [`Self::message`].
    pub data: Option<ErrorData>,
}

/// The typed `data` member of a failed answer.
///
/// One variant per thing a client can do differently, so a new kind of
/// failure cannot be squeezed into a shape whose fields mean something else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorData {
    /// A well-formed choice the selected model does not offer.
    Capability(CapabilityRejection),
    /// The session store could not take the session.
    SessionStore(SessionStoreFailure),
    /// The ID the client asked about.
    SessionNotFound(String),
    /// No revision the agent can settle on is at or below the client's offer.
    UnsupportedProtocolVersion(UnsupportedProtocolVersionError),
    /// The model provider failed the turn, which the model did not refuse.
    ProviderFailure(ProviderFailure),
    /// A dispatched host call with no confirmed result.
    ToolOutcomeUnknown {
        /// The call to reconcile against the host's records.
        tool_call_id: String,
        /// Ordered call outcomes with no arguments or results.
        batches: serde_json::Value,
    },
    /// The original failure and the hosted turn's reconciliation metadata.
    Hosted(serde_json::Value),
    /// Data an earlier answer carried, repeated as it was to a retry of it.
    Replayed(serde_json::Value),
}

impl ErrorData {
    /// Writes this as the JSON value of an error's `data` member.
    pub(crate) fn render(&self, out: &mut String) {
        match self {
            Self::Capability(rejection) => rejection.render(out),
            Self::SessionStore(failure) => failure.render(out),
            Self::SessionNotFound(id) => {
                let _ = write!(out, "{{\"sessionId\":{}}}", render_json_string(id));
            }
            Self::ProviderFailure(failure) => failure.render(out),
            Self::ToolOutcomeUnknown { tool_call_id, batches } => {
                let _ = write!(
                    out,
                    r#"{{"code":"TOOL_OUTCOME_UNKNOWN","toolBatches":{batches},"toolCallId":{}}}"#,
                    render_json_string(tool_call_id)
                );
            }
            Self::Hosted(value) | Self::Replayed(value) => out.push_str(&value.to_string()),
            Self::UnsupportedProtocolVersion(refusal) => {
                let supported: Vec<String> = refusal.supported.iter().map(u16::to_string).collect();
                let _ = write!(
                    out,
                    "{{\"requested\":{},\"supported\":[{}]}}",
                    refusal.requested,
                    supported.join(",")
                );
            }
        }
    }

    /// This as the JSON value of an error's `data` member.
    #[must_use]
    pub fn to_value(&self) -> serde_json::Value {
        let mut out = String::new();
        self.render(&mut out);
        serde_json::from_str(&out).unwrap_or(serde_json::Value::Null)
    }
}

/// Why the session store could not take a session.
///
/// The `message` of the answer stays the same whichever of these it was, so a
/// client that matched on it keeps working; this is what says which one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStoreFailure {
    /// The host granted no session store, or the one it granted did not answer.
    ///
    /// The store interface answers a denied capability the same way it answers
    /// an outage, so the two cannot be told apart here.
    Unavailable,
    /// The session is larger than the store will carry.
    TooLarge,
    /// Something else replaced the session since it was read.
    RevisionConflict,
    /// The store answered with something that is not a session.
    Malformed,
}

impl SessionStoreFailure {
    const fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "SESSION_STORE_UNAVAILABLE",
            Self::TooLarge => "SESSION_TOO_LARGE",
            Self::RevisionConflict => "SESSION_REVISION_CONFLICT",
            Self::Malformed => "SESSION_STORE_MALFORMED",
        }
    }

    const fn reason(self) -> &'static str {
        match self {
            Self::Unavailable => "no session store is available: the host granted none, or it did not answer",
            Self::TooLarge => "the session is larger than the session store will carry",
            Self::RevisionConflict => "the session was changed by someone else since it was read",
            Self::Malformed => "the session store answered with something that is not a session",
        }
    }

    fn render(self, out: &mut String) {
        render_code_and_reason(self.code(), self.reason(), out);
    }
}

/// Writes the `{"code":…,"reason":…}` data a coded failure carries.
fn render_code_and_reason(code: &str, reason: &str, out: &mut String) {
    out.push_str("{\"code\":");
    out.push_str(&render_json_string(code));
    out.push_str(",\"reason\":");
    out.push_str(&render_json_string(reason));
    out.push('}');
}

/// How the model provider failed a turn.
///
/// A turn the provider could not serve is not one the model refused: a client
/// can retry this or move the work elsewhere, where a refusal it should not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFailure {
    /// The configured route rejected the model request.
    InvalidRequest,
    /// The route declined the request due to throttling.
    RateLimited,
    /// The account ran out of credit or reached a spend cap.
    QuotaExhausted,
    /// The model request exceeded its deadline.
    Timeout,
    /// The request could not reach the route.
    ConnectionFailed,
    /// The route may already have served the request.
    OutcomeUnknown,
    /// The full conversation exceeded the model's capacity.
    ContextCapacityExceeded,
    /// The provider answered with an HTTP status the turn could not go on from.
    HttpError,
    /// The provider reported a failure of its own.
    ProviderError,
    /// The answer stopped arriving partway through.
    StreamInterrupted,
    /// Retries kept failing at the same point, so recovery stopped.
    RecoveryStalled,
}

impl ProviderFailure {
    /// The code a client matches on.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "PROVIDER_INVALID_REQUEST",
            Self::RateLimited => "PROVIDER_RATE_LIMITED",
            Self::QuotaExhausted => "PROVIDER_QUOTA_EXHAUSTED",
            Self::Timeout => "PROVIDER_TIMEOUT",
            Self::ConnectionFailed => "PROVIDER_CONNECTION_FAILED",
            Self::OutcomeUnknown => "PROVIDER_OUTCOME_UNKNOWN",
            Self::ContextCapacityExceeded => "CONTEXT_CAPACITY_EXCEEDED",
            Self::HttpError => "PROVIDER_HTTP_ERROR",
            Self::ProviderError => "PROVIDER_ERROR",
            Self::StreamInterrupted => "PROVIDER_STREAM_INTERRUPTED",
            Self::RecoveryStalled => "PROVIDER_RECOVERY_STALLED",
        }
    }

    /// The same failure in words, without the provider's own message.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::InvalidRequest => "the model provider rejected the supplied request",
            Self::RateLimited => "the model provider rate limited the request",
            Self::QuotaExhausted => "the model provider account exhausted its quota",
            Self::Timeout => "the request timed out and may already have been served",
            Self::ConnectionFailed => "the request did not reach the model provider",
            Self::OutcomeUnknown => "the request may already have been served",
            Self::ContextCapacityExceeded => "the conversation exceeds the model context window",
            Self::HttpError => "the model provider answered with an HTTP error the turn could not go on from",
            Self::ProviderError => "the model provider reported a failure of its own",
            Self::StreamInterrupted => "the model provider's answer stopped arriving partway through",
            Self::RecoveryStalled => "retries against the model provider kept failing at the same point",
        }
    }

    fn render(self, out: &mut String) {
        render_code_and_reason(self.code(), self.reason(), out);
    }
}

impl RpcError {
    pub(crate) fn with_hosted(mut self, meta: serde_json::Value) -> Self {
        let serde_json::Value::Object(mut fields) = meta else {
            return self;
        };
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "toolBatches" | "receivedMessageIds" | "pendingMessageIds" | "calls" | "omittedHistoryMessages"
            )
        });
        let mut data = self.data.as_ref().map_or_else(
            || serde_json::Value::Object(serde_json::Map::new()),
            ErrorData::to_value,
        );
        if !data.is_object() {
            return self;
        }
        if data["code"] == "TOOL_OUTCOME_UNKNOWN" {
            fields.remove("toolBatches");
        }
        if !fields.is_empty() {
            if let Some(hosted) = data["hosted"].as_object_mut() {
                hosted.extend(fields);
            } else {
                data["hosted"] = serde_json::Value::Object(fields);
            }
        }
        // Never present a partial list of actions or corrections as a complete one.
        let fits = |value: &serde_json::Value| {
            serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() + 1024 <= FRAME_RESOURCE_BYTE_LIMIT)
        };
        if !fits(&data) {
            data["hosted"]["metadataUnavailable"] = "frame_limit".into();
            for keys in [&["calls"][..], &["receivedMessageIds", "pendingMessageIds"]] {
                if let Some(hosted) = data["hosted"].as_object_mut() {
                    for key in keys {
                        hosted.remove(*key);
                    }
                }
                if fits(&data) {
                    break;
                }
            }
            if !fits(&data) {
                if let Some(hosted) = data["hosted"].as_object_mut() {
                    hosted.remove("toolBatches");
                }
                if let Some(object) = data.as_object_mut() {
                    object.remove("toolBatches");
                }
            }
        } else if data.get("hosted").is_none() {
            return self;
        }
        self.data = Some(ErrorData::Hosted(data));
        self
    }

    /// A turn the model provider failed, saying which way.
    #[must_use]
    pub fn provider_failure(failure: ProviderFailure) -> Self {
        Self {
            code: error_code::INTERNAL_ERROR,
            message: format!("The turn could not complete: {}.", failure.reason()),
            data: Some(ErrorData::ProviderFailure(failure)),
        }
    }

    /// An error with nothing typed beyond its code and message.
    #[must_use]
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// A well-formed choice the selected model does not offer.
    #[must_use]
    pub fn unsupported(message: impl Into<String>, rejection: CapabilityRejection) -> Self {
        Self {
            code: error_code::INVALID_PARAMS,
            message: message.into(),
            data: Some(ErrorData::Capability(rejection)),
        }
    }

    /// The answer to an `initialize` that offered a revision below every one
    /// the agent can settle on, naming the ones it could have.
    #[must_use]
    pub fn unsupported_protocol_version(refusal: UnsupportedProtocolVersionError) -> Self {
        Self {
            code: error_code::UNSUPPORTED_PROTOCOL_VERSION,
            message: refusal.to_string(),
            data: Some(ErrorData::UnsupportedProtocolVersion(refusal)),
        }
    }

    /// An internal error caused by the session store, saying which way it failed.
    #[must_use]
    pub fn session_store(message: impl Into<String>, failure: SessionStoreFailure) -> Self {
        Self {
            code: error_code::INTERNAL_ERROR,
            message: message.into(),
            data: Some(ErrorData::SessionStore(failure)),
        }
    }
}

/// A model setting the selected model does not offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelCapability {
    /// A reasoning-effort level.
    Effort,
    /// The capability-supported Fast selector.
    Fast,
    /// The host-admitted paid latency selector.
    Ultrafast,
}

impl ModelCapability {
    const fn code(self) -> &'static str {
        match self {
            Self::Effort => "MODEL_UNSUPPORTED_EFFORT",
            Self::Fast => "MODEL_UNSUPPORTED_FAST",
            Self::Ultrafast => "MODEL_UNSUPPORTED_ULTRAFAST",
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Effort => "effort",
            Self::Fast => "fast",
            Self::Ultrafast => "ultrafast",
        }
    }
}

/// Which model refused which setting, so a client can recover without
/// matching on prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityRejection {
    /// The model that refused.
    pub model: trogonai_harness_types::ModelId,
    /// What it refused.
    pub capability: ModelCapability,
}

impl CapabilityRejection {
    fn render(&self, out: &mut String) {
        out.push_str("{\"code\":");
        out.push_str(&render_json_string(self.capability.code()));
        out.push_str(",\"model\":");
        out.push_str(&render_json_string(self.model.as_str()));
        out.push_str(",\"capability\":");
        out.push_str(&render_json_string(self.capability.name()));
        out.push('}');
    }
}

/// Why a frame could not be read as a JSON-RPC message.
///
/// The two cases carry different codes back to the caller, so they stay
/// separate rather than collapsing into one "bad frame".
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseFailureError {
    /// The bytes were not JSON at all.
    #[error("the frame was not JSON")]
    NotJson,
    /// The bytes were JSON, but not a shape this protocol has a meaning for.
    #[error("the frame was JSON but not a JSON-RPC message")]
    NotAMessage,
}

/// The name this type had before the `Error` suffix.
pub type ParseFailure = ParseFailureError;

impl ParseFailureError {
    /// The code this failure is reported to the caller under.
    #[must_use]
    pub const fn code(self) -> i64 {
        match self {
            Self::NotJson => error_code::PARSE_ERROR,
            Self::NotAMessage => error_code::INVALID_REQUEST,
        }
    }
}

/// Reads one frame's bytes as a message.
///
/// # Errors
///
/// Returns [`ParseFailureError::NotJson`] when the bytes do not parse, and
/// [`ParseFailureError::NotAMessage`] when they parse but describe neither an ask
/// nor an answer: an id that is not a number, a string or null; a method that
/// is not a string; both a result and an error at once; a method alongside
/// either of those; or neither a method nor a complete answer.
pub fn parse_message(frame: &[u8]) -> Result<Message, ParseFailureError> {
    let root: serde_json::Value = serde_json::from_slice(frame).map_err(|_| ParseFailureError::NotJson)?;
    let serde_json::Value::Object(fields) = root else {
        return Err(ParseFailureError::NotAMessage);
    };

    let mut message = Message::default();

    if let Some(id) = fields.get("id") {
        message.id = Some(match id {
            serde_json::Value::Number(number) => {
                RequestId::Integer(number.as_i64().ok_or(ParseFailureError::NotAMessage)?)
            }
            serde_json::Value::String(text) => RequestId::Text(text.clone()),
            serde_json::Value::Null => RequestId::Null,
            _ => return Err(ParseFailureError::NotAMessage),
        });
    }

    if let Some(method) = fields.get("method") {
        let serde_json::Value::String(name) = method else {
            return Err(ParseFailureError::NotAMessage);
        };
        message.method.clone_from(name);
    }

    message.params = fields.get("params").cloned();
    message.result = fields.get("result").cloned();
    message.error = fields.get("error").cloned();

    if message.result.is_some() && message.error.is_some() {
        return Err(ParseFailureError::NotAMessage);
    }
    if !message.method.is_empty() && (message.result.is_some() || message.error.is_some()) {
        return Err(ParseFailureError::NotAMessage);
    }
    if message.method.is_empty() && !message.is_response() {
        return Err(ParseFailureError::NotAMessage);
    }

    Ok(message)
}

/// One rendered frame's worth of JSON, newline included.
fn render_json_string(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

/// What a frame is handed to once it is rendered.
///
/// Here there is only the sink, because a caller that wants stdout has one that writes there,
/// and a test that wants the bytes has one that keeps them.
pub trait FrameSink: Send {
    /// Sends one whole frame, newline included.
    ///
    /// # Errors
    ///
    /// Returns whatever the underlying transport said, as text, when the frame
    /// could not be delivered.
    fn send(&mut self, frame: &str) -> Result<(), String>;
}

impl<S: FrameSink + ?Sized> FrameSink for Box<S> {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        (**self).send(frame)
    }
}

/// One outbound frame, before it is rendered.
///
/// The four shapes are kept as one type so that rendering and delivery happen
/// in one place: a frame reaches the sink whole or not at all, because a
/// partly written frame is an unterminated line the client will hang on.
enum Frame<'a> {
    /// An answer that succeeded.
    Response {
        id: Option<&'a RequestId>,
        result: &'a serde_json::Value,
    },
    /// An answer that failed.
    ErrorResponse {
        id: Option<&'a RequestId>,
        error: &'a RpcError,
    },
    /// Something the client did not ask about.
    Notification {
        method: &'a str,
        params: &'a serde_json::Value,
    },
    /// Something this server is asking the client for.
    Request {
        id: &'a RequestId,
        method: &'a str,
        params: &'a serde_json::Value,
    },
}

impl Frame<'_> {
    /// The frame as it goes on the wire, newline included.
    fn render(&self) -> String {
        let mut out = String::from("{\"jsonrpc\":\"2.0\"");
        match self {
            Self::Response { id, result } => {
                out.push_str(",\"id\":");
                RequestId::render(*id, &mut out);
                out.push_str(",\"result\":");
                out.push_str(&result.to_string());
            }
            Self::ErrorResponse { id, error } => {
                out.push_str(",\"id\":");
                RequestId::render(*id, &mut out);
                out.push_str(",\"error\":{\"code\":");
                let _ = write!(out, "{}", error.code);
                out.push_str(",\"message\":");
                out.push_str(&render_json_string(&error.message));
                if let Some(data) = &error.data {
                    out.push_str(",\"data\":");
                    data.render(&mut out);
                }
                out.push('}');
            }
            Self::Notification { method, params } => {
                out.push_str(",\"method\":");
                out.push_str(&render_json_string(method));
                out.push_str(",\"params\":");
                out.push_str(&params.to_string());
            }
            Self::Request { id, method, params } => {
                out.push_str(",\"id\":");
                RequestId::render(Some(id), &mut out);
                out.push_str(",\"method\":");
                out.push_str(&render_json_string(method));
                out.push_str(",\"params\":");
                out.push_str(&params.to_string());
            }
        }
        out.push_str("}\n");
        out
    }
}

/// Renders outbound frames and hands each to a sink in one piece.
#[derive(Debug)]
pub struct Writer<S> {
    sink: S,
}

impl<S: FrameSink> Writer<S> {
    /// A writer over the given sink.
    pub const fn new(sink: S) -> Self {
        Self { sink }
    }

    /// The sink back, for a caller that owns it after the writer is done.
    pub fn into_sink(self) -> S {
        self.sink
    }

    /// Answers a request that succeeded.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the frame could not be delivered.
    pub fn write_response(&mut self, id: Option<&RequestId>, result: &serde_json::Value) -> Result<(), String> {
        self.write_frame(&Frame::Response { id, result })
    }

    /// Answers a request that failed.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the frame could not be delivered.
    pub fn write_error(&mut self, id: Option<&RequestId>, error: &RpcError) -> Result<(), String> {
        self.write_frame(&Frame::ErrorResponse { id, error })
    }

    /// Tells the client something it did not ask about.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the frame could not be delivered.
    pub fn write_notification(&mut self, method: &str, params: &serde_json::Value) -> Result<(), String> {
        self.write_frame(&Frame::Notification { method, params })
    }

    /// Asks the client for something and expects an answer under this id.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the frame could not be delivered.
    pub fn write_request(&mut self, id: &RequestId, method: &str, params: &serde_json::Value) -> Result<(), String> {
        self.write_frame(&Frame::Request { id, method, params })
    }

    /// Renders one frame and delivers it.
    fn write_frame(&mut self, frame: &Frame<'_>) -> Result<(), String> {
        self.sink.send(&frame.render())
    }
}

/// Where a reader's bytes come from.
///
/// A read of zero bytes means the far end is done, which is how the reader
/// tells end of input from a frame that has not finished arriving.
pub trait ByteSource {
    /// Fills as much of `destination` as is available, returning how much.
    fn read(&mut self, destination: &mut [u8]) -> usize;
}

impl<S: ByteSource + ?Sized> ByteSource for Box<S> {
    fn read(&mut self, destination: &mut [u8]) -> usize {
        (**self).read(destination)
    }
}

/// An asynchronously delivered byte stream.
///
/// Component Model streams suspend while the host has no bytes ready. Keeping
/// that wait explicit lets a WASI 0.3 guest use native component async without
/// pretending that a synchronous import blocked the whole WebAssembly stack.
#[async_trait(?Send)]
pub trait AsyncByteSource {
    /// Fills as much of `destination` as is available, returning how much.
    ///
    /// A result of zero means the far end has closed.
    async fn read(&mut self, destination: &mut [u8]) -> usize;
}

#[async_trait(?Send)]
impl<S: AsyncByteSource + ?Sized> AsyncByteSource for Box<S> {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        (**self).read(destination).await
    }
}

/// What one attempt to read a frame produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineRead {
    /// A frame, without its newline.
    Line(Vec<u8>),
    /// A frame too large to hold, drained up to its newline and discarded.
    Overflow,
}

mod constants;
use constants::BUFFER_BYTES;
pub use constants::FRAME_RESOURCE_BYTE_LIMIT;

/// Reads newline-delimited frames out of a byte source.
#[derive(Debug)]
pub struct Reader<S> {
    source: S,
    buf: Box<[u8; BUFFER_BYTES]>,
    pos: usize,
    len: usize,
}

impl<S: ByteSource> Reader<S> {
    /// The next frame, or `None` once the source is done.
    ///
    /// Empty lines are skipped rather than returned, so a client that pads its
    /// frames with blank lines is read the same as one that does not.
    pub fn read_line(&mut self) -> Option<LineRead> {
        self.read_line_with_limit(FRAME_RESOURCE_BYTE_LIMIT)
    }

    /// The same, against a caller-chosen limit, which is what the tests vary.
    fn read_line_with_limit(&mut self, resource_byte_limit: usize) -> Option<LineRead> {
        let mut line: Vec<u8> = Vec::new();
        let mut overflow = false;

        loop {
            if let Some(frame) = self.consume_buffered(&mut line, &mut overflow, resource_byte_limit) {
                return Some(frame);
            }
            self.pos = 0;
            self.len = self.source.read(&mut self.buf[..]);
            if self.len == 0 {
                return overflow.then_some(LineRead::Overflow);
            }
        }
    }
}

impl<S: AsyncByteSource> Reader<S> {
    /// The next asynchronously delivered frame, or `None` once the source is done.
    ///
    /// The framing and resource limit are identical to [`Reader::read_line`];
    /// only the refill operation can suspend.
    pub async fn read_line_async(&mut self) -> Option<LineRead> {
        let mut line: Vec<u8> = Vec::new();
        let mut overflow = false;

        loop {
            if let Some(frame) = self.consume_buffered(&mut line, &mut overflow, FRAME_RESOURCE_BYTE_LIMIT) {
                return Some(frame);
            }
            self.pos = 0;
            self.len = self.source.read(&mut self.buf[..]).await;
            if self.len == 0 {
                return overflow.then_some(LineRead::Overflow);
            }
        }
    }
}

impl<S> Reader<S> {
    /// A reader over the given source.
    pub fn new(source: S) -> Self {
        Self {
            source,
            buf: Box::new([0; BUFFER_BYTES]),
            pos: 0,
            len: 0,
        }
    }

    /// Consumes all complete information already in `buf`, returning only
    /// when a frame ends or another source read is required.
    fn consume_buffered(
        &mut self,
        line: &mut Vec<u8>,
        overflow: &mut bool,
        resource_byte_limit: usize,
    ) -> Option<LineRead> {
        loop {
            if let Some(newline) = self.find_newline() {
                if !*overflow && !append_frame_chunk(line, &self.buf[self.pos..self.pos + newline], resource_byte_limit)
                {
                    *overflow = true;
                    line.clear();
                }
                self.pos += newline + 1;
                if *overflow {
                    return Some(LineRead::Overflow);
                }
                if line.is_empty() {
                    continue;
                }
                return Some(LineRead::Line(std::mem::take(line)));
            }

            if !*overflow
                && self.pos < self.len
                && !append_frame_chunk(line, &self.buf[self.pos..self.len], resource_byte_limit)
            {
                *overflow = true;
                line.clear();
            }
            self.pos = self.len;
            return None;
        }
    }

    /// Where the next newline sits in what has been read but not consumed.
    fn find_newline(&self) -> Option<usize> {
        self.buf[self.pos..self.len].iter().position(|byte| *byte == b'\n')
    }
}

/// Adds a chunk to a frame under assembly, or reports that it would not fit.
fn append_frame_chunk(line: &mut Vec<u8>, chunk: &[u8], resource_byte_limit: usize) -> bool {
    let Some(next_len) = line.len().checked_add(chunk.len()) else {
        return false;
    };
    if next_len > resource_byte_limit {
        return false;
    }
    line.extend_from_slice(chunk);
    true
}

#[cfg(test)]
mod tests;
