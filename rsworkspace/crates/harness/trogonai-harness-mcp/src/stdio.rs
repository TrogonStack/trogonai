//! Reading what an MCP server said down its stdout pipe.
//!
//! The dispatcher that owns the pipe, the pending-request table and the bounded
//! write is in [`crate::stdio_dispatcher`], which is everything here that needs
//! a child process to be talking to.

use std::time::Duration;

use serde_json::Value;

use trogonai_harness_host::Clock;

use trogonai_harness_jsonrpc::{ClassifyError, FrameReadError, Message};

use crate::contract::Progress;
use crate::operation_control::DeadlineGate;

pub use trogonai_harness_jsonrpc::{ConnectionState, Deadline, ResponseId, WritePhase};

mod constants;
pub use constants::{
    CANCELLATION_WRITE_TIMEOUT, IMMEDIATE_DRAIN, REQUEST_POLL, SERVER_REQUEST_WRITE_TIMEOUT, SHUTDOWN_GRACE,
    TERMINATION_GRACE,
};

/// Why a frame off the pipe could not be understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum FrameError {
    /// It is not a JSON-RPC message this transport knows what to do with.
    #[error("the frame is not a JSON-RPC message this transport understands")]
    InvalidJson,
    /// It says it is progress, but not whose progress or how much.
    #[error("the progress notification does not say what it is progress on")]
    InvalidProgress,
    /// It answers a request, with an id no request could have been given.
    #[error("the response id is not one this transport could have issued")]
    UnsupportedResponseId,
    /// The bytes that should say how long the frame is do not.
    #[error("the frame header is malformed")]
    MalformedHeader,
}

/// What a request over an MCP transport can fail with.
///
/// [`name`]: RequestError::name
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RequestError {
    /// The connection to the server is gone.
    #[error("the connection to the MCP server is closed")]
    ConnectionClosed,
    /// The request ran out of the time it was given.
    #[error("the MCP request ran out of time")]
    TimedOut,
    /// Somebody asked for the request to stop.
    #[error("the MCP request was cancelled")]
    Cancelled,
    /// The subscription never reached the pending table.
    #[error("the subscription request was never registered")]
    SubscriptionNotRegistered,
    /// It reached the table, but its bytes never reached the server.
    #[error("the subscription request was registered but never committed")]
    SubscriptionNotCommitted,
    /// The write stopped partway, so the server has half a frame.
    #[error("the write that was carrying the request was interrupted")]
    WriteInterrupted,
    /// Something already holds the one notification sink this connection has.
    #[error("this connection already has a notification sink")]
    NotificationSinkExists,
    /// Every request id this connection could issue has been issued.
    #[error("this connection has no request ids left")]
    RequestIdExhausted,
    /// A frame arrived larger than this connection agreed to read.
    #[error("the server sent a frame larger than the agreed limit")]
    ResponseFrameTooLarge,
    /// The pipe ended in the middle of a frame.
    #[error("the server's pipe ended partway through a frame")]
    IncompleteBody,
    /// This build has no way to talk to a stdio server.
    #[error("this build cannot talk to a stdio MCP server")]
    TransportUnavailable,
    /// There is no server process to talk to.
    #[error("the MCP server process was never started")]
    ProcessNotStarted,
    /// The process has no stdin to write to.
    #[error("the MCP server process has no stdin")]
    StdinClosed,
    /// The process has no stdout to read from.
    #[error("the MCP server process has no stdout")]
    StdoutClosed,
    /// Two requests were issued under the same id.
    #[error("this connection already has a request under that id")]
    DuplicateRequestId,
    /// The server gave up on a request it had accepted.
    #[error("the MCP server cancelled the request")]
    RequestCancelled,
    /// Whoever was watching the answers refused this one.
    ///
    /// [`crate::contract::ResponseObserver`] carries its failure as an associated type, so a
    /// dispatcher holding one behind a reference has already lost the type, and this error is
    /// [`Copy`] like every other one here; the refusal is therefore named rather than carried.
    #[error("the response observer refused the answer")]
    ObserverRefused,
    /// Whoever decides when bytes may be published said not yet.
    #[error("the transport precommit refused the write")]
    PrecommitRefused,
    /// A frame arrived that could not be understood.
    #[error("{0}")]
    Frame(#[from] FrameError),
}

impl RequestError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ConnectionClosed => "McpConnectionClosed",
            Self::TimedOut => "McpRequestTimedOut",
            Self::Cancelled => "Cancelled",
            Self::SubscriptionNotRegistered => "McpSubscriptionNotRegistered",
            Self::SubscriptionNotCommitted => "McpSubscriptionNotCommitted",
            Self::WriteInterrupted => "McpWriteInterrupted",
            Self::NotificationSinkExists => "McpNotificationSinkExists",
            Self::RequestIdExhausted => "McpRequestIdExhausted",
            Self::ResponseFrameTooLarge => "McpResponseFrameTooLarge",
            Self::IncompleteBody => "McpIncompleteBody",
            Self::TransportUnavailable => "McpTransportUnavailable",
            Self::ProcessNotStarted => "McpProcessNotStarted",
            Self::StdinClosed => "McpStdinClosed",
            Self::StdoutClosed => "McpStdoutClosed",
            Self::DuplicateRequestId => "McpDuplicateRequestId",
            Self::RequestCancelled => "McpRequestCancelled",
            Self::ObserverRefused => "McpResponseObserverRefused",
            Self::PrecommitRefused => "McpPrecommitRefused",
            Self::Frame(FrameError::InvalidJson) => "McpInvalidJson",
            Self::Frame(FrameError::InvalidProgress) => "McpInvalidProgress",
            Self::Frame(FrameError::UnsupportedResponseId) => "McpUnsupportedResponseId",
            Self::Frame(FrameError::MalformedHeader) => "McpMalformedFrameHeader",
        }
    }
}

/// What a request is for, which decides how patiently it is treated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RequestPurpose {
    /// One question with one answer.
    #[default]
    Ordinary,
    /// A request that establishes a subscription somebody else will wait on.
    Subscription,
}

/// How far a request has got, for whoever is waiting on it rather than on its
/// answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Readiness {
    /// It exists and nothing has happened to it.
    #[default]
    Spawned,
    /// It is in the pending table, so an answer to it will find its way back.
    Registered,
    /// Its bytes reached the server.
    Committed,
    /// It failed, and the failure is kept.
    Failed,
    /// The connection stopped underneath it.
    Stopped,
}

/// The half of a request that somebody other than its caller waits on.
///
/// A subscription request does not finish until the server has something to say, which may be
/// much later than the moment the subscription is established, so whoever asked for it waits on
/// this rather than on the request.
///
/// Every transition is one-way out of [`Readiness::Spawned`] or
/// [`Readiness::Registered`], and a request that has already reached a terminal
/// state keeps the first one it reached: a failure that arrives after the
/// commit does not turn a committed subscription back into a broken one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RequestReadiness {
    state: Readiness,
    failure: Option<RequestError>,
}

impl RequestReadiness {
    /// A request that has just been spawned.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: Readiness::Spawned,
            failure: None,
        }
    }

    /// How far it has got.
    #[must_use]
    pub const fn current(&self) -> Readiness {
        self.state
    }

    /// Records that the request is in the pending table.
    pub const fn mark_registered(&mut self) {
        if matches!(self.state, Readiness::Spawned) {
            self.state = Readiness::Registered;
        }
    }

    /// Records that the request's bytes reached the server.
    pub const fn mark_committed(&mut self) {
        if self.is_open() {
            self.state = Readiness::Committed;
        }
    }

    /// Records that the request failed, keeping why.
    pub const fn mark_failed(&mut self, error: RequestError) {
        if self.is_open() {
            self.failure = Some(error);
            self.state = Readiness::Failed;
        }
    }

    /// Records that the connection stopped before the request got anywhere.
    pub const fn mark_stopped(&mut self) {
        if self.is_open() {
            self.state = Readiness::Stopped;
        }
    }

    /// Whether the request reached the pending table.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError`] when it never got there, or got there and then
    /// failed or was stopped.
    pub const fn registered(&self) -> Result<(), RequestError> {
        self.outcome(true)
    }

    /// Whether the request's bytes reached the server.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError`] when they did not, including
    /// [`RequestError::SubscriptionNotCommitted`] for a request that reached
    /// the pending table and stopped there.
    pub const fn committed(&self) -> Result<(), RequestError> {
        self.outcome(false)
    }

    const fn outcome(&self, registered_is_ready: bool) -> Result<(), RequestError> {
        match self.state {
            Readiness::Registered => {
                if registered_is_ready {
                    Ok(())
                } else {
                    Err(RequestError::SubscriptionNotCommitted)
                }
            }
            Readiness::Committed => Ok(()),
            Readiness::Failed => match self.failure {
                Some(error) => Err(error),
                None => Err(RequestError::ConnectionClosed),
            },
            Readiness::Stopped => Err(RequestError::ConnectionClosed),
            Readiness::Spawned => Err(RequestError::SubscriptionNotRegistered),
        }
    }

    const fn is_open(&self) -> bool {
        matches!(self.state, Readiness::Spawned | Readiness::Registered)
    }
}

/// Whether a request has run out of the time it was given.
///
/// A request under a [`DeadlineGate`] asks the gate rather than the clock,
/// because the gate is what an operation that paused for a question moves: the
/// request's own deadline was set before anybody knew there would be a pause.
#[must_use]
pub fn request_deadline_expired(clock: &dyn Clock, deadline: Deadline, gate: Option<&DeadlineGate>) -> bool {
    match gate {
        None => deadline.expired(clock),
        Some(gate) => gate.expired(elapsed_millis(clock)),
    }
}

/// How long this process has been awake, in milliseconds.
///
/// Here the clock is handed in, so a caller that has one reading already does not take a second
/// one that disagrees with it.
#[must_use]
pub fn elapsed_millis(clock: &dyn Clock) -> i64 {
    i64::try_from(clock.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// The same reading where what is being timed cannot be older than the clock.
///
/// A [`Duration`] cannot be negative, so only the upper end can be reached here.
#[must_use]
pub fn elapsed_millis_since_start(clock: &dyn Clock) -> u64 {
    u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// What one bounded write came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WriteOutcome {
    /// How far the bytes got.
    pub phase: WritePhase,
    /// Whether the write itself succeeded.
    pub result: Result<(), RequestError>,
}

/// What a request owner learned from its own write before it started waiting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WriteControl {
    /// The write said nothing about how the wait should end.
    #[default]
    None,
    /// Somebody asked for the request to stop while it was being written.
    Cancelled,
    /// The write ran out of time, so the request has too.
    TimedOut,
}

/// Which request a progress report belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProgressToken<'frame> {
    /// The token this transport issues.
    Integer(u64),
    /// A token the server chose for itself.
    Text(&'frame str),
}

/// One progress report and the request it is about.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressEvent<'frame> {
    /// Whose progress this is.
    pub token: ProgressToken<'frame>,
    /// How far along it has got.
    pub value: Progress,
}

/// What one frame off the server's pipe turned out to be.
#[derive(Clone, Debug, PartialEq)]
pub enum Inbound<'frame> {
    /// An answer to a request somebody is waiting on.
    Response(ResponseId<'frame>),
    /// Something the server wanted to say, named by its method.
    Notification(&'frame str),
    /// The server telling us it has given up on a request of its own.
    Cancelled(u64),
    /// How far along a request still in flight has got.
    Progress(ProgressEvent<'frame>),
    /// A request the server is putting to us.
    Request {
        /// What the answer has to be addressed to.
        id: &'frame Value,
        /// What is being asked.
        method: &'frame str,
    },
}

/// Decides what one parsed frame off the server's pipe is.
///
/// The order the questions are asked in is the whole of it: a frame carrying
/// both a method and an id is a request being put to us, never a response, and
/// a progress notification that cannot say whose progress it is fails rather
/// than passing as an ordinary notification.
///
/// # Errors
///
/// Returns [`FrameError`] when the frame is not an object, is not a JSON-RPC
/// response envelope when it claims to be one, carries an id nothing could have
/// issued, or claims progress it cannot describe.
pub fn classify_inbound(value: &Value) -> Result<Inbound<'_>, FrameError> {
    match trogonai_harness_jsonrpc::classify(value)? {
        Message::Request { id, method } => Ok(Inbound::Request { id, method }),
        Message::Notification {
            method: "notifications/progress",
            params,
        } => {
            let params = params.ok_or(FrameError::InvalidProgress)?;
            Ok(Inbound::Progress(parse_progress(params)?))
        }
        Message::Notification { method, params } => {
            if method == "notifications/cancelled"
                && let Some(request_id) = parse_cancelled_request_id(params)
            {
                return Ok(Inbound::Cancelled(request_id));
            }
            Ok(Inbound::Notification(method))
        }
        Message::Response(id) => Ok(Inbound::Response(id)),
    }
}

impl From<ClassifyError> for FrameError {
    fn from(error: ClassifyError) -> Self {
        match error {
            ClassifyError::NotAMessage => Self::InvalidJson,
            ClassifyError::UnsupportedResponseId => Self::UnsupportedResponseId,
        }
    }
}

impl From<FrameReadError> for RequestError {
    /// The newline framing MCP uses never has a header to be malformed; the arm
    /// keeps its own name so a framing that does is not reported as bad JSON.
    fn from(error: FrameReadError) -> Self {
        match error {
            FrameReadError::TooLarge => Self::ResponseFrameTooLarge,
            FrameReadError::OutputFailed => Self::StdoutClosed,
            FrameReadError::Closed => Self::ConnectionClosed,
            FrameReadError::Incomplete => Self::IncompleteBody,
            FrameReadError::MalformedHeader => Self::Frame(FrameError::MalformedHeader),
        }
    }
}

/// Reads the request id out of a cancellation the server sent.
///
/// Answers `None` for anything malformed rather than failing, because a
/// cancellation nobody can match is still a notification worth passing on.
#[must_use]
pub fn parse_cancelled_request_id(params: Option<&Value>) -> Option<u64> {
    params?.as_object()?.get("requestId")?.as_u64()
}

/// Reads one progress notification's parameters.
///
/// # Errors
///
/// Returns [`FrameError::InvalidProgress`] when the parameters do not name a
/// token, do not carry a number to report, or carry a message that is not text.
pub fn parse_progress(value: &Value) -> Result<ProgressEvent<'_>, FrameError> {
    let object = value.as_object().ok_or(FrameError::InvalidProgress)?;
    let token_value = object.get("progressToken").ok_or(FrameError::InvalidProgress)?;
    let token = if let Some(number) = token_value.as_u64() {
        ProgressToken::Integer(number)
    } else if let Some(text) = token_value.as_str() {
        ProgressToken::Text(text)
    } else {
        return Err(FrameError::InvalidProgress);
    };
    let progress = json_number(object.get("progress").ok_or(FrameError::InvalidProgress)?)?;
    let total = match object.get("total") {
        Some(total) => Some(json_number(total)?),
        None => None,
    };
    let message = match object.get("message") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(FrameError::InvalidProgress),
        None => None,
    };
    Ok(ProgressEvent {
        token,
        value: Progress {
            progress,
            total,
            message,
        },
    })
}

/// Reads a JSON number a progress report is allowed to carry.
///
/// # Errors
///
/// Returns [`FrameError::InvalidProgress`] when the value is not a number.
pub fn json_number(value: &Value) -> Result<f64, FrameError> {
    value.as_f64().ok_or(FrameError::InvalidProgress)
}

/// Builds the notification that tells a server to stop working on a request.
///
/// The reason travels as JSON text, so a reason carrying a quote arrives as the
/// reason rather than as a broken frame.
#[must_use]
pub fn build_cancellation(request_id: u64, reason: &str) -> String {
    let reason = Value::String(reason.to_owned()).to_string();
    format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{{\"requestId\":{request_id},\"reason\":{reason}}}}}"
    )
}

#[cfg(test)]
mod tests;
