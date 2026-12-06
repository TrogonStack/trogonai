//! Multi Round-Trip Requests: the client-input asks a modern MCP result can
//! carry, parsed and answered under bounds.
//!
//! Nothing here talks to a server. The requests arrive as parsed JSON and the
//! responses arrive as text, so this compiles for `wasm32-unknown-unknown`
//! alongside the rest of the core.

use serde_json::{Map, Value};

use crate::elicitation;
use crate::number;

mod constants;
use constants::{SERIALIZE_CANNOT_FAIL, TEXT_SERIALIZE_CANNOT_FAIL, VALIDATED_RESPONSE};

/// How much of a request set this client is willing to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// How many requests one result may carry.
    pub max_requests: usize,
    /// One request key, or one field name inside it.
    pub max_name_bytes: usize,
    /// One serialized JSON payload.
    pub max_json_bytes: usize,
    /// One string value.
    pub max_string_bytes: usize,
    /// How many items one array or object may hold.
    pub max_collection_items: usize,
    /// How deep the JSON may nest.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_requests: 32,
            max_name_bytes: 256,
            max_json_bytes: 128 * 1024,
            max_string_bytes: 64 * 1024,
            max_collection_items: 256,
            max_depth: 32,
        }
    }
}

impl Limits {
    fn elicitation(&self) -> elicitation::Limits {
        elicitation::Limits {
            max_request_bytes: self.max_json_bytes,
            max_response_bytes: self.max_json_bytes,
            max_message_bytes: self.max_string_bytes,
            max_schema_bytes: self.max_json_bytes,
            max_fields: self.max_collection_items,
            max_options: self.max_collection_items,
            max_name_bytes: self.max_name_bytes,
            max_label_bytes: self.max_string_bytes,
            max_string_bytes: self.max_string_bytes,
            ..elicitation::Limits::default()
        }
    }
}

/// Why a round-trip request or its answer was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The request set is not something this client will present.
    #[error("the input requests are not well-formed")]
    InvalidInputRequired,
    /// The answers do not match the questions that were asked.
    #[error("the input responses are not well-formed")]
    InvalidInputResponses,
    /// Something exceeded one of the [`Limits`].
    #[error("the input requests exceed their limits")]
    MetadataLimitExceeded,
}

/// A `sampling/createMessage` ask, kept as the params it will be replayed with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplingRequest {
    /// The validated params, serialized.
    pub params_json: String,
}

/// A `roots/list` ask, whose params are optional.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootsRequest {
    /// The params, serialized, when the server sent any.
    pub params_json: Option<String>,
}

/// The closed set of things a result may ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestPayload {
    /// Ask the client's model for a completion.
    SamplingCreateMessage(SamplingRequest),
    /// Ask the client which roots it exposes.
    RootsList(RootsRequest),
    /// Ask the person a question.
    ElicitationCreate(elicitation::Request),
}

impl RequestPayload {
    /// The method name this payload is carried under.
    #[must_use]
    pub const fn method(&self) -> &'static str {
        match self {
            Self::SamplingCreateMessage(_) => "sampling/createMessage",
            Self::RootsList(_) => "roots/list",
            Self::ElicitationCreate(_) => "elicitation/create",
        }
    }
}

/// One named request out of the set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRequest {
    /// The name the answer must come back under.
    pub key: String,
    /// What is being asked.
    pub payload: RequestPayload,
}

/// Everything a result needs before it can be resumed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputRequired {
    /// The questions, in the order the server asked them.
    pub requests: Vec<InputRequest>,
    /// The server's opaque state, carried back untouched.
    pub request_state_json: Option<String>,
}

/// Reads the `inputRequests` and `requestState` out of a tool result.
///
/// # Errors
///
/// [`Error::InvalidInputRequired`] when the result is not a request set this
/// client will present, and [`Error::MetadataLimitExceeded`] for anything past
/// `limits`.
pub fn parse_input_required(result: &Value, limits: &Limits) -> Result<InputRequired, Error> {
    let Some(object) = result.as_object() else {
        return Err(Error::InvalidInputRequired);
    };
    validate_json_bounds(result, limits, 0)?;
    let requests_value = object.get("inputRequests");
    let state_value = object.get("requestState");
    if requests_value.is_none() && state_value.is_none() {
        return Err(Error::InvalidInputRequired);
    }

    let requests = match requests_value {
        Some(value) => parse_request_map(value, limits, elicitation::Wire::ModernMcp)?,
        None => Vec::new(),
    };
    let request_state_json = match state_value {
        Some(state) => Some(stringify_bounded(state, limits.max_json_bytes)?),
        None => None,
    };
    Ok(InputRequired {
        requests,
        request_state_json,
    })
}

/// Reads a request set that arrived over the current MCP revision.
///
/// # Errors
///
/// Whatever [`parse_request_json_for_wire`] reports.
pub fn parse_request_json(input_requests_json: &str, limits: &Limits) -> Result<Vec<InputRequest>, Error> {
    parse_request_json_for_wire(input_requests_json, elicitation::Wire::ModernMcp, limits)
}

/// Reads a request set that arrived over `wire`.
///
/// # Errors
///
/// [`Error::MetadataLimitExceeded`] when the text or its shape is past
/// `limits`, and [`Error::InvalidInputRequired`] when it is not a request set
/// this client will present.
pub fn parse_request_json_for_wire(
    input_requests_json: &str,
    wire: elicitation::Wire,
    limits: &Limits,
) -> Result<Vec<InputRequest>, Error> {
    if input_requests_json.len() > limits.max_json_bytes {
        return Err(Error::MetadataLimitExceeded);
    }
    let parsed: Value = serde_json::from_str(input_requests_json).map_err(|_| Error::InvalidInputRequired)?;
    validate_json_bounds(&parsed, limits, 0)?;
    parse_request_map(&parsed, limits, wire)
}

fn parse_request_map(value: &Value, limits: &Limits, wire: elicitation::Wire) -> Result<Vec<InputRequest>, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidInputRequired);
    };
    if object.len() > limits.max_requests {
        return Err(Error::InvalidInputRequired);
    }
    let mut requests = Vec::with_capacity(object.len());

    for (key, request) in object {
        if key.is_empty() || key.len() > limits.max_name_bytes {
            return Err(Error::InvalidInputRequired);
        }
        let Some(request_object) = request.as_object() else {
            return Err(Error::InvalidInputRequired);
        };
        let Some(method) = request_object.get("method").and_then(Value::as_str) else {
            return Err(Error::InvalidInputRequired);
        };

        let payload = match method {
            "sampling/createMessage" => parse_sampling_request(request_object, limits)?,
            "roots/list" => parse_roots_request(request_object, limits)?,
            "elicitation/create" => parse_elicitation_request(request_object, limits, wire)?,
            _ => return Err(Error::InvalidInputRequired),
        };
        requests.push(InputRequest {
            key: key.clone(),
            payload,
        });
    }
    Ok(requests)
}

fn parse_sampling_request(request: &Map<String, Value>, limits: &Limits) -> Result<RequestPayload, Error> {
    let Some(params) = request.get("params") else {
        return Err(Error::InvalidInputRequired);
    };
    validate_sampling_params(params, limits)?;
    Ok(RequestPayload::SamplingCreateMessage(SamplingRequest {
        params_json: stringify_bounded(params, limits.max_json_bytes)?,
    }))
}

fn parse_roots_request(request: &Map<String, Value>, limits: &Limits) -> Result<RequestPayload, Error> {
    let params_json = match request.get("params") {
        Some(params) => {
            let Some(object) = params.as_object() else {
                return Err(Error::InvalidInputRequired);
            };
            if let Some(metadata) = object.get("_meta")
                && !metadata.is_object()
            {
                return Err(Error::InvalidInputRequired);
            }
            Some(stringify_bounded(params, limits.max_json_bytes)?)
        }
        None => None,
    };
    Ok(RequestPayload::RootsList(RootsRequest { params_json }))
}

fn parse_elicitation_request(
    request: &Map<String, Value>,
    limits: &Limits,
    wire: elicitation::Wire,
) -> Result<RequestPayload, Error> {
    let Some(params) = request.get("params") else {
        return Err(Error::InvalidInputRequired);
    };
    if !params.is_object() {
        return Err(Error::InvalidInputRequired);
    }
    let params_json = stringify_bounded(params, limits.max_json_bytes)?;
    let parsed = elicitation::parse_request(wire, &params_json, &limits.elicitation()).map_err(|err| match err {
        elicitation::Error::LimitExceeded => Error::MetadataLimitExceeded,
        _ => Error::InvalidInputRequired,
    })?;
    Ok(RequestPayload::ElicitationCreate(parsed))
}

/// Writes the request set back out in the shape a server sent it.
#[must_use]
pub fn render_requests(requests: &[InputRequest]) -> String {
    let mut out = String::new();
    out.push('{');
    for (index, request) in requests.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_json_string(&mut out, &request.key);
        out.push_str(":{\"method\":");
        push_json_string(&mut out, request.payload.method());
        match &request.payload {
            RequestPayload::SamplingCreateMessage(value) => {
                out.push_str(",\"params\":");
                out.push_str(&value.params_json);
            }
            RequestPayload::RootsList(value) => {
                if let Some(params) = &value.params_json {
                    out.push_str(",\"params\":");
                    out.push_str(params);
                }
            }
            RequestPayload::ElicitationCreate(value) => {
                out.push_str(",\"params\":");
                out.push_str(&value.raw_params_json);
            }
        }
        out.push('}');
    }
    out.push('}');
    out
}

/// Checks that a set of answers answers exactly the questions that were asked.
///
/// # Errors
///
/// [`Error::InvalidInputResponses`] when a key is missing, extra, or answered
/// with something the method does not accept, and
/// [`Error::MetadataLimitExceeded`] for anything past `limits`.
pub fn validate_responses(requests: &[InputRequest], input_responses_json: &str, limits: &Limits) -> Result<(), Error> {
    let parsed = parse_responses(input_responses_json, limits)?;
    validate_parsed_responses(requests, &parsed, limits)
}

fn parse_responses(input_responses_json: &str, limits: &Limits) -> Result<Value, Error> {
    if input_responses_json.len() > limits.max_json_bytes {
        return Err(Error::InvalidInputResponses);
    }
    let parsed: Value = serde_json::from_str(input_responses_json).map_err(|_| Error::InvalidInputResponses)?;
    validate_json_bounds(&parsed, limits, 0)?;
    Ok(parsed)
}

fn validate_parsed_responses(requests: &[InputRequest], parsed: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = parsed.as_object() else {
        return Err(Error::InvalidInputResponses);
    };
    if object.len() != requests.len() {
        return Err(Error::InvalidInputResponses);
    }

    for request in requests {
        let Some(response) = object.get(&request.key) else {
            return Err(Error::InvalidInputResponses);
        };
        match &request.payload {
            RequestPayload::SamplingCreateMessage(_) => validate_sampling_result(response, limits)?,
            RequestPayload::RootsList(_) => validate_roots_result(response, limits)?,
            RequestPayload::ElicitationCreate(elicitation_request) => {
                validate_elicitation_result(elicitation_request, response, limits)?;
            }
        }
    }
    Ok(())
}

/// Reads the person's answer to a 2025-11 URL-required error.
///
/// Acceptance is browser consent only; completion is decided separately from
/// matching notifications or an explicit local manual retry.
///
/// # Errors
///
/// Whatever [`validate_responses`] reports, plus
/// [`Error::InvalidInputResponses`] when any of the requests is not a URL
/// elicitation.
pub fn legacy_url_consent(
    requests: &[InputRequest],
    input_responses_json: &str,
    limits: &Limits,
) -> Result<elicitation::LegacyUrlConsent, Error> {
    let parsed = parse_responses(input_responses_json, limits)?;
    validate_parsed_responses(requests, &parsed, limits)?;
    let object = parsed.as_object().expect(VALIDATED_RESPONSE);

    let mut decision = elicitation::LegacyUrlConsent::Accepted;
    for request in requests {
        let RequestPayload::ElicitationCreate(elicitation_request) = &request.payload else {
            return Err(Error::InvalidInputResponses);
        };
        if elicitation_request.mode != elicitation::Mode::Url {
            return Err(Error::InvalidInputResponses);
        }
        let action = object
            .get(&request.key)
            .and_then(Value::as_object)
            .and_then(|response| response.get("action"))
            .map(elicitation::parse_action)
            .expect(VALIDATED_RESPONSE);
        if action == elicitation::Action::Cancel {
            return Ok(elicitation::LegacyUrlConsent::Cancelled);
        }
        if action == elicitation::Action::Decline {
            decision = elicitation::LegacyUrlConsent::Declined;
        }
    }
    Ok(decision)
}

fn validate_json_bounds(value: &Value, limits: &Limits, depth: usize) -> Result<(), Error> {
    if depth > limits.max_depth {
        return Err(Error::MetadataLimitExceeded);
    }
    match value {
        Value::String(text) => {
            if text.len() > limits.max_string_bytes {
                return Err(Error::MetadataLimitExceeded);
            }
        }
        Value::Number(number) => {
            if number.to_string().len() > limits.max_string_bytes {
                return Err(Error::MetadataLimitExceeded);
            }
        }
        Value::Array(array) => {
            if array.len() > limits.max_collection_items {
                return Err(Error::MetadataLimitExceeded);
            }
            for item in array {
                validate_json_bounds(item, limits, depth + 1)?;
            }
        }
        Value::Object(object) => {
            if object.len() > limits.max_collection_items {
                return Err(Error::MetadataLimitExceeded);
            }
            for (key, entry) in object {
                if key.len() > limits.max_name_bytes {
                    return Err(Error::MetadataLimitExceeded);
                }
                validate_json_bounds(entry, limits, depth + 1)?;
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
    Ok(())
}

fn validate_sampling_params(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidInputRequired);
    };
    let Some(messages) = object.get("messages") else {
        return Err(Error::InvalidInputRequired);
    };
    let Some(max_tokens) = object.get("maxTokens") else {
        return Err(Error::InvalidInputRequired);
    };
    let Some(items) = messages.as_array() else {
        return Err(Error::InvalidInputRequired);
    };
    if items.len() > limits.max_collection_items {
        return Err(Error::InvalidInputRequired);
    }
    let max_token_count = number::from_value(max_tokens, &number::Limits::default())
        .ok()
        .flatten()
        .and_then(|number| number.to_non_negative_usize())
        .ok_or(Error::InvalidInputRequired)?;
    if max_token_count == 0 {
        return Err(Error::InvalidInputRequired);
    }
    for message in items {
        validate_sampling_message(message, limits)?;
    }
    if let Some(text) = object.get("systemPrompt") {
        validate_string_value(text, limits.max_string_bytes, Error::InvalidInputRequired)?;
    }
    if let Some(context) = object.get("includeContext")
        && !matches!(context.as_str(), Some("none" | "thisServer" | "allServers"))
    {
        return Err(Error::InvalidInputRequired);
    }
    if let Some(temperature) = object.get("temperature")
        && !temperature.is_number()
    {
        return Err(Error::InvalidInputRequired);
    }
    if let Some(sequences) = object.get("stopSequences") {
        validate_string_array(sequences, limits)?;
    }
    if let Some(metadata) = object.get("metadata")
        && !metadata.is_object()
    {
        return Err(Error::InvalidInputRequired);
    }
    if let Some(preferences) = object.get("modelPreferences")
        && !preferences.is_object()
    {
        return Err(Error::InvalidInputRequired);
    }
    if let Some(tools) = object.get("tools") {
        let Some(entries) = tools.as_array() else {
            return Err(Error::InvalidInputRequired);
        };
        if entries.len() > limits.max_collection_items {
            return Err(Error::InvalidInputRequired);
        }
        for tool in entries {
            let named = tool
                .as_object()
                .is_some_and(|fields| fields.get("name").is_some_and(Value::is_string));
            let schemad = tool
                .as_object()
                .is_some_and(|fields| fields.get("inputSchema").is_some_and(Value::is_object));
            if !named || !schemad {
                return Err(Error::InvalidInputRequired);
            }
        }
    }
    if let Some(choice) = object.get("toolChoice") {
        let Some(fields) = choice.as_object() else {
            return Err(Error::InvalidInputRequired);
        };
        if let Some(mode) = fields.get("mode")
            && !matches!(mode.as_str(), Some("auto" | "required" | "none"))
        {
            return Err(Error::InvalidInputRequired);
        }
    }
    Ok(())
}

fn validate_sampling_message(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidInputRequired);
    };
    let Some(role) = object.get("role") else {
        return Err(Error::InvalidInputRequired);
    };
    let Some(content) = object.get("content") else {
        return Err(Error::InvalidInputRequired);
    };
    if !matches!(role.as_str(), Some("user" | "assistant")) {
        return Err(Error::InvalidInputRequired);
    }
    validate_sampling_content(content, limits, Error::InvalidInputRequired, 0)
}

fn validate_sampling_result(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidInputResponses);
    };
    let Some(role) = object.get("role") else {
        return Err(Error::InvalidInputResponses);
    };
    let Some(content) = object.get("content") else {
        return Err(Error::InvalidInputResponses);
    };
    require_string(object, "model", limits.max_string_bytes, Error::InvalidInputResponses)?;
    if !matches!(role.as_str(), Some("user" | "assistant")) {
        return Err(Error::InvalidInputResponses);
    }
    validate_sampling_content(content, limits, Error::InvalidInputResponses, 0)?;
    if let Some(reason) = object.get("stopReason") {
        validate_string_value(reason, limits.max_string_bytes, Error::InvalidInputResponses)?;
    }
    if let Some(metadata) = object.get("_meta")
        && !metadata.is_object()
    {
        return Err(Error::InvalidInputResponses);
    }
    Ok(())
}

fn validate_sampling_content(value: &Value, limits: &Limits, invalid: Error, depth: usize) -> Result<(), Error> {
    if depth > limits.max_depth {
        return Err(Error::MetadataLimitExceeded);
    }
    if let Some(items) = value.as_array() {
        if items.len() > limits.max_collection_items {
            return Err(invalid);
        }
        for item in items {
            validate_sampling_content_item(item, limits, invalid, depth)?;
        }
        return Ok(());
    }
    validate_sampling_content_item(value, limits, invalid, depth)
}

fn validate_sampling_content_item(value: &Value, limits: &Limits, invalid: Error, depth: usize) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(invalid);
    };
    let Some(kind) = object.get("type").and_then(Value::as_str) else {
        return Err(invalid);
    };
    match kind {
        "text" => {
            let Some(text) = object.get("text") else {
                return Err(invalid);
            };
            validate_string_value(text, limits.max_string_bytes, invalid)
        }
        "image" | "audio" => {
            let Some(data) = object.get("data") else {
                return Err(invalid);
            };
            let Some(mime_type) = object.get("mimeType") else {
                return Err(invalid);
            };
            validate_string_value(data, limits.max_json_bytes, invalid)?;
            validate_string_value(mime_type, limits.max_name_bytes, invalid)
        }
        "tool_use" => {
            let Some(id) = object.get("id") else {
                return Err(invalid);
            };
            let Some(name) = object.get("name") else {
                return Err(invalid);
            };
            let Some(input) = object.get("input") else {
                return Err(invalid);
            };
            validate_string_value(id, limits.max_name_bytes, invalid)?;
            validate_string_value(name, limits.max_name_bytes, invalid)?;
            if !input.is_object() {
                return Err(invalid);
            }
            Ok(())
        }
        "tool_result" => {
            let Some(id) = object.get("toolUseId") else {
                return Err(invalid);
            };
            let Some(content) = object.get("content") else {
                return Err(invalid);
            };
            validate_string_value(id, limits.max_name_bytes, invalid)?;
            let Some(items) = content.as_array() else {
                return Err(invalid);
            };
            if items.len() > limits.max_collection_items {
                return Err(invalid);
            }
            validate_sampling_content(content, limits, invalid, depth + 1)
        }
        _ => Err(invalid),
    }
}

fn validate_roots_result(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidInputResponses);
    };
    let Some(roots) = object.get("roots").and_then(Value::as_array) else {
        return Err(Error::InvalidInputResponses);
    };
    if roots.len() > limits.max_collection_items {
        return Err(Error::InvalidInputResponses);
    }
    for root in roots {
        let Some(fields) = root.as_object() else {
            return Err(Error::InvalidInputResponses);
        };
        require_string(fields, "uri", limits.max_string_bytes, Error::InvalidInputResponses)?;
        if let Some(name) = fields.get("name") {
            validate_string_value(name, limits.max_string_bytes, Error::InvalidInputResponses)?;
        }
        if let Some(metadata) = fields.get("_meta")
            && !metadata.is_object()
        {
            return Err(Error::InvalidInputResponses);
        }
    }
    Ok(())
}

fn validate_elicitation_result(request: &elicitation::Request, value: &Value, limits: &Limits) -> Result<(), Error> {
    let response_json = stringify_bounded(value, limits.max_json_bytes)?;
    elicitation::validate_response(request, &response_json, &limits.elicitation()).map_err(|err| match err {
        elicitation::Error::LimitExceeded => Error::MetadataLimitExceeded,
        _ => Error::InvalidInputResponses,
    })?;
    Ok(())
}

fn require_string<'object>(
    object: &'object Map<String, Value>,
    key: &str,
    max_bytes: usize,
    invalid: Error,
) -> Result<&'object str, Error> {
    let Some(value) = object.get(key) else {
        return Err(invalid);
    };
    validate_string_value(value, max_bytes, invalid)?;
    value.as_str().ok_or(invalid)
}

fn validate_string_value(value: &Value, max_bytes: usize, invalid: Error) -> Result<(), Error> {
    match value.as_str() {
        Some(text) if text.len() <= max_bytes => Ok(()),
        _ => Err(invalid),
    }
}

fn validate_string_array(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(items) = value.as_array() else {
        return Err(Error::InvalidInputRequired);
    };
    if items.len() > limits.max_collection_items {
        return Err(Error::InvalidInputRequired);
    }
    for item in items {
        validate_string_value(item, limits.max_string_bytes, Error::InvalidInputRequired)?;
    }
    Ok(())
}

fn stringify_bounded(value: &Value, max_bytes: usize) -> Result<String, Error> {
    let out = serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL);
    if out.len() > max_bytes {
        return Err(Error::MetadataLimitExceeded);
    }
    Ok(out)
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL));
}

#[cfg(test)]
mod tests;
