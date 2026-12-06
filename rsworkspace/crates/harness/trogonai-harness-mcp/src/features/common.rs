//! What every MCP feature response has in common: the envelope, the content
//! shapes inside it, and the bounds all of it is read under.
//!
//! No I/O and no allocator plumbing, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

use serde_json::{Map, Value};

use crate::contract;
use crate::mrtr;
use crate::number;

mod constants;
use constants::{MAX_SUPPORTED_JSON_DEPTH, SERIALIZE_CANNOT_FAIL};

/// Which revision of the protocol a response arrived over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// One of the superseded revisions.
    Legacy,
    /// The current revision.
    Modern,
}

/// Who a cached feature listing may be shown to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CacheScope {
    /// This connection only.
    #[default]
    Private,
    /// Anyone talking to the same server.
    Public,
}

/// How much of a feature response this client is willing to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// One feature name.
    pub max_name_bytes: usize,
    /// One resource URI.
    pub max_uri_bytes: usize,
    /// One title, mime type or similarly short label.
    pub max_title_bytes: usize,
    /// One description.
    pub max_description_bytes: usize,
    /// One serialized `_meta` or annotations block.
    pub max_metadata_bytes: usize,
    /// How many content items one response may carry.
    pub max_content_items: usize,
    /// One content field, such as an inline blob.
    pub max_content_field_bytes: usize,
    /// Every content field of one response together.
    pub max_total_content_bytes: usize,
    /// How many icons one feature may advertise.
    pub max_icons: usize,
    /// How many sizes one icon may advertise.
    pub max_icon_sizes: usize,
    /// How many round-trip requests one result may carry.
    pub max_input_requests: usize,
    /// The server's opaque round-trip state.
    pub max_request_state_bytes: usize,
    /// How deep any of it may nest.
    pub max_json_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_name_bytes: 256,
            max_uri_bytes: 64 * 1024,
            max_title_bytes: 4096,
            max_description_bytes: 64 * 1024,
            max_metadata_bytes: 128 * 1024,
            max_content_items: 256,
            max_content_field_bytes: 1024 * 1024,
            max_total_content_bytes: 4 * 1024 * 1024,
            max_icons: 16,
            max_icon_sizes: 16,
            max_input_requests: 32,
            max_request_state_bytes: 64 * 1024,
            max_json_depth: 32,
        }
    }
}

/// Why a feature response was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The JSON-RPC envelope is not one.
    #[error("the response envelope is not well-formed")]
    InvalidEnvelope,
    /// The server answered with an error rather than a result.
    #[error("the server answered with a protocol error")]
    ProtocolFailure,
    /// The result is not the shape this method returns.
    #[error("the result is not well-formed")]
    InvalidResult,
    /// The result names a `resultType` this client does not implement.
    #[error("the result type is not supported")]
    UnsupportedResultType,
    /// A content item is not one of the shapes a feature may carry.
    #[error("the content is not well-formed")]
    InvalidContent,
    /// Something exceeded one of the [`Limits`].
    #[error("the response exceeds its limits")]
    MetadataLimitExceeded,
    /// The JSON nests deeper than anything here will walk.
    #[error("the response nests too deeply")]
    JsonDepthLimitExceeded,
    /// The round-trip requests attached to the result are not well-formed.
    #[error("the input requests are not well-formed")]
    InvalidInputRequired,
    /// The answers to those requests are not well-formed.
    #[error("the input responses are not well-formed")]
    InvalidInputResponses,
}

impl From<mrtr::Error> for Error {
    fn from(error: mrtr::Error) -> Self {
        match error {
            mrtr::Error::InvalidInputRequired => Self::InvalidInputRequired,
            mrtr::Error::InvalidInputResponses => Self::InvalidInputResponses,
            mrtr::Error::MetadataLimitExceeded => Self::MetadataLimitExceeded,
        }
    }
}

/// How long a feature listing may be reused, and by whom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CacheHints {
    /// How long the listing stays fresh, when the server said.
    pub ttl_ms: Option<u64>,
    /// Who the listing may be reused for.
    pub scope: CacheScope,
}

/// The error a server answered with, kept for the person who has to read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError {
    /// The JSON-RPC error code.
    pub code: i64,
    /// The message, bounded.
    pub message: String,
    /// Whatever the server attached, serialized.
    pub data_json: Option<String>,
}

/// The bytes of one resource, however the server chose to carry them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceData {
    /// Carried as text.
    Text(String),
    /// Carried as base64.
    Blob(String),
}

/// One resource, parsed and owned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceContent {
    /// What the resource is called on the server.
    pub uri: String,
    /// The mime type, when the server named one.
    pub mime_type: Option<String>,
    /// The annotations, serialized.
    pub annotations_json: Option<String>,
    /// The `_meta` block, serialized.
    pub metadata_json: Option<String>,
    /// The bytes.
    pub data: ResourceData,
}

/// Reads a JSON-RPC response and checks it is one.
///
/// # Errors
///
/// [`Error::InvalidEnvelope`] when the text is not a JSON-RPC response, and
/// [`Error::JsonDepthLimitExceeded`] when it nests past `limits`.
pub fn parse_envelope(response: &str, limits: &Limits) -> Result<Value, Error> {
    let parsed: Value = serde_json::from_str(response).map_err(|_| Error::InvalidEnvelope)?;
    validate_json_depth(&parsed, limits.max_json_depth)?;
    contract::validate_jsonrpc_response_envelope(&parsed).map_err(|_| Error::InvalidEnvelope)?;
    Ok(parsed)
}

/// Takes the finished result out of an envelope.
///
/// # Errors
///
/// [`Error::ProtocolFailure`] when the server answered with an error,
/// [`Error::InvalidResult`] when there is no result object, and
/// [`Error::UnsupportedResultType`] when the result says it is something other
/// than complete.
pub fn complete_result(value: &Value, protocol: Protocol) -> Result<&Value, Error> {
    let _ = protocol;
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidResult);
    };
    if object.contains_key("error") {
        return Err(Error::ProtocolFailure);
    }
    let Some(result) = object.get("result") else {
        return Err(Error::InvalidResult);
    };
    let Some(fields) = result.as_object() else {
        return Err(Error::InvalidResult);
    };
    if let Some(result_type) = fields.get("resultType")
        && result_type.as_str() != Some("complete")
    {
        return Err(Error::UnsupportedResultType);
    }
    Ok(result)
}

/// Reads how long a listing may be cached, and for whom.
///
/// # Errors
///
/// [`Error::InvalidResult`] when either hint is present but not readable.
pub fn parse_cache_hints(result: &Value) -> Result<CacheHints, Error> {
    let Some(object) = result.as_object() else {
        return Err(Error::InvalidResult);
    };
    let ttl_ms = match object.get("ttlMs") {
        Some(value) => Some(ttl_milliseconds(value).ok_or(Error::InvalidResult)?),
        None => None,
    };
    let scope = match object.get("cacheScope").map(Value::as_str) {
        None => CacheScope::Private,
        Some(Some("public")) => CacheScope::Public,
        Some(Some("private")) => CacheScope::Private,
        Some(_) => return Err(Error::InvalidResult),
    };
    Ok(CacheHints { ttl_ms, scope })
}

/// Reads the error a server answered with.
///
/// # Errors
///
/// [`Error::InvalidEnvelope`] when it is not a JSON-RPC error object, and
/// [`Error::MetadataLimitExceeded`] when its data is past `limits`.
pub fn parse_protocol_error(value: &Value, limits: &Limits) -> Result<ProtocolError, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidEnvelope);
    };
    let Some(code) = object.get("code") else {
        return Err(Error::InvalidEnvelope);
    };
    let Some(message) = object.get("message") else {
        return Err(Error::InvalidEnvelope);
    };
    let Some(parsed_code) = code.as_i64() else {
        return Err(Error::InvalidEnvelope);
    };
    let Some(text) = message.as_str() else {
        return Err(Error::InvalidEnvelope);
    };
    if text.len() > limits.max_description_bytes {
        return Err(Error::InvalidEnvelope);
    }
    let data_json = match object.get("data") {
        Some(data) => Some(stringify_value(data, limits.max_metadata_bytes, limits.max_json_depth)?),
        None => None,
    };
    Ok(ProtocolError {
        code: parsed_code,
        message: text.to_owned(),
        data_json,
    })
}

/// Reads one resource out of a feature response.
///
/// # Errors
///
/// [`Error::InvalidContent`] when it is not a resource, carries neither text
/// nor a blob, carries both, or carries a blob that is not base64, and
/// [`Error::MetadataLimitExceeded`] for anything past `limits`.
pub fn parse_resource_content(value: &Value, limits: &Limits) -> Result<ResourceContent, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidContent);
    };
    let uri = required_string(object, "uri", limits.max_uri_bytes)?;
    let text = object.get("text");
    let blob = object.get("blob");
    if text.is_none() == blob.is_none() {
        return Err(Error::InvalidContent);
    }
    let mime_type = optional_string(object, "mimeType", limits.max_title_bytes)?;
    if let Some(annotations) = object.get("annotations") {
        validate_annotations(annotations, limits)?;
    }
    if let Some(metadata) = object.get("_meta") {
        if !metadata.is_object() {
            return Err(Error::InvalidContent);
        }
        bounded_json_length(metadata, limits.max_metadata_bytes, limits.max_json_depth)?;
    }

    let annotations_json = match object.get("annotations") {
        Some(annotations) => Some(stringify_value(
            annotations,
            limits.max_metadata_bytes,
            limits.max_json_depth,
        )?),
        None => None,
    };
    let metadata_json = match object.get("_meta") {
        Some(metadata) => Some(stringify_value(
            metadata,
            limits.max_metadata_bytes,
            limits.max_json_depth,
        )?),
        None => None,
    };

    let data = match text {
        Some(content) => {
            let readable = content
                .as_str()
                .filter(|value| value.len() <= limits.max_content_field_bytes);
            let Some(value) = readable else {
                return Err(Error::InvalidContent);
            };
            ResourceData::Text(value.to_owned())
        }
        None => {
            let content = blob.expect("one of text and blob is present");
            let readable = content
                .as_str()
                .filter(|value| value.len() <= limits.max_content_field_bytes)
                .filter(|value| valid_base64(value));
            let Some(value) = readable else {
                return Err(Error::InvalidContent);
            };
            ResourceData::Blob(value.to_owned())
        }
    };
    Ok(ResourceContent {
        uri: uri.to_owned(),
        mime_type: mime_type.map(str::to_owned),
        annotations_json,
        metadata_json,
        data,
    })
}

/// Checks one item of a prompt's content.
///
/// # Errors
///
/// [`Error::InvalidContent`] when it is not one of the shapes a prompt may
/// carry, and [`Error::MetadataLimitExceeded`] for anything past `limits`.
pub fn validate_prompt_content(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidContent);
    };
    let Some(kind) = object.get("type").and_then(Value::as_str) else {
        return Err(Error::InvalidContent);
    };
    if let Some(annotations) = object.get("annotations") {
        validate_annotations(annotations, limits)?;
    }
    if let Some(metadata) = object.get("_meta") {
        if !metadata.is_object() {
            return Err(Error::InvalidContent);
        }
        bounded_json_length(metadata, limits.max_metadata_bytes, limits.max_json_depth)?;
    }
    match kind {
        "text" => {
            required_string_allow_empty(object, "text", limits.max_content_field_bytes)?;
            Ok(())
        }
        "image" | "audio" => {
            let data = required_string_allow_empty(object, "data", limits.max_content_field_bytes)?;
            required_string(object, "mimeType", limits.max_title_bytes)?;
            if !valid_base64(data) {
                return Err(Error::InvalidContent);
            }
            Ok(())
        }
        "resource_link" => validate_resource_link(object, limits),
        "resource" => {
            let Some(resource) = object.get("resource") else {
                return Err(Error::InvalidContent);
            };
            parse_resource_content(resource, limits)?;
            Ok(())
        }
        _ => Err(Error::InvalidContent),
    }
}

/// Checks the annotations attached to a content item.
///
/// # Errors
///
/// [`Error::InvalidContent`] when the audience, priority or `lastModified` is
/// not what it claims, and [`Error::MetadataLimitExceeded`] when the block is
/// past `limits`.
pub fn validate_annotations(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidContent);
    };
    if let Some(audience) = object.get("audience") {
        let Some(roles) = audience.as_array() else {
            return Err(Error::InvalidContent);
        };
        if roles.len() > 2 {
            return Err(Error::InvalidContent);
        }
        for role in roles {
            if !matches!(role.as_str(), Some("user" | "assistant")) {
                return Err(Error::InvalidContent);
            }
        }
    }
    if let Some(priority) = object.get("priority") {
        let Some(number) = json_number(priority) else {
            return Err(Error::InvalidContent);
        };
        if !(0.0..=1.0).contains(&number) {
            return Err(Error::InvalidContent);
        }
    }
    optional_string(object, "lastModified", limits.max_title_bytes)?;
    bounded_json_length(value, limits.max_metadata_bytes, limits.max_json_depth)?;
    Ok(())
}

/// Checks the icons a feature advertises.
///
/// # Errors
///
/// [`Error::InvalidContent`] when an icon is not one, names no source, or
/// carries more sizes than `limits` allows.
pub fn validate_icons(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(icons) = value.as_array() else {
        return Err(Error::InvalidContent);
    };
    if icons.len() > limits.max_icons {
        return Err(Error::InvalidContent);
    }
    for icon in icons {
        let Some(object) = icon.as_object() else {
            return Err(Error::InvalidContent);
        };
        required_string(object, "src", limits.max_uri_bytes)?;
        optional_string(object, "mimeType", limits.max_title_bytes)?;
        if let Some(sizes) = object.get("sizes") {
            let Some(items) = sizes.as_array() else {
                return Err(Error::InvalidContent);
            };
            if items.len() > limits.max_icon_sizes {
                return Err(Error::InvalidContent);
            }
            for size in items {
                match size.as_str() {
                    Some(text) if text.len() <= limits.max_title_bytes => {}
                    _ => return Err(Error::InvalidContent),
                }
            }
        }
        if let Some(theme) = object.get("theme")
            && !matches!(theme.as_str(), Some("light" | "dark"))
        {
            return Err(Error::InvalidContent);
        }
    }
    Ok(())
}

/// Reads a string field that must be there and must not be empty.
///
/// # Errors
///
/// [`Error::InvalidContent`] when the field is missing, is not a string, is
/// empty, or is longer than `max_bytes`.
pub fn required_string<'object>(
    object: &'object Map<String, Value>,
    name: &str,
    max_bytes: usize,
) -> Result<&'object str, Error> {
    match object.get(name).and_then(Value::as_str) {
        Some(text) if !text.is_empty() && text.len() <= max_bytes => Ok(text),
        _ => Err(Error::InvalidContent),
    }
}

fn required_string_allow_empty<'object>(
    object: &'object Map<String, Value>,
    name: &str,
    max_bytes: usize,
) -> Result<&'object str, Error> {
    match object.get(name).and_then(Value::as_str) {
        Some(text) if text.len() <= max_bytes => Ok(text),
        _ => Err(Error::InvalidContent),
    }
}

/// Reads a string field that may be absent.
///
/// # Errors
///
/// [`Error::InvalidContent`] when the field is present but is not a string, or
/// is longer than `max_bytes`.
pub fn optional_string<'object>(
    object: &'object Map<String, Value>,
    name: &str,
    max_bytes: usize,
) -> Result<Option<&'object str>, Error> {
    let Some(value) = object.get(name) else {
        return Ok(None);
    };
    match value.as_str() {
        Some(text) if text.len() <= max_bytes => Ok(Some(text)),
        _ => Err(Error::InvalidContent),
    }
}

/// Checks that a value nests no deeper than `max_depth`.
///
/// # Errors
///
/// [`Error::JsonDepthLimitExceeded`] when the value nests deeper than
/// `max_depth`, or when `max_depth` is deeper than anything here will walk.
pub fn validate_json_depth(value: &Value, max_depth: usize) -> Result<(), Error> {
    if max_depth > MAX_SUPPORTED_JSON_DEPTH {
        return Err(Error::JsonDepthLimitExceeded);
    }
    walk_json_depth(value, max_depth, 0)
}

fn walk_json_depth(value: &Value, max_depth: usize, depth: usize) -> Result<(), Error> {
    match value {
        Value::Array(items) => {
            if !items.is_empty() && depth >= max_depth {
                return Err(Error::JsonDepthLimitExceeded);
            }
            for child in items {
                walk_json_depth(child, max_depth, depth + 1)?;
            }
        }
        Value::Object(object) => {
            if !object.is_empty() && depth >= max_depth {
                return Err(Error::JsonDepthLimitExceeded);
            }
            for child in object.values() {
                walk_json_depth(child, max_depth, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Measures a value once it is known to fit.
///
/// # Errors
///
/// [`Error::JsonDepthLimitExceeded`] when it nests past `max_depth`, and
/// [`Error::MetadataLimitExceeded`] when it serializes to more than
/// `max_bytes`.
pub fn bounded_json_length(value: &Value, max_bytes: usize, max_depth: usize) -> Result<usize, Error> {
    validate_json_depth(value, max_depth)?;
    let length = serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL).len();
    if length > max_bytes {
        return Err(Error::MetadataLimitExceeded);
    }
    Ok(length)
}

/// Serializes a value once it is known to fit.
///
/// # Errors
///
/// [`Error::JsonDepthLimitExceeded`] when it nests past `max_depth`, and
/// [`Error::MetadataLimitExceeded`] when it serializes to more than
/// `max_bytes`.
pub fn stringify_value(value: &Value, max_bytes: usize, max_depth: usize) -> Result<String, Error> {
    validate_json_depth(value, max_depth)?;
    let output = serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL);
    if output.len() > max_bytes {
        return Err(Error::MetadataLimitExceeded);
    }
    Ok(output)
}

/// The round-trip bounds that follow from a feature's own bounds.
#[must_use]
pub fn mrtr_limits(limits: &Limits) -> mrtr::Limits {
    mrtr::Limits {
        max_requests: limits.max_input_requests,
        max_name_bytes: limits.max_name_bytes,
        max_json_bytes: limits.max_metadata_bytes,
        max_string_bytes: limits.max_request_state_bytes,
        max_collection_items: limits.max_content_items,
        ..mrtr::Limits::default()
    }
}

fn validate_resource_link(object: &Map<String, Value>, limits: &Limits) -> Result<(), Error> {
    required_string(object, "uri", limits.max_uri_bytes)?;
    required_string(object, "name", limits.max_title_bytes)?;
    optional_string(object, "title", limits.max_title_bytes)?;
    optional_string(object, "description", limits.max_description_bytes)?;
    optional_string(object, "mimeType", limits.max_title_bytes)?;
    if let Some(icons) = object.get("icons") {
        validate_icons(icons, limits)?;
    }
    if let Some(size) = object.get("size")
        && non_negative_u64(size).is_none()
    {
        return Err(Error::InvalidContent);
    }
    Ok(())
}

fn valid_base64(value: &str) -> bool {
    trogonai_harness_text::base64::decode(value).is_ok()
}

fn json_number(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn non_negative_u64(value: &Value) -> Option<u64> {
    number::from_value(value, &number::Limits::default())
        .ok()
        .flatten()
        .and_then(|number| number.to_non_negative_usize())
        .and_then(|count| u64::try_from(count).ok())
}

fn ttl_milliseconds(value: &Value) -> Option<u64> {
    let number = number::from_value(value, &number::Limits::default()).ok().flatten()?;
    if number.is_negative() {
        return Some(0);
    }
    number
        .to_non_negative_usize()
        .and_then(|count| u64::try_from(count).ok())
}

#[cfg(test)]
mod tests;
