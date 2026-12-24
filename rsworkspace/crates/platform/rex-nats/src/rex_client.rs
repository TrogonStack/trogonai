//! The Rex control-plane boundary.
//!
//! The production implementation owns the Unix-socket WebSocket, the
//! hello/welcome handshake, request correlation, reconnect token custody, and
//! event sequence checks. The rest of the adapter depends only on this trait.

use std::path::PathBuf;
use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

/// Where one Rex server listens and which API revisions the adapter accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RexEndpoint {
    pub socket_path: PathBuf,
    pub api_revision: u32,
    pub api_min_revision: u32,
}

/// The identity and negotiated limits learned from the Rex handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RexConnection {
    pub host_id: String,
    pub rex_instance_id: String,
    pub api_revision: u32,
    pub max_message_bytes: usize,
}

/// A validated Rex wire method name, for example `session.view` or
/// `com.superlogical.terminal.format`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RexMethod(String);

impl RexMethod {
    pub fn new(value: impl Into<String>) -> Result<Self, RexMethodError> {
        let value = value.into();
        if value.is_empty() {
            return Err(RexMethodError::Empty);
        }
        if let Some(ch) = value
            .chars()
            .find(|ch| !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_')))
        {
            return Err(RexMethodError::InvalidCharacter(ch));
        }
        if value.starts_with('.') || value.ends_with('.') || value.contains("..") {
            return Err(RexMethodError::Malformed);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RexMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RexMethodError {
    #[error("Rex method name is empty")]
    Empty,
    #[error("Rex method name contains {0:?}")]
    InvalidCharacter(char),
    #[error("Rex method name has a leading, trailing, or doubled dot")]
    Malformed,
}

/// One Rex method call. The payload is the Rex JSON argument object.
#[derive(Clone, Debug, PartialEq)]
pub struct RexRequest {
    pub method: RexMethod,
    pub payload: serde_json::Value,
}

/// One successful Rex response. `seq` is the last event sequence queued before
/// the server started the request, and is required for snapshot stitching.
#[derive(Clone, Debug, PartialEq)]
pub struct RexReply {
    pub seq: u64,
    pub payload: serde_json::Value,
}

/// One raw Rex event envelope. Normalization into public events belongs to the
/// event pipeline, not to this transport boundary.
#[derive(Clone, Debug, PartialEq)]
pub struct RexEvent {
    pub seq: u64,
    pub payload: serde_json::Value,
}

/// A reconnect notification. Every reconnect starts a new state epoch because
/// Rex loses events and resets its sequence while disconnected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconnect {
    pub generation: u64,
    pub reason: String,
}

pub type RexEventStream = Pin<Box<dyn Stream<Item = Result<RexEvent, RexClientError>> + Send>>;
pub type ReconnectSignal = Pin<Box<dyn Stream<Item = Reconnect> + Send>>;

mod constants;
mod control;
mod keys;
mod methods;
pub(crate) mod params;

pub use control::RexControlClient;
pub use keys::{KeyLoweringError, lower_block_event, lower_key_stroke, lower_key_strokes};
pub(crate) use methods::send_keys_on_generation;
pub use methods::{
    AdapterRexMapping, RexAdapterMethod, SessionCreateRequest, SessionNewSplitRequest, SessionNewWindowRequest,
    TerminalBlobReadRequest, TerminalFormatRequest, TerminalWriteRequest, adapter_method_mappings,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RexClientError {
    #[error("Rex client is not implemented: {0}")]
    NotImplemented(&'static str),
    #[error("Rex control connection is not established")]
    NotConnected,
    #[error("Rex control connection changed before dispatch")]
    GenerationChanged,
    #[error("Rex connection timed out")]
    Timeout,
    #[error("Rex connection failed: {0}")]
    Connect(String),
    #[error("invalid Rex socket endpoint: {0}")]
    Endpoint(std::io::ErrorKind),
    #[error("Rex call failed: {0}")]
    Call(String),
    #[error("Rex call failed with code {code} (status {status})")]
    Rex { code: String, status: u16 },
    #[error("Rex protocol error: {0}")]
    Protocol(String),
    #[error("Rex request is {size} bytes, above the negotiated {max} byte limit")]
    MessageTooLarge { size: usize, max: usize },
    #[error("Rex event sequence discontinuity: expected {expected}, received {actual}")]
    EventSequence { expected: u64, actual: u64 },
    #[error("invalid SendKeys request: {0}")]
    KeyLowering(#[from] KeyLoweringError),
    #[error("Rex rejected key at index {index}: {source}")]
    KeyDelivery {
        index: usize,
        #[source]
        source: Box<RexClientError>,
    },
    #[error("Rex event stream ended")]
    EventStreamEnded,
}

impl RexClientError {
    /// Reports whether Rex answered that the target no longer exists, for
    /// example a session destroyed while the adapter was reading it.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Rex { code, status } if *status == 404 || code.ends_with("not_found"))
    }
}

/// The Rex control connection used by the adapter.
///
/// Implementations must preserve the response `seq` on every reply, emit raw
/// events in server order, and expose a reconnect signal whenever the control
/// connection is re-established. They must never log the reconnect token,
/// screen contents, or input text.
#[async_trait]
pub trait RexClient: Send + Sync {
    /// Opens the control connection and negotiates the API revision.
    async fn connect(&self) -> Result<RexConnection, RexClientError>;

    /// Calls one Rex method. No automatic retry is allowed for non-idempotent
    /// operations; a timeout leaves the effect unknown.
    async fn call(&self, request: RexRequest) -> Result<RexReply, RexClientError>;

    /// Select the command channel and verify the generation atomically. A client
    /// that cannot guarantee this must never forward a checked operation.
    async fn call_on_generation(&self, _generation: u64, _request: RexRequest) -> Result<RexReply, RexClientError> {
        Err(RexClientError::NotImplemented("generation-bound Rex calls"))
    }

    /// Subscribes to raw Rex events on the connected control stream.
    async fn subscribe_events(&self) -> Result<RexEventStream, RexClientError>;

    /// Returns a stream that yields once per re-established control connection.
    fn reconnect_signal(&self) -> ReconnectSignal;

    /// Returns the identity of the current control connection, if one is up.
    fn connection(&self) -> Option<RexConnection> {
        None
    }

    /// The active control session, including reconnects to the same Rex instance.
    fn connection_generation(&self) -> Option<u64> {
        self.connection().map(|_| 1)
    }
}

#[cfg(test)]
mod tests;
