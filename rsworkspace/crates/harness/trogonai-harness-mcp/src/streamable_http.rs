//! The modern HTTP transport: what one request to a remote MCP server is
//! allowed to carry, and what its answer has to look like.
//!
//! Two rules are checked before anything is dialled, and are checked again
//! every time a configuration file is loaded rather than only when a socket is
//! opened, because a rule that can only be exercised by opening a socket is a
//! rule nothing tests. They live next door in [`crate::endpoint`]. A token only
//! travels over a link a stranger cannot read: `https` always, plain `http`
//! only back to this machine and only on an explicit port, so a hostname typo
//! cannot quietly become a cleartext request somewhere else. And a configured
//! header may not be one this transport sets itself, because overriding
//! `content-length` or `mcp-session-id` is not adding a header, it is breaking
//! the framing or borrowing another session, and nothing downstream would
//! notice.
//!
//! A tool's header annotations are checked when the tool is catalogued rather
//! than when it is called, so a server cannot publish a schema that only fails
//! once somebody uses it. An annotation is only meaningful on a named property,
//! so one anywhere else in the schema is refused rather than ignored: ignoring
//! it would silently drop a header the tool's author believed was being sent. A
//! property whose real shape hides behind `$ref` or a combinator is not the
//! type it claims to be, so the type check proves nothing about it and the
//! annotation is refused. Two properties may not claim one header, compared
//! without regard to case, since a header name is not case sensitive on the
//! wire.
//!
//! An argument that is absent or null projects nothing, because a header that
//! is not sent and a header sent empty mean different things to a server. An
//! argument of the wrong type is refused rather than coerced, and an integer
//! past the JSON-safe range is refused rather than quietly rounded, because a
//! value that cannot be read back as itself is not the value that was asked
//! for.
//!
//! [`SseParser`] holds its own ceilings rather than leaving the caller to check
//! afterwards: a stream that is going to be refused for its size is refused
//! while it arrives rather than once it has all been kept. Every line ending
//! the protocol allows ends one line, and a carriage return followed by a
//! newline ends one line rather than two, including when the pair is split
//! across two chunks. Unknown fields are ignored rather than refused, so a
//! server may add fields without breaking an older client.
//!
//! An event carrying an id is answering something, and if that id is not the
//! request that was sent the call fails rather than accepting somebody else's
//! answer. The one exception is a null-id error during discovery, which is the
//! only way a server can report that it did not recognize the request at all; a
//! null-id *result* stays refused, because that would be an answer with nothing
//! tying it to a question.

use std::collections::BTreeMap;

use futures_util::StreamExt;
use serde_json::{Map, Value};
use trogonai_harness_host::{Clock, HttpError, HttpRequest, HttpTransport, ResponseBody, Timer};

use crate::auth_challenge::collect_authenticate_header;
use crate::contract::{HttpHeader, NotificationSink, Progress, ProgressSink};
use crate::contract::{PrecommitGuard, TransportPrecommit};
use crate::endpoint::{EndpointError, HeaderError, is_http_token, validate_endpoint, validate_static_headers};
use crate::operation_control::{OperationControl, OperationHaltedError};
use crate::protocol_negotiation::MODERN_PROTOCOL_VERSION;

mod constants;
use constants::{
    ENCODED_HEADER_PREFIX, ENCODED_HEADER_SUFFIX, LEGACY_MISSING_SESSION_HEADER_CODE, LEGACY_SESSION_REQUIRED_CODE,
    LEGACY_SESSIONLESS_INVALID_REQUEST_CODE, MODERN_REFUSAL_CODES,
};
pub use constants::{MAX_JSON_SAFE_INTEGER, MAX_SSE_EVENTS, MAX_TOOL_SCHEMA_DEPTH, PROTOCOL_VERSION};

/// What is wrong with a tool's input schema, or with the arguments projected
/// through it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// The schema is not a JSON object, or a place that has to hold one does
    /// not.
    #[error("InvalidToolInputSchema")]
    InvalidToolInputSchema,
    /// The call's arguments are not a JSON object.
    #[error("InvalidToolArguments")]
    InvalidToolArguments,
    /// An argument annotated to travel as a header is not the type the schema
    /// says it is.
    #[error("InvalidProjectedHeaderValue")]
    InvalidProjectedHeaderValue,
    /// The schema nests deeper than [`MAX_TOOL_SCHEMA_DEPTH`].
    #[error("ToolInputSchemaTooDeep")]
    ToolInputSchemaTooDeep,
    /// A header annotation appears somewhere a property cannot be projected
    /// from.
    #[error("InvalidHeaderAnnotationPlacement")]
    InvalidHeaderAnnotationPlacement,
    /// A header annotation names something that is not a valid header name.
    #[error("InvalidHeaderAnnotationName")]
    InvalidHeaderAnnotationName,
    /// A header annotation is on a property whose type cannot become a header.
    #[error("InvalidHeaderAnnotationType")]
    InvalidHeaderAnnotationType,
    /// Two properties are annotated onto the same header.
    #[error("DuplicateHeaderAnnotation")]
    DuplicateHeaderAnnotation,
}

/// Whether every header annotation in `schema_json` is somewhere it can
/// actually be projected from.
///
/// This is asked when a tool is catalogued rather than when it is called, so a
/// server cannot publish a schema that only fails at the moment somebody uses
/// it.
///
/// # Errors
///
/// Returns the [`SchemaError`] describing the first problem found.
pub fn validate_tool_input_schema_headers(schema_json: &str) -> Result<(), SchemaError> {
    let schema: Value = serde_json::from_str(schema_json).map_err(|_| SchemaError::InvalidToolInputSchema)?;
    validate_tool_input_schema_value(&schema)
}

/// Whether every header annotation in an already-parsed schema is in a place it
/// can be projected from.
///
/// An annotation is only meaningful on a named property, so one anywhere else
/// in the schema is a mistake rather than something to ignore: ignoring it
/// would silently drop a header the tool's author believed was being sent.
///
/// # Errors
///
/// Returns the [`SchemaError`] describing the first problem found.
pub fn validate_tool_input_schema_value(value: &Value) -> Result<(), SchemaError> {
    let Some(object) = value.as_object() else {
        return Err(SchemaError::InvalidToolInputSchema);
    };
    for (key, child) in object {
        if key == "properties" {
            continue;
        }
        if key == "x-mcp-header" || contains_header_annotation(child, 0)? {
            return Err(SchemaError::InvalidHeaderAnnotationPlacement);
        }
    }

    let Some(properties) = object.get("properties") else {
        return Ok(());
    };
    let Some(properties) = properties.as_object() else {
        return Err(SchemaError::InvalidToolInputSchema);
    };
    let mut names = Vec::new();
    validate_property_annotations(properties, &mut names, 0)
}

/// The three JSON types a property may be projected into a header from.
fn projectable_type(type_value: &Value) -> Option<&str> {
    match type_value.as_str() {
        Some(name @ ("string" | "integer" | "boolean")) => Some(name),
        _ => None,
    }
}

/// Whether every annotation under `properties` is well formed and names a
/// header nothing else already claims.
fn validate_property_annotations<'schema>(
    properties: &'schema Map<String, Value>,
    names: &mut Vec<&'schema str>,
    depth: usize,
) -> Result<(), SchemaError> {
    if depth >= MAX_TOOL_SCHEMA_DEPTH {
        return Err(SchemaError::ToolInputSchemaTooDeep);
    }

    for child in properties.values() {
        let Some(property) = child.as_object() else {
            if contains_header_annotation(child, 0)? {
                return Err(SchemaError::InvalidHeaderAnnotationPlacement);
            }
            continue;
        };

        if let Some(annotation) = property.get("x-mcp-header") {
            let Some(header_name) = annotation.as_str().filter(|name| is_http_token(name)) else {
                return Err(SchemaError::InvalidHeaderAnnotationName);
            };
            let type_value = property.get("type").ok_or(SchemaError::InvalidHeaderAnnotationType)?;
            if projectable_type(type_value).is_none() {
                return Err(SchemaError::InvalidHeaderAnnotationType);
            }
            // A property whose real shape lives behind a reference or a
            // combinator is not the type it claims to be, so the type check
            // above proves nothing about it.
            if ["$ref", "allOf", "anyOf", "oneOf"]
                .iter()
                .any(|key| property.contains_key(*key))
            {
                return Err(SchemaError::InvalidHeaderAnnotationType);
            }
            if names.iter().any(|name| name.eq_ignore_ascii_case(header_name)) {
                return Err(SchemaError::DuplicateHeaderAnnotation);
            }
            names.push(header_name);
        }

        if let Some(nested) = property.get("properties") {
            let Some(nested) = nested.as_object() else {
                return Err(SchemaError::InvalidToolInputSchema);
            };
            validate_property_annotations(nested, names, depth + 1)?;
        }

        for (key, value) in property {
            if key == "x-mcp-header" || key == "properties" {
                continue;
            }
            if contains_header_annotation(value, 0)? {
                return Err(SchemaError::InvalidHeaderAnnotationPlacement);
            }
        }
    }

    Ok(())
}

/// Whether a header annotation appears anywhere inside `value`.
///
/// # Errors
///
/// Returns [`SchemaError::ToolInputSchemaTooDeep`] when the value nests deeper
/// than [`MAX_TOOL_SCHEMA_DEPTH`].
pub fn contains_header_annotation(value: &Value, depth: usize) -> Result<bool, SchemaError> {
    if depth >= MAX_TOOL_SCHEMA_DEPTH {
        return Err(SchemaError::ToolInputSchemaTooDeep);
    }
    match value {
        Value::Object(object) => {
            if object.contains_key("x-mcp-header") {
                return Ok(true);
            }
            for child in object.values() {
                if contains_header_annotation(child, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Value::Array(items) => {
            for item in items {
                if contains_header_annotation(item, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// The headers a call's arguments project into, going by the tool's schema.
///
/// The schema is validated first: a call is never the moment to discover that
/// the tool was published with a header annotation in an impossible place.
///
/// # Errors
///
/// Returns the [`SchemaError`] describing the first problem found in the schema
/// or in the arguments.
pub fn projected_headers(
    schema_json: &str,
    request_params: &Map<String, Value>,
) -> Result<Vec<HttpHeader>, SchemaError> {
    let schema: Value = serde_json::from_str(schema_json).map_err(|_| SchemaError::InvalidToolInputSchema)?;
    validate_tool_input_schema_value(&schema)?;

    let arguments = request_params
        .get("arguments")
        .and_then(Value::as_object)
        .ok_or(SchemaError::InvalidToolArguments)?;
    let object = schema.as_object().ok_or(SchemaError::InvalidToolInputSchema)?;
    let mut headers = Vec::new();
    let Some(properties) = object.get("properties") else {
        return Ok(headers);
    };
    let Some(properties) = properties.as_object() else {
        return Err(SchemaError::InvalidToolInputSchema);
    };
    append_projected_properties(&mut headers, properties, arguments, 0)?;
    Ok(headers)
}

/// The header value one annotated argument becomes.
fn projected_value(declared_type: &str, argument: &Value) -> Result<String, SchemaError> {
    match declared_type {
        "string" => argument
            .as_str()
            .map(str::to_owned)
            .ok_or(SchemaError::InvalidProjectedHeaderValue),
        "integer" => argument
            .as_i64()
            .filter(|number| number.abs() <= MAX_JSON_SAFE_INTEGER)
            .map(|number| number.to_string())
            .ok_or(SchemaError::InvalidProjectedHeaderValue),
        _ => argument
            .as_bool()
            .map(|flag| if flag { "true" } else { "false" }.to_owned())
            .ok_or(SchemaError::InvalidProjectedHeaderValue),
    }
}

/// Walks the schema and the arguments together, collecting the headers.
///
/// An argument that is absent or null projects nothing, because a header that
/// is not sent and a header sent empty mean different things to a server.
fn append_projected_properties(
    headers: &mut Vec<HttpHeader>,
    properties: &Map<String, Value>,
    arguments: &Map<String, Value>,
    depth: usize,
) -> Result<(), SchemaError> {
    if depth >= MAX_TOOL_SCHEMA_DEPTH {
        return Err(SchemaError::ToolInputSchemaTooDeep);
    }

    for (name, child) in properties {
        let Some(property) = child.as_object() else {
            continue;
        };
        let Some(argument) = arguments.get(name).filter(|value| !value.is_null()) else {
            continue;
        };

        if let Some(annotation) = property.get("x-mcp-header") {
            let declared_type = property
                .get("type")
                .and_then(projectable_type)
                .ok_or(SchemaError::InvalidHeaderAnnotationType)?;
            let annotation = annotation.as_str().ok_or(SchemaError::InvalidHeaderAnnotationName)?;
            headers.push(HttpHeader {
                name: format!("Mcp-Param-{annotation}"),
                value: encode_header_value(&projected_value(declared_type, argument)?),
            });
        }

        let Some(nested) = property.get("properties") else {
            continue;
        };
        let Some(nested) = nested.as_object() else {
            return Err(SchemaError::InvalidToolInputSchema);
        };
        let Some(nested_arguments) = argument.as_object() else {
            // The argument cannot be walked, so any header underneath it would
            // silently go missing. Refusing is the only honest answer.
            if contains_header_annotation(property.get("properties").unwrap_or(&Value::Null), depth + 1)? {
                return Err(SchemaError::InvalidProjectedHeaderValue);
            }
            continue;
        };
        append_projected_properties(headers, nested, nested_arguments, depth + 1)?;
    }

    Ok(())
}

/// Escapes a header value that cannot travel as itself.
///
/// Anything outside printable ASCII, anything with leading or trailing space,
/// and anything that already looks escaped is wrapped, so a value can never be
/// mistaken for framing and an escaped-looking value can never be taken for one
/// that was escaped.
#[must_use]
pub fn encode_header_value(value: &str) -> String {
    if needs_header_encoding(value) {
        format!(
            "{ENCODED_HEADER_PREFIX}{}{ENCODED_HEADER_SUFFIX}",
            trogonai_harness_text::base64::encode(value.as_bytes())
        )
    } else {
        value.to_owned()
    }
}

/// Whether a header value has to be escaped before it is sent.
#[must_use]
pub fn needs_header_encoding(value: &str) -> bool {
    if value.starts_with(ENCODED_HEADER_PREFIX) {
        return true;
    }
    let bytes = value.as_bytes();
    if let (Some(first), Some(last)) = (bytes.first(), bytes.last())
        && (matches!(first, b' ' | b'\t') || matches!(last, b' ' | b'\t'))
    {
        return true;
    }
    bytes.iter().any(|byte| !(0x20..=0x7e).contains(byte))
}

/// The two content types this transport answers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaType {
    /// One JSON body, which is the whole answer.
    Json,
    /// An event stream the answer arrives somewhere inside.
    Sse,
}

/// Which of the two content types a `Content-Type` header names, if either.
#[must_use]
pub fn parse_media_type(value: &str) -> Option<MediaType> {
    let media_type = value.split(';').next().unwrap_or(value).trim_matches([' ', '\t']);
    if media_type.eq_ignore_ascii_case("application/json") {
        return Some(MediaType::Json);
    }
    if media_type.eq_ignore_ascii_case("text/event-stream") {
        return Some(MediaType::Sse);
    }
    None
}

/// What is wrong with an event stream's shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SseParseError {
    /// The stream is longer than the caller allowed.
    #[error("ResponseTooLarge")]
    ResponseTooLarge,
    /// One event is longer than the caller allowed.
    #[error("SseEventTooLarge")]
    SseEventTooLarge,
    /// The stream carried more events than the caller allowed.
    #[error("TooManySseEvents")]
    TooManySseEvents,
    /// The stream ended part way through an event.
    #[error("BrokenSseStream")]
    BrokenSseStream,
}

/// One complete event lifted out of the stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    /// The event's data, with its `data:` prefixes stripped and its
    /// continuation lines joined by newlines.
    pub data: String,
}

/// Cuts an event stream into events as its bytes arrive.
///
/// The parser holds the ceilings rather than the caller checking them
/// afterwards, because a stream that is going to be refused for its size should
/// be refused while it is arriving rather than once it has all been kept.
#[derive(Clone, Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    data: Vec<u8>,
    total_bytes: usize,
    event_count: usize,
    max_total_bytes: usize,
    max_event_bytes: usize,
    max_events: usize,
    pending_cr: bool,
}

impl SseParser {
    /// A parser that will refuse anything past the given ceilings.
    #[must_use]
    pub const fn new(max_total_bytes: usize, max_event_bytes: usize, max_events: usize) -> Self {
        Self {
            line: Vec::new(),
            data: Vec::new(),
            total_bytes: 0,
            event_count: 0,
            max_total_bytes,
            max_event_bytes,
            max_events,
            pending_cr: false,
        }
    }

    /// Takes in the next chunk of the stream, appending whatever events it
    /// completes.
    ///
    /// The chunk is bytes rather than text because a stream arrives in pieces
    /// that need not fall on character boundaries. All three line endings end a
    /// line, and a carriage return followed by a newline ends one line rather
    /// than two, including when the pair is split across two chunks.
    ///
    /// # Errors
    ///
    /// Returns the [`SseParseError`] for whichever ceiling the stream crossed.
    pub fn feed(&mut self, chunk: &[u8], events: &mut Vec<SseEvent>) -> Result<(), SseParseError> {
        self.total_bytes = self
            .total_bytes
            .checked_add(chunk.len())
            .ok_or(SseParseError::ResponseTooLarge)?;
        if self.total_bytes > self.max_total_bytes {
            return Err(SseParseError::ResponseTooLarge);
        }

        for byte in chunk {
            if self.pending_cr {
                self.pending_cr = false;
                if *byte == b'\n' {
                    continue;
                }
            }
            if *byte == b'\r' || *byte == b'\n' {
                self.process_line(events)?;
                self.pending_cr = *byte == b'\r';
                continue;
            }
            if self.line.len() >= self.max_event_bytes {
                return Err(SseParseError::SseEventTooLarge);
            }
            self.line.push(*byte);
        }
        Ok(())
    }

    /// Checks the stream ended between events rather than inside one.
    ///
    /// # Errors
    ///
    /// Returns [`SseParseError::BrokenSseStream`] when a partial line or a
    /// partial event was still being collected.
    pub fn finish(&self) -> Result<(), SseParseError> {
        if self.line.is_empty() && self.data.is_empty() {
            Ok(())
        } else {
            Err(SseParseError::BrokenSseStream)
        }
    }

    /// Acts on one complete line.
    ///
    /// A blank line ends an event, a line starting with a colon is a comment,
    /// and only `data` fields are collected: every other field this protocol
    /// carries is ignored rather than refused, so a server may add fields
    /// without breaking an older client.
    ///
    /// Bytes that are not text are replaced rather than refused. An event that
    /// is not valid text was never going to be valid JSON either, so it is left
    /// to fail as the malformed event it is.
    fn process_line(&mut self, events: &mut Vec<SseEvent>) -> Result<(), SseParseError> {
        let line = std::mem::take(&mut self.line);
        if line.is_empty() {
            if self.data.is_empty() {
                return Ok(());
            }
            self.event_count = self.event_count.checked_add(1).ok_or(SseParseError::TooManySseEvents)?;
            if self.event_count > self.max_events {
                return Err(SseParseError::TooManySseEvents);
            }
            events.push(SseEvent {
                data: String::from_utf8_lossy(&std::mem::take(&mut self.data)).into_owned(),
            });
            return Ok(());
        }
        if line.first() == Some(&b':') {
            return Ok(());
        }

        let separator = line.iter().position(|byte| *byte == b':');
        let (field, value) = separator.map_or((line.as_slice(), [].as_slice()), |index| {
            let value = &line[index + 1..];
            (&line[..index], value.strip_prefix(b" ").unwrap_or(value))
        });
        if field != b"data" {
            return Ok(());
        }
        let joiner = usize::from(!self.data.is_empty());
        let next_len = self
            .data
            .len()
            .checked_add(joiner + value.len())
            .ok_or(SseParseError::SseEventTooLarge)?;
        if next_len > self.max_event_bytes {
            return Err(SseParseError::SseEventTooLarge);
        }
        if joiner == 1 {
            self.data.push(b'\n');
        }
        self.data.extend_from_slice(value);
        Ok(())
    }
}

/// What one event in the stream turned out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SseOutcome {
    /// Something the server wanted to say, which is not the answer.
    Notification,
    /// A report of how far along the answer is.
    Progress,
    /// The answer.
    Final,
}

/// What is wrong with one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SseEventError {
    /// The event is not a JSON-RPC message.
    #[error("InvalidSseEvent")]
    InvalidSseEvent,
    /// The event answers a request other than the one that was sent.
    #[error("MismatchedResponseId")]
    MismatchedResponseId,
    /// The server asked the runtime for something on this stream, which this transport
    /// does not answer.
    #[error("UnsupportedServerRequest")]
    UnsupportedServerRequest,
}

/// Everything one event may carry to the caller.
#[derive(Clone, Copy)]
pub struct EventSinks<'sinks> {
    /// Where progress reports go.
    pub progress: Option<&'sinks dyn ProgressSink>,
    /// Where notifications go.
    pub notifications: Option<&'sinks dyn NotificationSink>,
}

impl std::fmt::Debug for EventSinks<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EventSinks")
            .field("progress", &self.progress.is_some())
            .field("notifications", &self.notifications.is_some())
            .finish()
    }
}

/// Decides what one event is, and hands it to whichever sink wants it.
///
/// An event carrying an id is answering something. If that id is not the
/// request that was sent, the stream is not the one it claims to be, and the
/// call fails rather than accepting somebody else's answer.
///
/// # Errors
///
/// Returns the [`SseEventError`] describing what is wrong with the event.
pub fn classify_sse_event(data: &str, request_id: i64, sinks: EventSinks<'_>) -> Result<SseOutcome, SseEventError> {
    let parsed: Value = serde_json::from_str(data).map_err(|_| SseEventError::InvalidSseEvent)?;
    let object = parsed.as_object().ok_or(SseEventError::InvalidSseEvent)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(SseEventError::InvalidSseEvent);
    }

    if let Some(id_value) = object.get("id") {
        if id_value.as_i64() != Some(request_id) {
            return Err(SseEventError::MismatchedResponseId);
        }
        if object.contains_key("result") || object.contains_key("error") {
            return Ok(SseOutcome::Final);
        }
        return Err(SseEventError::UnsupportedServerRequest);
    }

    let method = object
        .get("method")
        .and_then(Value::as_str)
        .ok_or(SseEventError::InvalidSseEvent)?;
    if method != "notifications/progress" {
        if let Some(sink) = sinks.notifications {
            sink.notify(&parsed);
        }
        return Ok(SseOutcome::Notification);
    }

    let Some(params) = object.get("params").and_then(Value::as_object) else {
        return Ok(SseOutcome::Notification);
    };
    if params.get("progressToken").and_then(Value::as_i64) != Some(request_id) {
        return Ok(SseOutcome::Notification);
    }
    let Some(progress) = params.get("progress").and_then(json_number_as_f64) else {
        return Ok(SseOutcome::Notification);
    };
    if let Some(sink) = sinks.progress {
        sink.report(&Progress {
            progress,
            total: params.get("total").and_then(json_number_as_f64),
            message: params.get("message").and_then(Value::as_str).map(str::to_owned),
        });
    }
    Ok(SseOutcome::Progress)
}

/// A JSON number as a float, whichever way it was written.
#[must_use]
pub fn json_number_as_f64(value: &Value) -> Option<f64> {
    value.as_f64()
}

/// Which body reader the transport uses for a response head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpResponseBodyFraming {
    /// Read exactly `Content-Length` bytes.
    ContentLength,
    /// Read until the response ends.
    Standard,
}

/// Picks the reader shape from transfer encoding and content length.
///
/// Only a known `Content-Length` with no transfer encoding uses the bounded
/// reader; everything else keeps the standard body path.
#[must_use]
pub fn mcp_response_body_framing(
    transfer_encoding_chunked: bool,
    content_length: Option<u64>,
) -> McpResponseBodyFraming {
    if !transfer_encoding_chunked && content_length.is_some() {
        McpResponseBodyFraming::ContentLength
    } else {
        McpResponseBodyFraming::Standard
    }
}

/// Whether a JSON-RPC object is a legacy discovery compatibility error.
#[must_use]
pub fn is_legacy_discovery_compatibility_error(object: &Map<String, Value>) -> bool {
    if object.contains_key("result") {
        return false;
    }
    let Some(error_value) = object.get("error") else {
        return false;
    };
    let Some(error_object) = error_value.as_object() else {
        return false;
    };
    let Some(code) = error_object.get("code").and_then(Value::as_i64) else {
        return false;
    };
    let Some(message) = error_object.get("message").and_then(Value::as_str) else {
        return false;
    };
    (code == LEGACY_SESSIONLESS_INVALID_REQUEST_CODE && message == "invalid request")
        || (code == LEGACY_SESSION_REQUIRED_CODE && message == "Bad Request: Mcp-Session-Id header is required")
        || (code == LEGACY_MISSING_SESSION_HEADER_CODE
            && message == "Missing required Mcp-Session-Id header. Non-initialize requests must include a session ID.")
}

/// What is wrong with the body that claims to be the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResponseError {
    /// The body is not a JSON-RPC response.
    #[error("InvalidJsonResponse")]
    InvalidJsonResponse,
    /// The body answers a request other than the one that was sent.
    #[error("MismatchedResponseId")]
    MismatchedResponseId,
}

/// Checks a body really is the answer to the request that was sent.
///
/// During discovery a server that does not recognize the request may answer
/// with a null id, which is the only way it can report the failure at all. That
/// one shape is accepted when `allow_null_error_id` says the caller is
/// discovering, and only for an error: a null-id *result* would be an answer
/// with nothing tying it to a question.
///
/// # Errors
///
/// Returns the [`ResponseError`] describing what is wrong with the body.
pub fn validate_final_response(body: &str, request_id: i64, allow_null_error_id: bool) -> Result<(), ResponseError> {
    let parsed: Value = serde_json::from_str(body).map_err(|_| ResponseError::InvalidJsonResponse)?;
    let object = parsed.as_object().ok_or(ResponseError::InvalidJsonResponse)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(ResponseError::InvalidJsonResponse);
    }
    let Some(id_value) = object.get("id") else {
        if allow_null_error_id && is_legacy_discovery_compatibility_error(object) {
            return Ok(());
        }
        return Err(ResponseError::InvalidJsonResponse);
    };
    let has_result = object.contains_key("result");
    let has_error = object.contains_key("error");
    let matching_id = id_value.as_i64() == Some(request_id);
    let classifiable_discovery_error = allow_null_error_id && id_value.is_null() && has_error && !has_result;
    if !matching_id && !classifiable_discovery_error {
        return Err(ResponseError::MismatchedResponseId);
    }
    if !has_result && !has_error {
        return Err(ResponseError::InvalidJsonResponse);
    }
    Ok(())
}

/// The body of a request is not one this transport recognizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("InvalidModernRequest")]
pub struct InvalidModernRequestError;

/// What a well-formed modern request says about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestInfo<'request> {
    /// The request's id.
    pub id: i64,
    /// The method being called.
    pub method: &'request str,
    /// The tool being called, for `tools/call` and nothing else.
    pub name: Option<&'request str>,
}

/// Reads a modern request's identity out of its body.
///
/// Everything the modern protocol makes mandatory is mandatory here: the
/// version, the client's name and version, and its capabilities. A request
/// missing any of them is not a modern request, and guessing what the sender
/// meant is how a version negotiation stops meaning anything.
///
/// # Errors
///
/// Returns [`InvalidModernRequestError`] when anything the protocol requires is
/// missing or is the wrong shape.
pub fn modern_request_info(value: &Value) -> Result<RequestInfo<'_>, InvalidModernRequestError> {
    let object = value.as_object().ok_or(InvalidModernRequestError)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(InvalidModernRequestError);
    }
    let id = object
        .get("id")
        .and_then(Value::as_i64)
        .ok_or(InvalidModernRequestError)?;
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
        .ok_or(InvalidModernRequestError)?;
    let params = object
        .get("params")
        .and_then(Value::as_object)
        .ok_or(InvalidModernRequestError)?;
    let meta = params
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or(InvalidModernRequestError)?;
    if meta
        .get("io.modelcontextprotocol/protocolVersion")
        .and_then(Value::as_str)
        != Some(PROTOCOL_VERSION)
    {
        return Err(InvalidModernRequestError);
    }
    let client_info = meta
        .get("io.modelcontextprotocol/clientInfo")
        .and_then(Value::as_object)
        .ok_or(InvalidModernRequestError)?;
    for field in ["name", "version"] {
        if client_info.get(field).and_then(Value::as_str).is_none_or(str::is_empty) {
            return Err(InvalidModernRequestError);
        }
    }
    if !meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_some_and(Value::is_object)
    {
        return Err(InvalidModernRequestError);
    }

    let name = if method == "tools/call" {
        Some(
            params
                .get("name")
                .and_then(Value::as_str)
                .ok_or(InvalidModernRequestError)?,
        )
    } else {
        None
    };

    Ok(RequestInfo { id, method, name })
}

/// How the server refused the credentials the request carried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AuthRejection {
    /// It did not refuse them.
    #[default]
    None,
    /// It does not know who is asking.
    Unauthorized,
    /// It knows who is asking and they may not ask for this.
    InsufficientScope,
}

/// Reads an authorization refusal out of a non-JSON-RPC discovery body.
#[must_use]
pub fn discovery_authentication_rejection(body: &str) -> AuthRejection {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return AuthRejection::None;
    };
    let Some(object) = parsed.as_object() else {
        return AuthRejection::None;
    };
    if object.contains_key("jsonrpc") {
        return AuthRejection::None;
    }
    let Some(status) = object.get("error").and_then(Value::as_i64) else {
        return AuthRejection::None;
    };
    let Some(reason) = object.get("reason").and_then(Value::as_str) else {
        return AuthRejection::None;
    };
    if status == 401 && reason == "Unauthorized" {
        AuthRejection::Unauthorized
    } else if status == 403 && reason == "Forbidden" {
        AuthRejection::InsufficientScope
    } else {
        AuthRejection::None
    }
}

/// What the server answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PostResponse {
    /// The answer's body, empty when the answer was a refusal rather than a
    /// result.
    pub body: String,
    /// The server refused the protocol version the request named.
    pub version_error: bool,
    /// The server has nothing at this address, which during discovery means it
    /// does not speak this protocol rather than that something went wrong.
    pub discovery_mismatch_status: bool,
    /// How the server refused the credentials, if it did.
    pub auth_rejection: AuthRejection,
    /// The challenge the server answered with, which says what it would accept.
    pub www_authenticate: Option<String>,
}

/// How much of an answer this call is willing to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResponseLimits {
    /// The most bytes the whole answer may run to.
    pub max_response_bytes: usize,
    /// The most bytes any one event may run to.
    pub max_event_bytes: usize,
}

/// Which non-success answers this caller can read as answers.
///
/// Both are only ever true while working out what a server is: outside
/// discovery, a refusal is a failure and reading it as an answer would hide it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusAllowances {
    /// A rejected protocol version is an answer rather than a failure.
    pub version_error: bool,
    /// Nothing at this address is an answer rather than a failure.
    pub discovery_mismatch: bool,
}

/// Everything one request says about itself.
#[derive(Clone, Copy, Debug)]
pub struct PostOptions<'call> {
    /// Where to send it.
    pub url: &'call str,
    /// The headers the server was configured with.
    pub static_headers: &'call [HttpHeader],
    /// The JSON-RPC request.
    pub request_body: &'call str,
    /// The called tool's input schema, which decides what travels as a header.
    pub input_schema_json: Option<&'call str>,
    /// How much of the answer to keep.
    pub limits: ResponseLimits,
    /// Which refusals to read as answers.
    pub allowances: StatusAllowances,
    /// Where progress and notifications go while the answer is arriving.
    pub sinks: EventSinks<'call>,
    /// Whether the stream is expected to stay open, which lifts the ceilings
    /// that assume an answer arrives and the stream ends.
    pub long_lived: bool,
    /// When to give up, and who may say so.
    pub control: OperationControl<'call>,
}

/// The host capabilities one request needs.
#[derive(Clone, Copy)]
pub struct PostSeams<'call> {
    /// Sends the request.
    pub http: &'call dyn HttpTransport,
    /// Reads the time the deadline is measured against.
    pub clock: &'call dyn Clock,
    /// Waits between checks of the deadline and the give-up flags.
    pub timer: &'call dyn Timer,
}

impl std::fmt::Debug for PostSeams<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PostSeams").finish_non_exhaustive()
    }
}

/// Why a request did not produce an answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PostError {
    /// The address is not one a token may be sent to.
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
    /// A configured header is not one that may be sent.
    #[error(transparent)]
    Header(#[from] HeaderError),
    /// The schema or the arguments would not project.
    #[error(transparent)]
    Schema(#[from] SchemaError),
    /// The body is not a modern request.
    #[error(transparent)]
    Request(#[from] InvalidModernRequestError),
    /// The event stream did not hold together.
    #[error(transparent)]
    SseStream(#[from] SseParseError),
    /// One event did not hold together.
    #[error(transparent)]
    SseEvent(#[from] SseEventError),
    /// The final body did not hold together.
    #[error(transparent)]
    Response(#[from] ResponseError),
    /// The host could not carry the request.
    #[error(transparent)]
    Transport(#[from] HttpError),
    /// A ceiling of zero would refuse every answer, including a correct one.
    #[error("InvalidResponseLimit")]
    InvalidResponseLimit,
    /// Somebody gave up on the request.
    #[error("Cancelled")]
    Cancelled,
    /// The request ran past its deadline.
    #[error("McpRequestTimedOut")]
    McpRequestTimedOut,
    /// Whoever holds the right to publish this request declined to hand it
    /// over.
    #[error("{0}")]
    PrecommitRefused(String),
    /// A tool call arrived without the schema that decides its headers.
    #[error("MissingToolInputSchema")]
    MissingToolInputSchema,
    /// Something other than a tool call arrived with a tool's schema.
    #[error("UnexpectedToolInputSchema")]
    UnexpectedToolInputSchema,
    /// The server answered by naming somewhere else to look.
    #[error("RedirectNotAllowed")]
    RedirectNotAllowed,
    /// The server answered with a status this call cannot read.
    #[error("UnexpectedHttpStatus")]
    UnexpectedHttpStatus,
    /// The answer is encoded in a way this transport does not decode.
    #[error("UnsupportedContentEncoding")]
    UnsupportedContentEncoding,
    /// The answer does not say what it is.
    #[error("MissingContentType")]
    MissingContentType,
    /// The answer says it is something this transport does not read.
    #[error("UnsupportedContentType")]
    UnsupportedContentType,
    /// The answer is longer than this call agreed to keep.
    #[error("ResponseTooLarge")]
    ResponseTooLarge,
    /// The stream ended without ever carrying the answer.
    #[error("MissingFinalResponse")]
    MissingFinalResponse,
}

/// The request a modern call turns into, before it is sent.
struct PreparedRequest {
    headers: Vec<HttpHeader>,
    id: i64,
    is_discovery: bool,
}

/// Assembles the headers one request travels with.
///
/// A tool call must arrive with the schema that decides which of its arguments
/// travel as headers, and anything that is not a tool call must arrive without
/// one: a schema handed to a call it does not describe is a mix-up, and
/// projecting from it would put another tool's arguments on the wire.
fn prepare_request(options: PostOptions<'_>) -> Result<PreparedRequest, PostError> {
    let parsed: Value = serde_json::from_str(options.request_body).map_err(|_| InvalidModernRequestError)?;
    let info = modern_request_info(&parsed)?;
    let is_discovery = info.method == "server/discover";

    let mut headers = vec![
        HttpHeader {
            name: "Accept".to_owned(),
            value: "application/json, text/event-stream".to_owned(),
        },
        HttpHeader {
            name: "MCP-Protocol-Version".to_owned(),
            value: PROTOCOL_VERSION.to_owned(),
        },
        HttpHeader {
            name: "Mcp-Method".to_owned(),
            value: info.method.to_owned(),
        },
    ];
    if let Some(name) = info.name {
        headers.push(HttpHeader {
            name: "Mcp-Name".to_owned(),
            value: encode_header_value(name),
        });
    }
    headers.extend(options.static_headers.iter().cloned());

    if info.method == "tools/call" {
        let schema_json = options.input_schema_json.ok_or(PostError::MissingToolInputSchema)?;
        let params = parsed
            .get("params")
            .and_then(Value::as_object)
            .ok_or(InvalidModernRequestError)?;
        headers.extend(projected_headers(schema_json, params)?);
    } else if options.input_schema_json.is_some() {
        return Err(PostError::UnexpectedToolInputSchema);
    }

    Ok(PreparedRequest {
        headers,
        id: info.id,
        is_discovery,
    })
}

/// Holds the right to publish one request for exactly as long as the sending
/// lasts.
///
/// Dropping this does the same, so a request the deadline or a give-up flag ends does not leave
/// the right to publish held by nobody.
struct PrecommitHold<'call, G: PrecommitGuard> {
    precommit: Option<&'call mut TransportPrecommit<G>>,
}

impl<G: PrecommitGuard> PrecommitHold<'_, G>
where
    G::Error: std::fmt::Display,
{
    async fn acquire(&mut self) -> Result<(), PostError> {
        let Some(precommit) = self.precommit.as_deref_mut() else {
            return Ok(());
        };
        precommit
            .acquire()
            .await
            .map_err(|refusal| PostError::PrecommitRefused(refusal.to_string()))
    }

    fn release(&mut self) {
        if let Some(precommit) = self.precommit.as_deref_mut() {
            precommit.release();
        }
    }
}

impl<G: PrecommitGuard> Drop for PrecommitHold<'_, G> {
    fn drop(&mut self) {
        if let Some(precommit) = self.precommit.as_deref_mut() {
            precommit.release();
        }
    }
}

/// The current time in Unix milliseconds, or zero when the host has no clock to
/// speak of.
#[must_use]
pub fn now_ms(clock: &dyn Clock) -> i64 {
    trogonai_harness_types::UnixMillis::from_system_time(clock.now())
        .map_or(0, trogonai_harness_types::UnixMillis::as_millis)
}

/// Sends one request and reads its answer.
///
/// Both rules that can be checked without dialling are checked first, and the
/// deadline and the give-up flags are read before the socket is touched: a
/// request that was already abandoned should not reach the server at all.
///
/// The request races a watchdog that watches the deadline and both give-up
/// flags, so a server that accepts the connection and then says nothing does
/// not hold the call open past the moment it stopped being wanted.
///
/// # Errors
///
/// Returns the [`PostError`] describing what stopped the request.
pub async fn post<G>(
    seams: PostSeams<'_>,
    options: PostOptions<'_>,
    precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<PostResponse, PostError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    validate_endpoint(options.url)?;
    validate_static_headers(options.static_headers)?;
    if options.limits.max_response_bytes == 0 || options.limits.max_event_bytes == 0 {
        return Err(PostError::InvalidResponseLimit);
    }
    halted(options.control.check(crate::stdio::elapsed_millis(seams.clock)))?;

    let request = Box::pin(post_core(seams, options, precommit));
    let watchdog = Box::pin(watch_for_abandonment(seams, options.control));
    match futures_util::future::select(request, watchdog).await {
        futures_util::future::Either::Left((answer, _)) => {
            if options.control.sources.cancelled() {
                return Err(PostError::Cancelled);
            }
            answer
        }
        futures_util::future::Either::Right((halt, _)) => Err(halt),
    }
}

/// Resolves once the request has stopped being wanted.
///
/// It never resolves any other way, which is what makes it safe to race against
/// the request: whichever finishes first is the answer.
async fn watch_for_abandonment(seams: PostSeams<'_>, control: OperationControl<'_>) -> PostError {
    loop {
        if let Err(halt) = control.check(crate::stdio::elapsed_millis(seams.clock)) {
            return match halt {
                OperationHaltedError::Cancelled(_) => PostError::Cancelled,
                OperationHaltedError::TimedOut => PostError::McpRequestTimedOut,
            };
        }
        seams.timer.sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Turns an operation's halt into the error this transport reports.
fn halted(outcome: Result<(), OperationHaltedError>) -> Result<(), PostError> {
    match outcome {
        Ok(()) => Ok(()),
        Err(OperationHaltedError::Cancelled(_)) => Err(PostError::Cancelled),
        Err(OperationHaltedError::TimedOut) => Err(PostError::McpRequestTimedOut),
    }
}

/// The answer a refusal of the request's credentials turns into.
fn auth_refusal(status: u16, headers: &BTreeMap<String, String>) -> Option<PostResponse> {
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
    Some(PostResponse {
        auth_rejection: if status == 401 {
            AuthRejection::Unauthorized
        } else {
            AuthRejection::InsufficientScope
        },
        www_authenticate: challenge,
        ..PostResponse::default()
    })
}

/// Sends the request and reads whichever kind of answer comes back.
async fn post_core<G>(
    seams: PostSeams<'_>,
    options: PostOptions<'_>,
    precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<PostResponse, PostError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    let prepared = prepare_request(options)?;

    let mut request = HttpRequest::post_json(options.url, options.request_body.to_owned())
        .unredirected()
        .header("accept-encoding", "identity");
    for header in prepared.headers {
        request = request.header(header.name, header.value);
    }

    let mut hold = PrecommitHold { precommit };
    hold.acquire().await?;
    let response = seams.http.send(request).await;
    hold.release();
    let response = response?;

    if (300..400).contains(&response.status) {
        return Err(PostError::RedirectNotAllowed);
    }
    if let Some(refusal) = auth_refusal(response.status, &response.headers) {
        return Ok(refusal);
    }

    let version_error = options.allowances.version_error && response.status == 400;
    let discovery_mismatch_status =
        options.allowances.discovery_mismatch && (response.status == 404 || response.status == 405);
    if response.status != 200 && !version_error && !discovery_mismatch_status {
        return Err(PostError::UnexpectedHttpStatus);
    }
    if response
        .headers
        .get("content-encoding")
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
    {
        return Err(PostError::UnsupportedContentEncoding);
    }
    if discovery_mismatch_status {
        return Ok(legacy_server());
    }
    if version_error && prepared.is_discovery {
        return discovery_refusal(response.body, prepared.id, options.limits.max_response_bytes).await;
    }

    let content_type = response
        .headers
        .get("content-type")
        .ok_or(PostError::MissingContentType)?;
    let media_type = parse_media_type(content_type).ok_or(PostError::UnsupportedContentType)?;
    if version_error && media_type != MediaType::Json {
        return Err(PostError::UnsupportedContentType);
    }

    let (body, auth_rejection) = if media_type == MediaType::Json {
        read_json_response_classified_from_stream(
            response.body,
            prepared.id,
            options.limits.max_response_bytes,
            prepared.is_discovery,
        )
        .await?
    } else {
        let body = read_sse_response(response.body, prepared.id, options).await?;
        (body, AuthRejection::None)
    };
    Ok(PostResponse {
        body,
        version_error,
        discovery_mismatch_status,
        auth_rejection,
        ..PostResponse::default()
    })
}

/// The answer that says the server predates `server/discover`.
fn legacy_server() -> PostResponse {
    PostResponse {
        discovery_mismatch_status: true,
        ..PostResponse::default()
    }
}

/// Reads a `400` to `server/discover` and decides which era the server is in.
///
/// Per the 2026-07-28 Streamable HTTP binding, only a recognized modern
/// JSON-RPC error for this request keeps the client modern; an empty body, a
/// body in any other format, or any other error means a legacy server, and the
/// client falls back to `initialize`. Legacy servers answer in many shapes
/// (the Python SDK, for one, sends a string id no request could have had), so
/// matching their wording would miss whichever one was not listed.
async fn discovery_refusal(
    body: ResponseBody,
    request_id: i64,
    max_response_bytes: usize,
) -> Result<PostResponse, PostError> {
    let body = collect_body(body, max_response_bytes).await?;
    let auth_rejection = discovery_authentication_rejection(&body);
    if auth_rejection == AuthRejection::None && !is_modern_discovery_error(&body, request_id) {
        return Ok(legacy_server());
    }
    Ok(PostResponse {
        body,
        version_error: true,
        auth_rejection,
        ..PostResponse::default()
    })
}

/// Whether a body is a JSON-RPC error only a modern server sends.
///
/// These are the protocol-defined codes a modern server answers a `400` with:
/// unsupported version, missing client capability and header mismatch.
fn is_modern_discovery_error(body: &str, request_id: i64) -> bool {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    parsed.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && parsed.get("id").and_then(Value::as_i64) == Some(request_id)
        && parsed
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(Value::as_i64)
            .is_some_and(|code| MODERN_REFUSAL_CODES.contains(&code))
}

async fn collect_body(mut body: ResponseBody, max_response_bytes: usize) -> Result<String, PostError> {
    let mut collected: Vec<u8> = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if collected.len().saturating_add(chunk.len()) > max_response_bytes {
            return Err(PostError::ResponseTooLarge);
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&collected).into_owned())
}

/// Reads a body that is the whole answer and classifies any embedded refusal.
pub fn read_json_response_classified(
    body: &str,
    request_id: i64,
    max_response_bytes: usize,
    allow_discovery_error_id_mismatch: bool,
) -> Result<(String, AuthRejection), PostError> {
    if body.len() > max_response_bytes {
        return Err(PostError::ResponseTooLarge);
    }
    match validate_final_response(body, request_id, allow_discovery_error_id_mismatch) {
        Ok(()) => Ok((body.to_owned(), AuthRejection::None)),
        Err(error) if allow_discovery_error_id_mismatch => {
            let rejection = discovery_authentication_rejection(body);
            if rejection != AuthRejection::None {
                Ok((body.to_owned(), rejection))
            } else {
                Err(PostError::Response(error))
            }
        }
        Err(error) => Err(PostError::Response(error)),
    }
}

/// Reads a body that is the whole answer.
#[expect(dead_code, reason = "JSON response helper retained for transport parity")]
async fn read_json_response(
    body: ResponseBody,
    request_id: i64,
    max_response_bytes: usize,
    allow_null_error_id: bool,
) -> Result<String, PostError> {
    let (body, auth_rejection) =
        read_json_response_classified_from_stream(body, request_id, max_response_bytes, allow_null_error_id).await?;
    if auth_rejection != AuthRejection::None {
        return Err(PostError::Response(ResponseError::InvalidJsonResponse));
    }
    Ok(body)
}

async fn read_json_response_classified_from_stream(
    body: ResponseBody,
    request_id: i64,
    max_response_bytes: usize,
    allow_discovery_error_id_mismatch: bool,
) -> Result<(String, AuthRejection), PostError> {
    let body = collect_body(body, max_response_bytes).await?;
    read_json_response_classified(&body, request_id, max_response_bytes, allow_discovery_error_id_mismatch)
}

/// Reads an event stream until it carries the answer.
///
/// A long-lived stream is not expected to end, so its ceilings are lifted: they
/// exist to bound an answer that is arriving, not a subscription that is
/// staying open.
async fn read_sse_response(
    mut body: ResponseBody,
    request_id: i64,
    options: PostOptions<'_>,
) -> Result<String, PostError> {
    let unbounded = options.long_lived;
    let mut parser = SseParser::new(
        if unbounded {
            usize::MAX
        } else {
            options.limits.max_response_bytes
        },
        options.limits.max_event_bytes,
        if unbounded { usize::MAX } else { MAX_SSE_EVENTS },
    );
    let mut events = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        parser.feed(&chunk, &mut events)?;
        for event in events.drain(..) {
            match classify_sse_event(&event.data, request_id, options.sinks)? {
                SseOutcome::Notification | SseOutcome::Progress => {}
                SseOutcome::Final => {
                    validate_final_response(&event.data, request_id, false)?;
                    return Ok(event.data);
                }
            }
            if options.control.sources.cancelled() {
                return Err(PostError::Cancelled);
            }
        }
    }
    parser.finish()?;
    Err(PostError::MissingFinalResponse)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod post_tests;
