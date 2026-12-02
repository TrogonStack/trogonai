//! The requests the runtime sends a server, written out.
//!
//! What the runtime calls itself is handed in rather than read from a build constant,
//! so a caller can say what version it is speaking as.

use std::fmt::Write as _;

use crate::compact_json::write_compact;
use crate::elicitation::{Capabilities, Wire};
use crate::features::tools;
use crate::protocol_negotiation::{MODERN_PROTOCOL_VERSION, Protocol as StdioProtocol};
use crate::runtime::{CallMeta, Continuation, InputResponder};
use crate::server_runtime::catalog_store::feature_protocol;

mod constants;
use constants::{TEXT_SERIALIZE_CANNOT_FAIL, WRITE_CANNOT_FAIL};

/// The `_meta` block a modern request carries.
#[must_use]
pub fn modern_request_metadata(app_version: &str, progress_token: Option<u64>, capabilities: Capabilities) -> String {
    let mut out = String::new();
    out.push_str("{\"io.modelcontextprotocol/protocolVersion\":\"");
    out.push_str(MODERN_PROTOCOL_VERSION);
    out.push_str("\",\"io.modelcontextprotocol/clientInfo\":{\"name\":\"trogonai\",\"version\":");
    out.push_str(&serde_json::to_string(app_version).expect(TEXT_SERIALIZE_CANNOT_FAIL));
    out.push_str("},\"io.modelcontextprotocol/clientCapabilities\":{");
    if capabilities.any() {
        out.push_str("\"elicitation\":{");
        if capabilities.form {
            out.push_str("\"form\":{}");
        }
        if capabilities.url {
            if capabilities.form {
                out.push(',');
            }
            out.push_str("\"url\":{}");
        }
        out.push('}');
    }
    out.push('}');
    if let Some(token) = progress_token {
        write!(out, ",\"progressToken\":{token}").expect(WRITE_CANNOT_FAIL);
    }
    out.push('}');
    out
}

/// What a responder can be asked, or nothing when there is nobody to ask.
#[must_use]
pub fn responder_capabilities(responder: Option<&dyn InputResponder>) -> Capabilities {
    responder.map_or_else(Capabilities::default, InputResponder::capabilities)
}

/// The `_meta` block for a request whose answers this responder would field.
#[must_use]
pub fn metadata_for_responder(responder: Option<&dyn InputResponder>, app_version: &str) -> String {
    modern_request_metadata(app_version, None, responder_capabilities(responder))
}

/// The `_meta` block for a request that advertises the given elicitation modes.
#[must_use]
pub fn metadata_for_capabilities(app_version: &str, capabilities: Capabilities) -> String {
    modern_request_metadata(app_version, None, capabilities)
}

/// The `server/discover` request that opens a modern connection.
#[must_use]
pub fn build_discover_request(request_id: u64, app_version: &str) -> String {
    let metadata = modern_request_metadata(app_version, None, Capabilities::default());
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"server/discover\",\"params\":{{\"_meta\":{metadata}}}}}"
    )
}

/// The `initialize` request that opens a legacy connection.
///
/// What the runtime says it can be asked depends on the revision the connection settled
/// on: the older one has no way to say more than "elicitation", so saying only
/// that is saying everything it can hear, while the newer one is told which
/// kinds of question the runtime can answer. A connection that settled on no revision at
/// all is told nothing, because there is no agreed way to say it.
#[must_use]
pub fn build_legacy_initialize_request(
    request_id: u64,
    protocol_version: &str,
    negotiated_wire: Option<Wire>,
    capabilities: Capabilities,
    app_version: &str,
) -> String {
    let version = serde_json::to_string(protocol_version).expect(TEXT_SERIALIZE_CANNOT_FAIL);
    let mut out = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"initialize\",\"params\":{{\"protocolVersion\":{version},\"capabilities\":{{"
    );
    match negotiated_wire {
        Some(Wire::LegacyMcp202506) if capabilities.form => {
            out.push_str("\"elicitation\":{}");
        }
        Some(_) if capabilities.form => {
            out.push_str("\"elicitation\":{\"form\":{}");
            if capabilities.url {
                out.push_str(",\"url\":{}");
            }
            out.push('}');
        }
        Some(Wire::LegacyMcp202511) if capabilities.url => {
            out.push_str("\"elicitation\":{\"url\":{}}");
        }
        _ => {}
    }
    out.push_str("},\"clientInfo\":{\"name\":\"trogonai\",\"version\":");
    out.push_str(&serde_json::to_string(app_version).expect(TEXT_SERIALIZE_CANNOT_FAIL));
    out.push_str("}}}");
    out
}

/// The `tools/list` request for one page of a server's catalog.
#[must_use]
pub fn build_tools_list_request(
    request_id: u64,
    protocol: StdioProtocol,
    cursor: Option<&str>,
    app_version: &str,
) -> String {
    let metadata = modern_request_metadata(app_version, None, Capabilities::default());
    tools::build_list_request(request_id, feature_protocol(protocol), cursor, &metadata)
}

/// The `_meta` key a `tools/call` request's idempotency key is sent under.
const IDEMPOTENCY_KEY_META: &str = "live.trogon/idempotencyKey";

/// Everything one `tools/call` request says.
///
/// They are one value here, so the common case is the rest of the fields left at their
/// defaults.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolCallRequest<'call> {
    /// The id the answer will come back under.
    pub request_id: u64,
    /// The tool's own name, as the server knows it.
    pub original_name: &'call str,
    /// The arguments, as the model wrote them.
    pub arguments_json: &'call str,
    /// Which revision the request is spelled in.
    pub protocol: StdioProtocol,
    /// The token progress reports will be tagged with, when any are wanted.
    pub progress_token: Option<u64>,
    /// Where a call interrupted by a question picks back up.
    pub continuation: Option<Continuation<'call>>,
    /// What the runtime can be asked mid-call.
    pub capabilities: Capabilities,
    /// What the runtime calls itself.
    pub app_version: &'call str,
    /// What `_meta` says about the calling tool call.
    pub meta: CallMeta<'call>,
}

/// The `tools/call` request for one call.
///
/// Arguments are compacted onto one line before they are framed. A model may
/// pretty-print what it wrote, and a raw newline in the middle of a request
/// would end the frame early.
#[must_use]
pub fn build_tool_call_request(request: &ToolCallRequest<'_>) -> String {
    let mut out = String::new();
    write!(
        out,
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"method\":\"tools/call\",\"params\":{{",
        request.request_id
    )
    .expect(WRITE_CANNOT_FAIL);
    // `traceparent` sits at the root of `_meta`, unprefixed: MCP reserves it
    // there (SEP-414) for W3C Trace Context. The idempotency key has no
    // standard name yet, so it carries the project's own prefix.
    let call_entries = [
        ("traceparent", request.meta.traceparent),
        (IDEMPOTENCY_KEY_META, request.meta.idempotency_key),
    ]
    .into_iter()
    .filter_map(|(key, value)| {
        value.map(|value| {
            format!(
                "\"{key}\":{}",
                serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL)
            )
        })
    })
    .collect::<Vec<_>>();
    if request.protocol == StdioProtocol::Modern {
        out.push_str("\"_meta\":");
        let metadata = modern_request_metadata(request.app_version, request.progress_token, request.capabilities);
        match metadata.strip_suffix('}') {
            Some(open) if !call_entries.is_empty() => {
                out.push_str(open);
                if open.len() > 1 {
                    out.push(',');
                }
                out.push_str(&call_entries.join(","));
                out.push('}');
            }
            _ => out.push_str(&metadata),
        }
        out.push(',');
    } else {
        let mut entries = Vec::new();
        if let Some(token) = request.progress_token {
            entries.push(format!("\"progressToken\":{token}"));
        }
        entries.extend(call_entries);
        if !entries.is_empty() {
            write!(out, "\"_meta\":{{{}}},", entries.join(",")).expect(WRITE_CANNOT_FAIL);
        }
    }
    out.push_str("\"name\":");
    out.push_str(&serde_json::to_string(request.original_name).expect(TEXT_SERIALIZE_CANNOT_FAIL));
    out.push_str(",\"arguments\":");
    write_compact(&mut out, request.arguments_json);
    if let Some(continuation) = request.continuation {
        out.push_str(",\"inputResponses\":");
        write_compact(&mut out, continuation.input_responses_json);
        if let Some(state) = continuation.request_state_json {
            out.push_str(",\"requestState\":");
            write_compact(&mut out, state);
        }
    }
    out.push_str("}}");
    out
}

#[cfg(test)]
mod tests;
