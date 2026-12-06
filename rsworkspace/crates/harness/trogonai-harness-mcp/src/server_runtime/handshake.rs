//! Reading what a server said about itself when it was first reached.
//!
//! A server answers `initialize` with what it can do and what it is called.
//! Both are read here, and neither is trusted: a member that is not there is a
//! server that does not offer that thing, and a member that is there but is the
//! wrong shape is a server whose answer cannot be believed at all.

use serde_json::Value;
use trogonai_harness_text::model_safe::ModelText;

use crate::contract::validate_jsonrpc_response_envelope;
use crate::elicitation::Wire;
use crate::legacy_streamable_http::Version as LegacyHttpVersion;
use crate::protocol_negotiation::{
    LEGACY_2025_06_PROTOCOL_VERSION, LEGACY_2025_11_PROTOCOL_VERSION, NegotiationError, Protocol, ProtocolError,
    ResponsePayload, classify_response_payload,
};
use crate::server_runtime::catalog::ServerCapabilities;
use crate::server_runtime::limits::MCP_RESPONSE_FRAME_OVERHEAD_BYTES;
use crate::server_runtime::server::McpServer;

/// Why a server's answer could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum HandshakeError {
    /// The answer is not JSON.
    #[error("the server's answer is not JSON")]
    InvalidJson,
    /// The answer is JSON, but not a JSON-RPC response.
    #[error("the server's answer is not a JSON-RPC response")]
    InvalidEnvelope,
    /// The answer is a JSON-RPC response carrying something that is not the
    /// shape it has to be.
    #[error("the server's answer is not shaped like the result it claims to be")]
    InvalidResult,
}

/// How large a transport frame may be for a result of a given size.
///
/// JSON-RPC and MCP content wrappers add bytes around the result the model is
/// shown, so the frame cap sits above the result cap by enough to let a normal
/// envelope through and leave the trimming to the pass that knows what the
/// model is being shown.
#[must_use]
pub const fn response_frame_cap(max_tool_result_bytes: usize) -> usize {
    max_tool_result_bytes.saturating_add(MCP_RESPONSE_FRAME_OVERHEAD_BYTES)
}

/// What a server announced in its handshake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NegotiatedCapabilities {
    /// Whether it announces changes to its tool list.
    ///
    /// This is kept apart from the rest because it is the one capability the
    /// server records on its own rather than among what it can do: a tool list
    /// that announces its changes is a reason to hold a subscription open, not
    /// a feature anything calls.
    pub tools_list_changed: bool,
    /// Everything else it said it can do.
    pub features: ServerCapabilities,
}

/// What a server calls itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerIdentity {
    /// The name it gave.
    pub name: String,
    /// The version it gave.
    pub version: String,
}

/// Reads a boolean a capability object may or may not carry.
///
/// Absent is false, because a server that did not claim something has not
/// claimed it. Present but not a boolean is an error, because that is a server
/// saying something nobody can read.
fn optional_capability_bool(object: &serde_json::Map<String, Value>, name: &str) -> Result<bool, HandshakeError> {
    match object.get(name) {
        None => Ok(false),
        Some(value) => value.as_bool().ok_or(HandshakeError::InvalidResult),
    }
}

/// The object a capability member has to be, or nothing when it is absent.
fn capability_object<'value>(
    capabilities: &'value serde_json::Map<String, Value>,
    name: &str,
) -> Result<Option<&'value serde_json::Map<String, Value>>, HandshakeError> {
    match capabilities.get(name) {
        None => Ok(None),
        Some(value) => value.as_object().map(Some).ok_or(HandshakeError::InvalidResult),
    }
}

/// Reads what a server announced out of an already-parsed answer.
///
/// A server that answered with an error announced nothing, which is not the
/// same as a server that announced nothing it can do: the first is retried,
/// the second is believed.
///
/// # Errors
///
/// [`HandshakeError`] when the answer is not a JSON-RPC response, or when its
/// result or any capability in it is not the shape it has to be.
pub fn parse_server_capabilities(value: &Value) -> Result<NegotiatedCapabilities, HandshakeError> {
    validate_jsonrpc_response_envelope(value).map_err(|_| HandshakeError::InvalidEnvelope)?;
    let object = value.as_object().ok_or(HandshakeError::InvalidEnvelope)?;
    if object.contains_key("error") {
        return Ok(NegotiatedCapabilities::default());
    }
    let result = object
        .get("result")
        .and_then(Value::as_object)
        .ok_or(HandshakeError::InvalidResult)?;
    let Some(capabilities) = capability_object(result, "capabilities")? else {
        return Ok(NegotiatedCapabilities::default());
    };

    let mut announced = NegotiatedCapabilities::default();
    if let Some(tools) = capability_object(capabilities, "tools")? {
        announced.tools_list_changed = optional_capability_bool(tools, "listChanged")?;
    }
    if let Some(resources) = capability_object(capabilities, "resources")? {
        announced.features.resources = true;
        announced.features.resources_list_changed = optional_capability_bool(resources, "listChanged")?;
        announced.features.resources_subscribe = optional_capability_bool(resources, "subscribe")?;
    }
    if let Some(prompts) = capability_object(capabilities, "prompts")? {
        announced.features.prompts = true;
        announced.features.prompts_list_changed = optional_capability_bool(prompts, "listChanged")?;
    }
    if capability_object(capabilities, "completions")?.is_some() {
        announced.features.completion = true;
    }
    Ok(announced)
}

/// Reads what a server announced out of the answer as it arrived.
///
/// # Errors
///
/// [`HandshakeError`] when the answer is not JSON, or for any reason
/// [`parse_server_capabilities`] gives.
pub fn parse_server_capabilities_from_response(response: &str) -> Result<NegotiatedCapabilities, HandshakeError> {
    let value: Value = serde_json::from_str(response).map_err(|_| HandshakeError::InvalidJson)?;
    parse_server_capabilities(&value)
}

/// Reads what a server calls itself out of its handshake answer.
///
/// A server that gave no `serverInfo`, or gave one without both a name and a
/// version, has not said what it is called, which is not an error: it keeps
/// whatever it was already known by. Only a `serverInfo` that is there and is
/// the wrong shape is an answer that cannot be believed.
///
/// # Errors
///
/// [`HandshakeError`] when the answer is not JSON, is not a JSON-RPC response,
/// or carries a `serverInfo` that is not an object of strings.
pub fn parse_server_identity(response: &str) -> Result<Option<ServerIdentity>, HandshakeError> {
    let value: Value = serde_json::from_str(response).map_err(|_| HandshakeError::InvalidJson)?;
    validate_jsonrpc_response_envelope(&value).map_err(|_| HandshakeError::InvalidEnvelope)?;
    let object = value.as_object().ok_or(HandshakeError::InvalidEnvelope)?;
    let result = object
        .get("result")
        .and_then(Value::as_object)
        .ok_or(HandshakeError::InvalidResult)?;
    let info = if let Some(meta) = result.get("_meta") {
        let meta = meta.as_object().ok_or(HandshakeError::InvalidResult)?;
        meta.get("io.modelcontextprotocol/serverInfo")
            .or_else(|| result.get("serverInfo"))
            .unwrap_or(&Value::Null)
    } else {
        result.get("serverInfo").unwrap_or(&Value::Null)
    };
    let Some(info) = info.as_object() else {
        if info.is_null() {
            return Ok(None);
        }
        return Err(HandshakeError::InvalidResult);
    };
    let (Some(name), Some(version)) = (info.get("name"), info.get("version")) else {
        return Ok(None);
    };
    let (Some(name), Some(version)) = (name.as_str(), version.as_str()) else {
        return Err(HandshakeError::InvalidResult);
    };
    Ok(Some(ServerIdentity {
        name: name.to_owned(),
        version: version.to_owned(),
    }))
}

/// Why a server's instructions could not be read.
///
/// Rendering lives in a crate above this one, so the error is handed back as it arrived and the
/// caller that already knows how to render one does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InstructionsError<'response> {
    /// The answer is not a JSON-RPC response the runtime can read.
    #[error("the server's answer could not be read: {0}")]
    Unreadable(#[from] NegotiationError),
    /// The server answered with an error instead of a result.
    #[error("the server refused: {} ({})", .0.message, .0.code)]
    Refused(ProtocolError<'response>),
}

/// Clears a server's instructions for a model to read.
///
/// Instructions come from the server and are sanitized for model-safe text
/// before they are kept. Secret masking is left to the paths that render
/// instructions to the model, not to the copy stored on the server.
#[must_use]
pub fn sanitize_server_instructions(text: &str) -> String {
    ModelText::sanitized(text)
        .as_str()
        .trim_matches([' ', '\t', '\r', '\n'])
        .to_owned()
}

/// Reads the instructions a server offered, cleared and ready to keep.
///
/// A server that offered none, offered something that is not text, or offered
/// text that is nothing once cleared, has offered nothing: whatever it was
/// already known to say stands.
///
/// # Errors
///
/// [`InstructionsError`] when the answer is not a readable JSON-RPC response,
/// or when it is an error rather than a result. An answer that is not JSON at
/// all never reaches here, because parsing it is the caller's.
pub fn parse_server_instructions<'response>(
    response: &'response Value,
    protocol: Protocol,
) -> Result<Option<String>, InstructionsError<'response>> {
    let result = match classify_response_payload(response, protocol)? {
        ResponsePayload::Complete(value) => value,
        ResponsePayload::ProtocolError(refusal) => {
            return Err(InstructionsError::Refused(refusal));
        }
    };
    let Some(offered) = result.get("instructions").and_then(Value::as_str) else {
        return Ok(None);
    };
    let cleared = sanitize_server_instructions(offered);
    if cleared.is_empty() {
        return Ok(None);
    }
    Ok(Some(cleared))
}

/// Which elicitation wire a legacy HTTP revision asks questions over.
///
/// A revision before `2025-06-18` predates elicitation entirely, so there is no
/// wire to speak: a server on one cannot ask, and a question that arrives
/// claiming to be from one is not a question this client understands.
#[must_use]
pub const fn legacy_wire_for_http_version(version: LegacyHttpVersion) -> Option<Wire> {
    match version {
        LegacyHttpVersion::V20251125 => Some(Wire::LegacyMcp202511),
        LegacyHttpVersion::V20250618 => Some(Wire::LegacyMcp202506),
        LegacyHttpVersion::V20250326 | LegacyHttpVersion::V20241105 => None,
    }
}

/// Which elicitation wire a server settled on, when it settled on a legacy one.
///
/// This is read from the revision the handshake agreed rather than from the
/// transport, because the same transport carries every legacy revision and it
/// is the revision that decides what a question may look like.
#[must_use]
pub fn legacy_wire_for_server(server: &McpServer) -> Option<Wire> {
    match server.connection.negotiated_protocol_version.as_str() {
        LEGACY_2025_11_PROTOCOL_VERSION => Some(Wire::LegacyMcp202511),
        LEGACY_2025_06_PROTOCOL_VERSION => Some(Wire::LegacyMcp202506),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
