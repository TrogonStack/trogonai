//! Which protocol revision a connection ends up speaking, decided from what
//! the server said back.

use serde_json::Value;

use crate::contract::{self, InvalidEnvelopeError};
use crate::elicitation::Wire;

mod constants;
use constants::{INVALID_PARAMS_CODE, MISSING_REQUIRED_CLIENT_CAPABILITY_CODE};
pub use constants::{
    LEGACY_2025_03_PROTOCOL_VERSION, LEGACY_2025_06_PROTOCOL_VERSION, LEGACY_2025_11_PROTOCOL_VERSION,
    LEGACY_PROTOCOL_VERSION, MODERN_PROTOCOL_VERSION, PROTOCOL_VERSION_ENVIRONMENT, UNSUPPORTED_PROTOCOL_VERSION_CODE,
};

/// Everything that can be wrong with a response the runtime is trying to negotiate on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NegotiationError {
    /// The frame is not a JSON-RPC 2.0 response at all.
    #[error("the response is not a JSON-RPC 2.0 frame")]
    InvalidJson,
    /// There is an `error` member, but it is not a JSON-RPC error object.
    #[error("the response carries a malformed JSON-RPC error")]
    InvalidProtocolError,
    /// The response carries neither a result nor an error.
    #[error("the response carries no result")]
    NoResult,
    /// The `result` member is not an object.
    #[error("the response result is not an object")]
    InvalidResult,
    /// A modern result arrived without the `resultType` that says what it is.
    #[error("the modern result declares no result type")]
    MissingResultType,
    /// The `resultType` member is not a string.
    #[error("the modern result type is not a string")]
    InvalidResultType,
    /// The result announced a kind this build does not know how to read.
    #[error("the modern result type is not one this build understands")]
    UnsupportedResultType,
    /// A discovery result is missing or mistyping the members discovery is for.
    #[error("the discovery result does not describe the versions on offer")]
    InvalidDiscoverResult,
    /// Legacy initialization failed for a reason that leaves nothing to retry.
    #[error("the server refused legacy initialization")]
    InitFailed,
    /// The server accepted initialization while naming a version the runtime cannot
    /// speak.
    #[error("the server negotiated a protocol version this build cannot speak")]
    UnsupportedProtocolVersion,
}

impl From<InvalidEnvelopeError> for NegotiationError {
    fn from(_: InvalidEnvelopeError) -> Self {
        Self::InvalidJson
    }
}

/// Which protocol a connection is currently speaking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// Negotiation has not finished; nothing has been agreed yet.
    #[default]
    Unselected,
    /// One of the superseded MCP revisions.
    Legacy,
    /// The current revision.
    Modern,
}

/// A JSON-RPC error as it arrived, borrowed from the response it came in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProtocolError<'response> {
    /// The JSON-RPC error code.
    pub code: i64,
    /// The human-readable message the server sent with it.
    pub message: &'response str,
    /// Whatever the server attached, if anything. A present but null `data` is
    /// kept as it arrived rather than collapsed into absence.
    pub data: Option<&'response Value>,
}

/// What a response turned out to be carrying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponsePayload<'response> {
    /// A finished result.
    Complete(&'response Value),
    /// A JSON-RPC error.
    ProtocolError(ProtocolError<'response>),
}

/// Where discovery leaves the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryOutcome<'response> {
    /// The server speaks the modern protocol.
    Modern,
    /// Start again as a legacy client, offering this version first.
    LegacyFallback(LegacyStdioVersion),
    /// Nothing on offer is anything the runtime can speak.
    Unsupported,
    /// The server answered as a modern server and refused for a modern reason,
    /// which is a real failure rather than an invitation to downgrade.
    ModernProtocolError(ProtocolError<'response>),
}

/// Where discovery leaves an HTTP connection.
///
/// HTTP discovery runs before protocol negotiation, so a stock legacy SDK
/// server may reject the probe with an ordinary JSON-RPC error, often with
/// `id: null`. Any well-formed error is therefore taken as a legacy server
/// saying so. Only the explicit modern-version retry signal keeps the
/// connection on the modern path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HttpDiscoveryOutcome {
    /// The server speaks the modern protocol.
    Modern,
    /// The server refused the probe but named the modern version as supported,
    /// so ask again rather than downgrading.
    RetryModern,
    /// Start again as a legacy client.
    LegacyFallback,
    /// Nothing on offer is anything the runtime can speak.
    Unsupported,
}

/// A superseded MCP revision the runtime can still initialize against over stdio.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyStdioVersion {
    /// `2025-11-25`, the newest of the four.
    V20251125,
    /// `2025-06-18`.
    V20250618,
    /// `2025-03-26`.
    V20250326,
    /// `2024-11-05`, the oldest the runtime will speak.
    V20241105,
}

impl LegacyStdioVersion {
    /// The version string this revision is named by on the wire.
    #[must_use]
    pub const fn string(self) -> &'static str {
        match self {
            Self::V20251125 => LEGACY_2025_11_PROTOCOL_VERSION,
            Self::V20250618 => LEGACY_2025_06_PROTOCOL_VERSION,
            Self::V20250326 => LEGACY_2025_03_PROTOCOL_VERSION,
            Self::V20241105 => LEGACY_PROTOCOL_VERSION,
        }
    }

    /// The elicitation wire this revision carries, if it carries one.
    ///
    /// The `2025-03-26` and `2024-11-05` revisions predate elicitation, which
    /// is why the answer is optional rather than a fifth wire.
    #[must_use]
    pub const fn wire(self) -> Option<Wire> {
        match self {
            Self::V20251125 => Some(Wire::LegacyMcp202511),
            Self::V20250618 => Some(Wire::LegacyMcp202506),
            Self::V20250326 | Self::V20241105 => None,
        }
    }

    /// Reads a revision back from the version string a server sent.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            LEGACY_2025_11_PROTOCOL_VERSION => Some(Self::V20251125),
            LEGACY_2025_06_PROTOCOL_VERSION => Some(Self::V20250618),
            LEGACY_2025_03_PROTOCOL_VERSION => Some(Self::V20250326),
            LEGACY_PROTOCOL_VERSION => Some(Self::V20241105),
            _ => None,
        }
    }

    /// The next revision down, or nothing when there is no further to fall.
    #[must_use]
    pub const fn older(self) -> Option<Self> {
        match self {
            Self::V20251125 => Some(Self::V20250618),
            Self::V20250618 => Some(Self::V20250326),
            Self::V20250326 => Some(Self::V20241105),
            Self::V20241105 => None,
        }
    }

    const fn preference(self) -> u8 {
        match self {
            Self::V20251125 => 4,
            Self::V20250618 => 3,
            Self::V20250326 => 2,
            Self::V20241105 => 1,
        }
    }

    const fn is_older_than(self, other: Self) -> bool {
        self.preference() < other.preference()
    }
}

/// Which protocol to open with, given a server's environment and any inherited
/// pin.
///
/// # Errors
///
/// [`NegotiationError::UnsupportedProtocolVersion`] when the pin names a
/// revision this build cannot speak.
pub fn startup_mode(
    server_environment: &[contract::EnvVar],
    inherited_version: Option<&str>,
) -> Result<Protocol, NegotiationError> {
    let requested = server_environment
        .iter()
        .find(|entry| entry.key == PROTOCOL_VERSION_ENVIRONMENT)
        .map(|entry| entry.value.as_str())
        .or(inherited_version);
    let Some(requested) = requested else {
        return Ok(Protocol::Legacy);
    };
    if requested == MODERN_PROTOCOL_VERSION {
        return Ok(Protocol::Modern);
    }
    if requested == LEGACY_2025_11_PROTOCOL_VERSION {
        return Ok(Protocol::Legacy);
    }
    Err(NegotiationError::UnsupportedProtocolVersion)
}

/// What a legacy `initialize` attempt turned out to mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyInitializeObservation {
    /// The server initialized, on this version.
    Accepted(LegacyStdioVersion),
    /// The server refused, optionally naming a version it would accept.
    Unsupported(Option<LegacyStdioVersion>),
    /// The server hung up rather than answering, which stock servers do when
    /// they dislike the version they were offered.
    ConnectionClosed,
}

/// What to do after a legacy `initialize` attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyInitializeTransition {
    /// Negotiation is finished on this version.
    Accept(LegacyStdioVersion),
    /// Try again, offering this version.
    Retry(LegacyStdioVersion),
    /// There is nothing left to offer.
    Fail,
}

/// Decides what a legacy `initialize` attempt should do next.
///
/// Every path either finishes or offers something strictly older than what was
/// just refused, so the ladder is walked at most four times and a server that
/// keeps naming a version it has already rejected cannot loop the runtime forever.
#[must_use]
pub const fn decide_legacy_initialize_transition(
    offered: LegacyStdioVersion,
    observation: LegacyInitializeObservation,
) -> LegacyInitializeTransition {
    match observation {
        LegacyInitializeObservation::Accepted(negotiated) => LegacyInitializeTransition::Accept(negotiated),
        LegacyInitializeObservation::ConnectionClosed => step_down(offered),
        LegacyInitializeObservation::Unsupported(Some(hint)) => {
            if hint.is_older_than(offered) {
                LegacyInitializeTransition::Retry(hint)
            } else {
                LegacyInitializeTransition::Fail
            }
        }
        LegacyInitializeObservation::Unsupported(None) => step_down(offered),
    }
}

const fn step_down(offered: LegacyStdioVersion) -> LegacyInitializeTransition {
    match offered.older() {
        Some(version) => LegacyInitializeTransition::Retry(version),
        None => LegacyInitializeTransition::Fail,
    }
}

/// Sorts a response into the result it carries or the error it reports.
///
/// A modern response additionally has to say what kind of result it is, which
/// is what keeps a streaming intermediate frame from being read as an answer.
///
/// # Errors
///
/// Returns a [`NegotiationError`] when the frame is not a JSON-RPC response,
/// when its error member is malformed, or when a modern result does not
/// declare itself complete.
pub fn classify_response_payload(value: &Value, protocol: Protocol) -> Result<ResponsePayload<'_>, NegotiationError> {
    contract::validate_jsonrpc_response_envelope(value)?;
    let object = value.as_object().ok_or(NegotiationError::InvalidJson)?;

    if let Some(error_value) = object.get("error") {
        let error_object = error_value.as_object().ok_or(NegotiationError::InvalidProtocolError)?;
        let code = error_object.get("code").ok_or(NegotiationError::InvalidProtocolError)?;
        let message = error_object
            .get("message")
            .ok_or(NegotiationError::InvalidProtocolError)?;
        return Ok(ResponsePayload::ProtocolError(ProtocolError {
            code: code.as_i64().ok_or(NegotiationError::InvalidProtocolError)?,
            message: message.as_str().ok_or(NegotiationError::InvalidProtocolError)?,
            data: error_object.get("data"),
        }));
    }

    let result = object.get("result").ok_or(NegotiationError::NoResult)?;
    let result_object = result.as_object().ok_or(NegotiationError::InvalidResult)?;

    if protocol == Protocol::Modern {
        let result_type = result_object
            .get("resultType")
            .ok_or(NegotiationError::MissingResultType)?;
        let result_type = result_type.as_str().ok_or(NegotiationError::InvalidResultType)?;
        if result_type != "complete" {
            return Err(NegotiationError::UnsupportedResultType);
        }
    }
    Ok(ResponsePayload::Complete(result))
}

/// Reads a discovery response and decides which protocol to go on with.
///
/// A well-formed error that is not one of the two modern codes is taken as a
/// legacy server saying it has never heard of discovery, so the ladder starts
/// at the newest legacy revision rather than the oldest.
///
/// # Errors
///
/// Returns a [`NegotiationError`] when the response is not a JSON-RPC response
/// or when its result does not describe the versions on offer.
///
/// A result that is not complete, or that lists no versions, is taken as a
/// legacy server answering a request it does not know.
pub fn classify_discovery_response(value: &Value) -> Result<DiscoveryOutcome<'_>, NegotiationError> {
    let object = value.as_object().ok_or(NegotiationError::InvalidJson)?;

    if object.contains_key("error") {
        let ResponsePayload::ProtocolError(protocol_error) = classify_response_payload(value, Protocol::Modern)? else {
            unreachable!("a response carrying an error member classifies as a protocol error")
        };
        if protocol_error.code == MISSING_REQUIRED_CLIENT_CAPABILITY_CODE {
            return Ok(DiscoveryOutcome::ModernProtocolError(protocol_error));
        }
        if protocol_error.code != UNSUPPORTED_PROTOCOL_VERSION_CODE {
            return Ok(DiscoveryOutcome::LegacyFallback(LegacyStdioVersion::V20251125));
        }
        return Ok(match select_legacy_stdio_version(&protocol_error) {
            Some(version) => DiscoveryOutcome::LegacyFallback(version),
            None => DiscoveryOutcome::ModernProtocolError(protocol_error),
        });
    }

    let result = object.get("result").ok_or(NegotiationError::NoResult)?;
    let discover = result.as_object().ok_or(NegotiationError::InvalidResult)?;
    let legacy_answer = Ok(DiscoveryOutcome::LegacyFallback(LegacyStdioVersion::V20251125));
    if discover
        .get("resultType")
        .is_some_and(|result_type| result_type.as_str() != Some("complete"))
    {
        return legacy_answer;
    }
    let Some(supported_versions) = discover.get("supportedVersions").filter(|versions| versions.is_array()) else {
        return legacy_answer;
    };
    let capabilities = discover
        .get("capabilities")
        .ok_or(NegotiationError::InvalidDiscoverResult)?;
    let supported_versions = supported_versions
        .as_array()
        .ok_or(NegotiationError::InvalidDiscoverResult)?;
    if !capabilities.is_object() {
        return Err(NegotiationError::InvalidDiscoverResult);
    }

    let mut legacy_selection: Option<LegacyStdioVersion> = None;
    for version_value in supported_versions {
        let version = version_value.as_str().ok_or(NegotiationError::InvalidDiscoverResult)?;
        if version == MODERN_PROTOCOL_VERSION {
            return Ok(DiscoveryOutcome::Modern);
        }
        if let Some(candidate) = LegacyStdioVersion::parse(version)
            && legacy_selection.is_none_or(|selected| selected.is_older_than(candidate))
        {
            legacy_selection = Some(candidate);
        }
    }
    Ok(match legacy_selection {
        Some(version) => DiscoveryOutcome::LegacyFallback(version),
        None => DiscoveryOutcome::Unsupported,
    })
}

/// Reads an HTTP discovery response, where any well-formed error means legacy.
///
/// # Errors
///
/// Returns a [`NegotiationError`] when the response is not a JSON-RPC response
/// or when its result does not describe the versions on offer.
pub fn classify_http_discovery_response(value: &Value) -> Result<HttpDiscoveryOutcome, NegotiationError> {
    let object = value.as_object().ok_or(NegotiationError::InvalidJson)?;
    if object.contains_key("error") {
        let ResponsePayload::ProtocolError(protocol_error) = classify_response_payload(value, Protocol::Modern)? else {
            unreachable!("a response carrying an error member classifies as a protocol error")
        };
        if protocol_error.code == UNSUPPORTED_PROTOCOL_VERSION_CODE
            && protocol_error_supports_version(&protocol_error, MODERN_PROTOCOL_VERSION)
        {
            return Ok(HttpDiscoveryOutcome::RetryModern);
        }
        return Ok(HttpDiscoveryOutcome::LegacyFallback);
    }

    Ok(match classify_discovery_response(value)? {
        DiscoveryOutcome::Modern => HttpDiscoveryOutcome::Modern,
        DiscoveryOutcome::LegacyFallback(_) => HttpDiscoveryOutcome::LegacyFallback,
        DiscoveryOutcome::Unsupported => HttpDiscoveryOutcome::Unsupported,
        DiscoveryOutcome::ModernProtocolError(_) => {
            unreachable!("a response with no error member never classifies as a protocol error")
        }
    })
}

/// Picks the newest legacy revision a refusal of the modern version admits to.
#[must_use]
pub fn select_legacy_stdio_version(protocol_error: &ProtocolError<'_>) -> Option<LegacyStdioVersion> {
    select_legacy_stdio_version_for_request(protocol_error, MODERN_PROTOCOL_VERSION)
}

/// Picks the newest legacy revision a refusal of `requested_version` admits to.
///
/// The requested version has to match because a server that refused something
/// else was answering a different question, and its list of supported versions
/// is not an answer to this one.
#[must_use]
pub fn select_legacy_stdio_version_for_request(
    protocol_error: &ProtocolError<'_>,
    requested_version: &str,
) -> Option<LegacyStdioVersion> {
    [
        LegacyStdioVersion::V20251125,
        LegacyStdioVersion::V20250618,
        LegacyStdioVersion::V20250326,
        LegacyStdioVersion::V20241105,
    ]
    .into_iter()
    .find(|version| protocol_error_supports_version_for_request(protocol_error, requested_version, version.string()))
}

/// Reads the answer to a legacy `initialize` request.
///
/// A refusal that names something older is an invitation to try again; a
/// refusal that names nothing usable is the end of the ladder.
///
/// # Errors
///
/// Returns a [`NegotiationError`] when the response is not a JSON-RPC
/// response, when the server refused for a reason with nothing to retry, or
/// when it accepted while naming a version the runtime cannot speak.
pub fn classify_legacy_initialize_response(
    value: &Value,
    offered: LegacyStdioVersion,
) -> Result<LegacyInitializeObservation, NegotiationError> {
    let result = match classify_response_payload(value, Protocol::Legacy)? {
        ResponsePayload::Complete(complete) => complete,
        ResponsePayload::ProtocolError(protocol_error) => {
            if protocol_error.code == UNSUPPORTED_PROTOCOL_VERSION_CODE {
                return Ok(LegacyInitializeObservation::Unsupported(
                    select_legacy_stdio_version_for_request(&protocol_error, offered.string()),
                ));
            }
            if protocol_error.code == INVALID_PARAMS_CODE {
                let supported = select_legacy_stdio_version_for_request(&protocol_error, offered.string())
                    .ok_or(NegotiationError::InitFailed)?;
                return Ok(LegacyInitializeObservation::Unsupported(Some(supported)));
            }
            return Err(NegotiationError::InitFailed);
        }
    };
    let version = result
        .as_object()
        .and_then(|result| result.get("protocolVersion"))
        .and_then(Value::as_str)
        .ok_or(NegotiationError::UnsupportedProtocolVersion)?;
    LegacyStdioVersion::parse(version)
        .map(LegacyInitializeObservation::Accepted)
        .ok_or(NegotiationError::UnsupportedProtocolVersion)
}

/// Reports whether a refusal of the modern version listed `version` as one the
/// server would accept.
#[must_use]
pub fn protocol_error_supports_version(protocol_error: &ProtocolError<'_>, version: &str) -> bool {
    protocol_error_supports_version_for_request(protocol_error, MODERN_PROTOCOL_VERSION, version)
}

/// Reports whether a refusal of `requested_version` listed `version` as one the
/// server would accept.
///
/// A list containing anything that is not a string is not read at all: a
/// server that cannot describe its own versions is not one to take a version
/// from.
#[must_use]
pub fn protocol_error_supports_version_for_request(
    protocol_error: &ProtocolError<'_>,
    requested_version: &str,
    version: &str,
) -> bool {
    let Some(data) = protocol_error.data.and_then(Value::as_object) else {
        return false;
    };
    let (Some(supported), Some(requested)) = (data.get("supported"), data.get("requested")) else {
        return false;
    };
    let (Some(supported), Some(requested)) = (supported.as_array(), requested.as_str()) else {
        return false;
    };
    if requested != requested_version {
        return false;
    }
    let mut found = false;
    for supported_version in supported {
        let Some(supported_version) = supported_version.as_str() else {
            return false;
        };
        if supported_version == version {
            found = true;
        }
    }
    found
}

#[cfg(test)]
mod tests;
