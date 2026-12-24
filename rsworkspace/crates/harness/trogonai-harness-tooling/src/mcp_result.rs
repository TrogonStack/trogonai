//! An MCP response, turned into the bounded text the model reads.
//!
//! The cap applies to the envelope, not to the result inside it, so a result
//! that is over budget cannot simply be cut: the cut has to leave valid JSON
//! carrying a stated truncation. What survives is the text the server meant to
//! be read, gathered out of `text`, `data`, `blob` and `content`, fitted by
//! binary search into whatever room the envelope leaves. A result with no text
//! in it at all yields the truncation notice by itself, which is still a
//! complete envelope and still says what happened.
//!
//! The model envelope uses the sanitize-only projection upstream adopted after
//! pin `4f9b152f`: assignments reach the model verbatim and only diagnostic
//! JSON projections still mask string values.

use serde_json::Value;
use std::fmt::Write as _;
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_mcp::call_result::{CallResult, CallStatus, InputRequired};
use trogonai_harness_mcp::features::tools as tools_feature;
use trogonai_harness_mcp::tool_image::{
    MAX_RESULT_FRAME_BYTES, extract as extract_tool_images, project_media_for_text,
};
use trogonai_harness_mcp::{compact_json, elicitation, mrtr, protocol_negotiation};
use trogonai_harness_text::{ModelText, mask_secrets};
use trogonai_harness_types::{McpServerId, ToolName};

use crate::limits::OutputLimit;
use crate::model_output::ModelOutput;

mod constants;
use constants::{SERIALIZE_CANNOT_FAIL, TEXT_SERIALIZE_CANNOT_FAIL, TRACE_SCOPE, VALIDATED_RESULT, WRITE_CANNOT_FAIL};

/// What one response needs read out of it.
#[derive(Clone, Copy, Debug)]
pub struct ExtractOptions<'call> {
    /// The server the call went to, named in the envelope.
    pub server_name: &'call McpServerId,
    /// The tool as the model knows it, named in the envelope and the notice.
    pub tool_name: &'call ToolName,
    /// The raw response body.
    pub response: &'call str,
    /// How much of the envelope the model may see.
    pub limit: OutputLimit,
    /// Which protocol revision the response is being read under.
    pub protocol: tools_feature::Protocol,
    /// The tool's declared output schema, when it has one.
    pub output_schema_json: Option<&'call str>,
    /// Which legacy wire this call went out on, when it was a legacy one.
    pub legacy_wire: Option<elicitation::Wire>,
}

/// Reads a response into the bounded, secret-masked result the model sees.
///
/// A response this client cannot read is not an error the caller has to handle.
/// It becomes a protocol failure carrying the reason, because a tool call that
/// produced nothing the model can read is still a turn the model has to be told
/// about.
#[must_use]
#[expect(clippy::expect_used, reason = "the result was validated as JSON before it got here")]
pub fn extract(options: &ExtractOptions<'_>) -> CallResult {
    // The model-facing cap can be far smaller than an embedded image's encoded
    // size. Parsing has to see the whole frame before images can be pulled out
    // of it and replaced with a delivery note, so the parse-time cap floors at
    // the largest frame an image result is allowed to carry.
    let outcome = match tools_feature::parse_call_outcome(
        options.response,
        options.protocol,
        options.output_schema_json,
        options.limit.max_bytes.max(MAX_RESULT_FRAME_BYTES),
        &tools_feature::Limits::default(),
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            let raw = format!("MCP protocol failure: {}", error_name(error));
            return CallResult {
                model_output: ModelOutput::prepare(options.tool_name, &raw, options.limit).into_string(),
                status: CallStatus::ProtocolFailure,
                ..CallResult::default()
            };
        }
    };

    match outcome {
        tools_feature::CallOutcome::Complete(complete) => {
            let mut result: Value = serde_json::from_str(&complete.result_json).expect(VALIDATED_RESULT);
            let images = result
                .get("content")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |content| extract_tool_images(content));
            if let Some(content) = result.get_mut("content") {
                project_media_for_text(content);
            }
            let full = write_envelope(options.server_name, options.tool_name, &result);
            let durable_text = (full.len() > options.limit.max_bytes)
                .then(|| trogonai_harness_types::DurableToolText::new(full).ok())
                .flatten();
            CallResult {
                durable_text,
                model_output: serialize_capped(options.server_name, options.tool_name, &result, options.limit),
                status: if complete.is_error {
                    CallStatus::ToolFailure
                } else {
                    CallStatus::Success
                },
                images,
                input_required: None,
            }
        }
        tools_feature::CallOutcome::ProtocolFailure(failure) => {
            if options.legacy_wire == Some(elicitation::Wire::LegacyMcp202511)
                && failure.code == elicitation::LEGACY_URL_REQUIRED_ERROR_CODE
                && let Some(data_json) = failure.data_json.as_deref()
                && let Some(required) = legacy_url_required(options.tool_name, data_json, options.limit)
            {
                return required;
            }
            CallResult {
                model_output: render_owned_protocol_error(options.tool_name, &failure, options.limit),
                status: CallStatus::ProtocolFailure,
                ..CallResult::default()
            }
        }
        tools_feature::CallOutcome::InputRequired(required) => {
            let input_requests_json = mrtr::render_requests(&required.requests);
            let raw = render_input_required(&input_requests_json, required.request_state_json.as_deref());
            CallResult {
                model_output: ModelOutput::prepare(options.tool_name, &raw, options.limit).into_string(),
                status: CallStatus::InputRequired,
                input_required: Some(InputRequired {
                    input_requests_json,
                    request_state_json: required.request_state_json,
                    ..InputRequired::default()
                }),
                ..CallResult::default()
            }
        }
    }
}

/// Renders one protocol error as the sentence a caller can show.
#[must_use]
pub fn protocol_diagnostic(code: i64, message: &str, data_json: Option<&str>) -> String {
    let mut out = String::new();
    write_protocol_diagnostic(&mut out, code, message, data_json);
    out
}

/// Renders a negotiation-level protocol error, which carries `data` as a value.
#[must_use]
#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
pub fn format_protocol_error(protocol_error: &protocol_negotiation::ProtocolError<'_>) -> String {
    let mut out = String::new();
    write!(out, "MCP protocol error {}: ", protocol_error.code).expect(WRITE_CANNOT_FAIL);
    out.push_str(&sanitized_text(protocol_error.message));
    if let Some(data) = protocol_error.data {
        out.push_str("; data=");
        write_json_projection(&mut out, data, true);
    }
    out
}

/// The envelope for a response that was too large to even parse.
///
/// This one is not a tool result being clamped, it is a frame that never became
/// one, so it carries the cap rather than an excerpt of what was refused.
#[must_use]
#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
pub fn frame_too_large_result(server_name: &McpServerId, tool_name: &ToolName, cap_bytes: usize) -> String {
    let mut out = String::from("{\"server\":");
    push_json_string(&mut out, server_name.as_str());
    out.push_str(",\"tool\":");
    push_json_string(&mut out, tool_name.as_str());
    out.push_str(
        ",\"error\":{\"kind\":\"response_frame_too_large\",\"message\":\"MCP response frame exceeded the raw pre-parse cap\",\"cap_bytes\":",
    );
    write!(out, "{cap_bytes}").expect(WRITE_CANNOT_FAIL);
    out.push_str("}}");
    out
}

/// Turns a response that was too large to parse into a call the model can read.
///
/// A frame over the raw cap is never parsed, so there is no tool result to
/// clamp and nothing the server said that can be shown. What comes back names
/// the cap instead, and the call is a protocol failure rather than a failure of
/// the tool, because the tool may well have run.
///
#[must_use]
pub fn frame_too_large_call_result(
    server_name: &McpServerId,
    tool_name: &ToolName,
    cap_bytes: usize,
    tracer: &Tracer,
) -> CallResult {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "server {} exceeded response frame cap_bytes={cap_bytes}",
        server_name.as_str()
    );
    CallResult {
        model_output: frame_too_large_result(server_name, tool_name, cap_bytes),
        status: CallStatus::ProtocolFailure,
        ..CallResult::default()
    }
}

fn legacy_url_required(tool_name: &ToolName, data_json: &str, limit: OutputLimit) -> Option<CallResult> {
    let required = elicitation::parse_legacy_url_required(
        elicitation::Wire::LegacyMcp202511,
        data_json,
        &elicitation::Limits::default(),
    )
    .ok()?;
    let input_requests_json =
        elicitation::render_legacy_url_required_requests(&required, &elicitation::Limits::default()).ok()?;
    let raw = render_input_required(&input_requests_json, None);
    Some(CallResult {
        model_output: ModelOutput::prepare(tool_name, &raw, limit).into_string(),
        status: CallStatus::InputRequired,
        input_required: Some(InputRequired {
            input_requests_json,
            legacy_retry_without_responses: true,
            ..InputRequired::default()
        }),
        ..CallResult::default()
    })
}

fn render_owned_protocol_error(
    tool_name: &ToolName,
    failure: &tools_feature::ProtocolError,
    limit: OutputLimit,
) -> String {
    let mut raw = String::new();
    write_protocol_diagnostic(&mut raw, failure.code, &failure.message, failure.data_json.as_deref());
    ModelOutput::prepare(tool_name, &raw, limit).into_string()
}

#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
fn write_protocol_diagnostic(out: &mut String, code: i64, message: &str, data_json: Option<&str>) {
    write!(out, "MCP protocol error {code}: ").expect(WRITE_CANNOT_FAIL);
    out.push_str(&sanitized_text(message));
    if let Some(data) = data_json {
        out.push_str("; data=");
        out.push_str(&sanitized_text(data));
    }
}

fn render_input_required(input_requests_json: &str, request_state_json: Option<&str>) -> String {
    let mut out = String::from("{\"resultType\":\"input_required\",\"inputRequests\":");
    out.push_str(input_requests_json);
    if let Some(state) = request_state_json {
        out.push_str(",\"requestState\":");
        compact_json::write_compact(&mut out, state);
    }
    out.push('}');
    out
}

fn serialize_capped(server_name: &McpServerId, tool_name: &ToolName, result: &Value, limit: OutputLimit) -> String {
    let full = write_envelope(server_name, tool_name, result);
    if full.len() <= limit.max_bytes {
        return full;
    }

    let combined = collect_result_text(result);
    let marker = format!(
        "\n... [mcp tool result truncated for {}/{}: original {} bytes; cap is {} bytes]\n",
        server_name.as_str(),
        tool_name.as_str(),
        full.len(),
        limit.max_bytes
    );

    // The envelope's own punctuation and the JSON escaping of the excerpt both
    // grow the output by amounts that depend on what the excerpt holds, so the
    // largest excerpt that still fits cannot be computed. It is searched for.
    let source = if combined.is_empty() {
        marker.as_str()
    } else {
        combined.as_str()
    };
    let mut low: usize = 0;
    let mut high = (source.len() + marker.len()).min(limit.max_bytes);
    let mut best = String::new();
    while low <= high {
        let mid = low + (high - low) / 2;
        let inner = OutputLimit { max_bytes: mid }.apply_with_notice(source, &marker);
        let candidate = build_truncated_envelope(server_name, tool_name, &inner, full.len(), limit.max_bytes);
        if candidate.len() <= limit.max_bytes {
            best = candidate;
            low = mid + 1;
        } else {
            if mid == 0 {
                break;
            }
            high = mid - 1;
        }
    }

    if best.is_empty() {
        best = build_truncated_envelope(server_name, tool_name, &marker, full.len(), limit.max_bytes);
    }
    best
}

fn write_envelope(server_name: &McpServerId, tool_name: &ToolName, result: &Value) -> String {
    let mut out = String::from("{\"server\":");
    push_json_string(&mut out, server_name.as_str());
    out.push_str(",\"tool\":");
    push_json_string(&mut out, tool_name.as_str());
    out.push_str(",\"result\":");
    write_json_projection(&mut out, result, false);
    out.push('}');
    out
}

#[expect(clippy::expect_used, reason = "a JSON value always serializes")]
fn write_json_projection(out: &mut String, value: &Value, mask_strings: bool) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            out.push_str(&serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL));
        }
        Value::String(text) => {
            let projected = if mask_strings {
                masked_text(text)
            } else {
                sanitized_text(text)
            };
            push_json_string(out, &projected);
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_projection(out, item, mask_strings);
            }
            out.push(']');
        }
        Value::Object(object) => {
            out.push('{');
            for (index, (key, item)) in object.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                push_json_string(out, key);
                out.push(':');
                write_json_projection(out, item, mask_strings);
            }
            out.push('}');
        }
    }
}

fn collect_result_text(result: &Value) -> String {
    let mut out = String::new();
    let mut needs_separator = false;
    append_text_strings(&mut out, result, &mut needs_separator);
    out
}

fn append_text_strings(out: &mut String, value: &Value, needs_separator: &mut bool) {
    match value {
        Value::String(text) => {
            if *needs_separator {
                out.push('\n');
            }
            out.push_str(&sanitized_text(text));
            *needs_separator = true;
        }
        Value::Array(items) => {
            for item in items {
                append_text_strings(out, item, needs_separator);
            }
        }
        Value::Object(object) => {
            for (key, item) in object {
                if matches!(key.as_str(), "text" | "data" | "blob" | "content") {
                    append_text_strings(out, item, needs_separator);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
fn build_truncated_envelope(
    server_name: &McpServerId,
    tool_name: &ToolName,
    text: &str,
    original_bytes: usize,
    cap_bytes: usize,
) -> String {
    let mut out = String::from("{\"server\":");
    push_json_string(&mut out, server_name.as_str());
    out.push_str(",\"tool\":");
    push_json_string(&mut out, tool_name.as_str());
    out.push_str(",\"result\":{\"content\":[{\"type\":\"text\",\"text\":");
    push_json_string(&mut out, text);
    out.push_str("}],\"truncated\":true,\"original_bytes\":");
    write!(out, "{original_bytes}").expect(WRITE_CANNOT_FAIL);
    out.push_str(",\"cap_bytes\":");
    write!(out, "{cap_bytes}").expect(WRITE_CANNOT_FAIL);
    out.push_str("}}");
    out
}

fn sanitized_text(text: &str) -> String {
    ModelText::sanitized(text).into_string()
}

fn masked_text(text: &str) -> String {
    mask_secrets(sanitized_text(text).as_str()).into_string()
}

#[expect(clippy::expect_used, reason = "a string always serializes")]
fn push_json_string(out: &mut String, text: &str) {
    out.push_str(&serde_json::to_string(text).expect(TEXT_SERIALIZE_CANNOT_FAIL));
}

fn error_name(error: tools_feature::Error) -> &'static str {
    match error {
        tools_feature::Error::InvalidEnvelope => "InvalidEnvelope",
        tools_feature::Error::ProtocolFailure => "ProtocolFailure",
        tools_feature::Error::InvalidListResult => "InvalidListResult",
        tools_feature::Error::InvalidTool => "InvalidTool",
        tools_feature::Error::DuplicateTool => "DuplicateTool",
        tools_feature::Error::DuplicateCursor => "DuplicateCursor",
        tools_feature::Error::InconsistentCacheScope => "InconsistentCacheScope",
        tools_feature::Error::PaginationLimitExceeded => "PaginationLimitExceeded",
        tools_feature::Error::ToolLimitExceeded => "ToolLimitExceeded",
        tools_feature::Error::InvalidCallResult => "InvalidCallResult",
        tools_feature::Error::UnsupportedResultType => "UnsupportedResultType",
        tools_feature::Error::InvalidContent => "InvalidContent",
        tools_feature::Error::InvalidInputRequired => "InvalidInputRequired",
        tools_feature::Error::MetadataLimitExceeded => "MetadataLimitExceeded",
        tools_feature::Error::InvalidSchema => "InvalidSchema",
        tools_feature::Error::UnsupportedDialect => "UnsupportedDialect",
        tools_feature::Error::SchemaLimitExceeded => "SchemaLimitExceeded",
        tools_feature::Error::InstanceLimitExceeded => "InstanceLimitExceeded",
        tools_feature::Error::InvalidJson => "InvalidJson",
        tools_feature::Error::InvalidInputResponses => "InvalidInputResponses",
    }
}

#[cfg(test)]
mod tests;
