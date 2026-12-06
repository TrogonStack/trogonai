//! The tool catalog: what a server will do, and what it has to be asked with.
//!
//! Nothing here talks to a server, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

use std::collections::HashSet;
use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::feature_cache;
use crate::mrtr;
use crate::number;

pub use crate::mrtr::{InputRequest, InputRequired};

mod constants;
use constants::{SERIALIZE_CANNOT_FAIL, TEXT_SERIALIZE_CANNOT_FAIL, WRITE_CANNOT_FAIL};

/// Which revision of the protocol the server speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// Before round-trip results existed.
    #[default]
    Legacy,
    /// The revision that can ask for input mid-call.
    Modern,
}

/// How much of a tool catalog this client is willing to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// How many pages one catalog may be assembled from.
    pub max_pages: usize,
    /// How many tools one catalog may hold.
    pub max_tools: usize,
    /// One pagination cursor.
    pub max_cursor_bytes: usize,
    /// One tool name.
    pub max_name_bytes: usize,
    /// One display name or mime type.
    pub max_title_bytes: usize,
    /// One description.
    pub max_description_bytes: usize,
    /// How many icons one tool may carry.
    pub max_icons: usize,
    /// How many sizes one icon may declare.
    pub max_icon_sizes: usize,
    /// One serialized metadata, icon set, or annotation object.
    pub max_metadata_bytes: usize,
    /// How many content items one call result may carry.
    pub max_content_items: usize,
    /// One non-text content field.
    pub max_content_field_bytes: usize,
    /// Decoded text in one content item.
    pub max_text_field_bytes: usize,
    /// One encoded image payload.
    pub max_image_bytes: usize,
    /// How many questions one round-trip result may ask.
    pub max_input_requests: usize,
    /// The server's opaque state, carried back untouched.
    pub max_request_state_bytes: usize,
    /// One tool schema document.
    pub max_schema_bytes: usize,
    /// One call's arguments document.
    pub max_argument_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pages: 64,
            max_tools: 2048,
            max_cursor_bytes: 4096,
            max_name_bytes: 256,
            max_title_bytes: 4096,
            max_description_bytes: 64 * 1024,
            max_icons: 16,
            max_icon_sizes: 16,
            max_metadata_bytes: 128 * 1024,
            max_content_items: 256,
            max_content_field_bytes: 1024 * 1024,
            max_text_field_bytes: trogonai_harness_types::DurableToolText::MAX_BYTES,
            max_image_bytes: 5 * 1024 * 1024,
            max_input_requests: 32,
            max_request_state_bytes: 64 * 1024,
            max_schema_bytes: 256 * 1024,
            max_argument_bytes: 1024 * 1024,
        }
    }
}

/// Why a tool exchange was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The JSON-RPC envelope is not one.
    #[error("the response envelope is not well-formed")]
    InvalidEnvelope,
    /// The server answered a listing with an error rather than a result.
    #[error("the server answered with a protocol error")]
    ProtocolFailure,
    /// The listing is not the shape `tools/list` returns.
    #[error("the tool listing is not well-formed")]
    InvalidListResult,
    /// One entry of the listing is not a tool.
    #[error("the tool is not well-formed")]
    InvalidTool,
    /// Two pages, or one page, named the same tool twice.
    #[error("the same tool was listed twice")]
    DuplicateTool,
    /// A page handed back a cursor an earlier page already used.
    #[error("the same cursor was handed back twice")]
    DuplicateCursor,
    /// Pages of one catalog disagree about who may cache it.
    #[error("the pages disagree about the cache scope")]
    InconsistentCacheScope,
    /// The server paginated further than this client will follow.
    #[error("the listing spans too many pages")]
    PaginationLimitExceeded,
    /// The catalog holds more tools than this client will keep.
    #[error("the listing carries too many tools")]
    ToolLimitExceeded,
    /// The answer is not the shape `tools/call` returns.
    #[error("the tool call result is not well-formed")]
    InvalidCallResult,
    /// The result names a `resultType` this client does not implement.
    #[error("the result type is not supported")]
    UnsupportedResultType,
    /// A content item is not one of the shapes a tool result may carry.
    #[error("the content is not well-formed")]
    InvalidContent,
    /// The round-trip requests attached to the result are not well-formed.
    #[error("the input requests are not well-formed")]
    InvalidInputRequired,
    /// Something exceeded one of the [`Limits`].
    #[error("the response exceeds its limits")]
    MetadataLimitExceeded,
    /// A schema is not one these rules can read.
    #[error("the document is not a JSON schema this validator can read")]
    InvalidSchema,
    /// A schema declares a dialect this validator does not implement.
    #[error("the schema declares a dialect this validator does not implement")]
    UnsupportedDialect,
    /// A schema is past one of the validation limits.
    #[error("the schema is past a validation limit")]
    SchemaLimitExceeded,
    /// An instance is past one of the validation limits.
    #[error("the instance is past a validation limit")]
    InstanceLimitExceeded,
    /// A schema or an instance is not JSON.
    #[error("the document is not JSON")]
    InvalidJson,
    /// The answers to the round-trip requests are not well-formed.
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

/// Who may reuse a listing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CacheScope {
    /// This connection only.
    #[default]
    Private,
    /// Anyone talking to the same server.
    Public,
}

/// One tool a server offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tool {
    /// What a `tools/call` names.
    pub name: String,
    /// A display name, when the server gave one.
    pub title: Option<String>,
    /// What the server says the tool does. Empty when it said nothing.
    pub description: String,
    /// The validated input schema, kept as JSON.
    pub input_schema_json: String,
    /// The validated output schema, when the server declared one.
    pub output_schema_json: Option<String>,
    /// The server's icons, kept as JSON.
    pub icons_json: Option<String>,
    /// The server's annotations, kept as JSON.
    pub annotations_json: Option<String>,
    /// The server's `_meta`, kept as JSON.
    pub metadata_json: Option<String>,
}

/// One page of a `tools/list` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// The tools this page listed.
    pub tools: Vec<Tool>,
    /// The cursor that asks for the next page, when there is one.
    pub next_cursor: Option<String>,
    /// How long the page stays fresh, when the server said.
    pub ttl_ms: Option<u64>,
    /// Who may reuse the page.
    pub cache_scope: CacheScope,
}

/// A whole tool listing, assembled from its pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    /// Every tool, sorted by name.
    pub tools: Vec<Tool>,
    /// When the first page arrived.
    pub fetched_at_ms: u64,
    /// When the shortest-lived page stops being fresh.
    pub expires_at_ms: u64,
    /// Who may reuse the catalog.
    pub cache_scope: CacheScope,
}

/// Assembles a [`Catalog`] out of pages that have to agree.
#[derive(Clone, Debug)]
pub struct CatalogBuilder {
    tools: Vec<Tool>,
    names: HashSet<String>,
    cursors: HashSet<String>,
    /// Borrows a key owned by [`Self::cursors`], independent of the parsed page lifetime.
    pub next_cursor: Option<String>,
    protocol: Protocol,
    pages: usize,
    first_received_at_ms: Option<u64>,
    expires_at_ms: Option<u64>,
    cache_scope: Option<CacheScope>,
}

impl CatalogBuilder {
    /// Starts an empty catalog for one protocol revision.
    #[must_use]
    pub fn new(protocol: Protocol) -> Self {
        Self {
            tools: Vec::new(),
            names: HashSet::new(),
            cursors: HashSet::new(),
            next_cursor: None,
            protocol,
            pages: 0,
            first_received_at_ms: None,
            expires_at_ms: None,
            cache_scope: None,
        }
    }

    /// Decodes one response and owns its continuation until the next page.
    ///
    /// # Errors
    ///
    /// Whatever [`parse_list_page`] or [`Self::append_page`] reports.
    pub fn append_response(&mut self, response: &str, received_at_ms: u64, limits: &Limits) -> Result<bool, Error> {
        let page = parse_list_page(response, self.protocol, limits)?;
        self.append_page(page, received_at_ms, limits)?;
        Ok(self.next_cursor.is_none())
    }

    /// Folds one page into the catalog.
    ///
    /// # Errors
    ///
    /// [`Error::DuplicateTool`], [`Error::DuplicateCursor`] and
    /// [`Error::InconsistentCacheScope`] when the page disagrees with what came
    /// before, and [`Error::PaginationLimitExceeded`] or
    /// [`Error::ToolLimitExceeded`] when it takes the catalog past `limits`.
    pub fn append_page(&mut self, page: Page, received_at_ms: u64, limits: &Limits) -> Result<(), Error> {
        self.pages = self.pages.checked_add(1).ok_or(Error::PaginationLimitExceeded)?;
        if self.pages > limits.max_pages {
            return Err(Error::PaginationLimitExceeded);
        }
        let total = self
            .tools
            .len()
            .checked_add(page.tools.len())
            .ok_or(Error::ToolLimitExceeded)?;
        if total > limits.max_tools {
            return Err(Error::ToolLimitExceeded);
        }

        if let Some(cursor) = &page.next_cursor
            && self.cursors.contains(cursor)
        {
            return Err(Error::DuplicateCursor);
        }
        match self.cache_scope {
            Some(scope) if scope != page.cache_scope => {
                return Err(Error::InconsistentCacheScope);
            }
            Some(_) => {}
            None => self.cache_scope = Some(page.cache_scope),
        }
        if self.first_received_at_ms.is_none() {
            self.first_received_at_ms = Some(received_at_ms);
        }
        let page_expiry_ms = feature_cache::page_expiry(
            match self.protocol {
                Protocol::Legacy => feature_cache::Protocol::Legacy,
                Protocol::Modern => feature_cache::Protocol::Modern,
            },
            received_at_ms,
            page.ttl_ms,
        );
        self.expires_at_ms = Some(feature_cache::earliest_expiry(self.expires_at_ms, page_expiry_ms));
        let mut page_names = HashSet::with_capacity(page.tools.len());
        for tool in &page.tools {
            if self.names.contains(&tool.name) || !page_names.insert(tool.name.as_str()) {
                return Err(Error::DuplicateTool);
            }
        }
        self.names.extend(page_names.into_iter().map(str::to_owned));

        self.tools.extend(page.tools);
        if let Some(cursor) = page.next_cursor {
            self.cursors.insert(cursor.clone());
            self.next_cursor = Some(cursor);
        } else {
            self.next_cursor = None;
        }
        Ok(())
    }

    /// Closes the catalog, sorted by protocol name.
    ///
    /// Cache expiry is the earliest absolute expiry across every page folded
    /// in.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidListResult`] when no page was ever folded in.
    pub fn finish(&mut self) -> Result<Catalog, Error> {
        if self.pages == 0 {
            return Err(Error::InvalidListResult);
        }
        let mut tools = std::mem::take(&mut self.tools);
        self.names.clear();
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(Catalog {
            tools,
            fetched_at_ms: self.first_received_at_ms.unwrap_or_default(),
            expires_at_ms: self.expires_at_ms.unwrap_or_default(),
            cache_scope: self.cache_scope.unwrap_or_default(),
        })
    }
}

/// What a server said went wrong, rather than what a tool said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProtocolError {
    /// The JSON-RPC error code.
    pub code: i64,
    /// The server's message.
    pub message: String,
    /// The server's `data`, kept as JSON.
    pub data_json: Option<String>,
}

/// A tool call the server carried through to an answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompleteResult {
    /// The whole `result`, kept as JSON.
    pub result_json: String,
    /// Whether the tool itself reported a failure.
    pub is_error: bool,
}

/// What a `tools/call` came back as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    /// The tool ran.
    Complete(CompleteResult),
    /// The server needs answers before it will run.
    InputRequired(InputRequired),
    /// The server answered with an error.
    ProtocolFailure(ProtocolError),
}

/// Reads one page of a `tools/list` answer.
///
/// # Errors
///
/// [`Error::InvalidListResult`] for anything that is not this listing, and
/// [`Error::InvalidTool`] for an entry that is not a tool.
pub fn parse_list_page(response: &str, protocol: Protocol, limits: &Limits) -> Result<Page, Error> {
    let parsed: Value = serde_json::from_str(response).map_err(|_| Error::InvalidEnvelope)?;
    crate::contract::validate_jsonrpc_response_envelope(&parsed).map_err(|_| Error::InvalidEnvelope)?;
    let Some(envelope) = parsed.as_object() else {
        return Err(Error::InvalidEnvelope);
    };
    if envelope.contains_key("error") {
        return Err(Error::ProtocolFailure);
    }
    let Some(result) = envelope.get("result") else {
        return Err(Error::InvalidListResult);
    };
    let Some(fields) = result.as_object() else {
        return Err(Error::InvalidListResult);
    };
    require_complete_result(fields, protocol)?;
    let Some(tools_value) = fields.get("tools") else {
        return Err(Error::InvalidListResult);
    };
    let readable = tools_value.as_array().filter(|items| items.len() <= limits.max_tools);
    let Some(entries) = readable else {
        return Err(Error::InvalidListResult);
    };
    let mut tools = Vec::with_capacity(entries.len());
    for value in entries {
        tools.push(parse_tool(value, limits)?);
    }

    let next_cursor = match fields.get("nextCursor") {
        Some(cursor) => {
            let readable = cursor.as_str().filter(|text| text.len() <= limits.max_cursor_bytes);
            let Some(text) = readable else {
                return Err(Error::InvalidListResult);
            };
            Some(text.to_owned())
        }
        None => None,
    };
    let ttl_ms = match fields.get("ttlMs") {
        Some(value) => Some(ttl_milliseconds(value).ok_or(Error::InvalidListResult)?),
        None => None,
    };
    let cache_scope = match fields.get("cacheScope") {
        Some(value) => match value.as_str() {
            Some("public") => CacheScope::Public,
            Some("private") => CacheScope::Private,
            _ => return Err(Error::InvalidListResult),
        },
        None => CacheScope::Private,
    };
    Ok(Page {
        tools,
        next_cursor,
        ttl_ms,
        cache_scope,
    })
}

/// Reads a `tools/call` answer.
///
/// # Errors
///
/// [`Error::InvalidCallResult`] for anything that is not one of the three
/// outcomes, and [`Error::InvalidContent`] for content a tool may not send.
pub fn parse_call_outcome(
    response: &str,
    protocol: Protocol,
    output_schema_json: Option<&str>,
    max_result_bytes: usize,
    limits: &Limits,
) -> Result<CallOutcome, Error> {
    let parsed: Value = serde_json::from_str(response).map_err(|_| Error::InvalidEnvelope)?;
    crate::contract::validate_jsonrpc_response_envelope(&parsed).map_err(|_| Error::InvalidEnvelope)?;
    let Some(envelope) = parsed.as_object() else {
        return Err(Error::InvalidEnvelope);
    };
    if let Some(protocol_error) = envelope.get("error") {
        return Ok(CallOutcome::ProtocolFailure(parse_protocol_error(
            protocol_error,
            limits,
        )?));
    }
    let Some(result) = envelope.get("result") else {
        return Err(Error::InvalidCallResult);
    };
    let Some(fields) = result.as_object() else {
        return Err(Error::InvalidCallResult);
    };
    if let Some(result_type) = fields.get("resultType") {
        let Some(name) = result_type.as_str() else {
            return Err(Error::InvalidCallResult);
        };
        if name == "input_required" {
            if protocol != Protocol::Modern {
                return Err(Error::UnsupportedResultType);
            }
            return Ok(CallOutcome::InputRequired(mrtr::parse_input_required(
                result,
                &mrtr_limits(limits),
            )?));
        }
        if name != "complete" {
            return Err(Error::UnsupportedResultType);
        }
    }

    let Some(content) = fields.get("content") else {
        return Err(Error::InvalidCallResult);
    };
    let readable = content
        .as_array()
        .filter(|items| items.len() <= limits.max_content_items);
    let Some(items) = readable else {
        return Err(Error::InvalidContent);
    };
    for item in items {
        validate_content_item(item, limits)?;
    }

    let is_error = match fields.get("isError") {
        Some(value) => value.as_bool().ok_or(Error::InvalidCallResult)?,
        None => false,
    };
    let _ = output_schema_json; // Tool semantics, including output assertions, belong to the server.
    let serialization_limit = max_result_bytes
        .checked_add(16 * 1024)
        .ok_or(Error::MetadataLimitExceeded)?;
    Ok(CallOutcome::Complete(CompleteResult {
        result_json: stringify_value(result, serialization_limit)?,
        is_error,
    }))
}

/// Checks the wire boundary only. The server owns its tool's semantic assertions.
///
/// # Errors
///
/// [`Error::InstanceLimitExceeded`] when the document is past `limits`, and
/// [`Error::InvalidJson`] when it is not a JSON object.
pub fn validate_arguments(arguments_json: &str, limits: &Limits) -> Result<(), Error> {
    if arguments_json.len() > limits.max_argument_bytes {
        return Err(Error::InstanceLimitExceeded);
    }
    let parsed: Value = serde_json::from_str(arguments_json).map_err(|_| Error::InvalidJson)?;
    if !parsed.is_object() {
        return Err(Error::InvalidJson);
    }
    let mut remaining = 4096usize;
    check_value_bounds(&parsed, 0, &mut remaining).map_err(|error| {
        if error == Error::SchemaLimitExceeded {
            Error::InstanceLimitExceeded
        } else {
            error
        }
    })?;
    Ok(())
}

fn check_value_bounds(value: &Value, depth: usize, remaining: &mut usize) -> Result<(), Error> {
    if depth > 64 || *remaining == 0 {
        return Err(Error::SchemaLimitExceeded);
    }
    *remaining -= 1;
    match value {
        Value::Array(items) => {
            for item in items {
                check_value_bounds(item, depth + 1, remaining)?;
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                check_value_bounds(item, depth + 1, remaining)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn prepare_schema(schema: &Value, object_root: bool) -> Result<(), Error> {
    let Some(object) = schema.as_object() else {
        return Err(Error::InvalidSchema);
    };
    if object_root {
        let Some(kind) = object.get("type").and_then(Value::as_str) else {
            return Err(Error::InvalidSchema);
        };
        if kind != "object" {
            return Err(Error::InvalidSchema);
        }
    }
    if let Some(dialect) = object.get("$schema") {
        let Some(uri_str) = dialect.as_str() else {
            return Err(Error::InvalidSchema);
        };
        let uri = uri_str.trim_end_matches('#');
        if uri != "https://json-schema.org/draft/2020-12/schema" && uri != "http://json-schema.org/draft-07/schema" {
            return Err(Error::UnsupportedDialect);
        }
    }
    let mut remaining = 4096usize;
    check_value_bounds(schema, 0, &mut remaining)?;
    Ok(())
}

/// Writes a `tools/list` request, continuing pagination when there is a cursor.
#[must_use]
pub fn build_list_request(
    request_id: u64,
    protocol: Protocol,
    cursor: Option<&str>,
    modern_metadata_json: &str,
) -> String {
    let mut out = String::new();
    write!(
        out,
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"tools/list\",\"params\":{{"
    )
    .expect(WRITE_CANNOT_FAIL);
    let mut wrote_param = false;
    if protocol == Protocol::Modern {
        out.push_str("\"_meta\":");
        out.push_str(modern_metadata_json);
        wrote_param = true;
    }
    if let Some(value) = cursor {
        if wrote_param {
            out.push(',');
        }
        out.push_str("\"cursor\":");
        out.push_str(&serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL));
    }
    out.push_str("}}");
    out
}

fn parse_tool(value: &Value, limits: &Limits) -> Result<Tool, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidTool);
    };
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty() && name.len() <= limits.max_name_bytes)
        .ok_or(Error::InvalidTool)?;
    let description = match object.get("description") {
        Some(description) => description
            .as_str()
            .filter(|text| text.len() <= limits.max_description_bytes)
            .ok_or(Error::InvalidTool)?,
        None => "",
    };
    let title = match object.get("title") {
        Some(title) => Some(
            title
                .as_str()
                .filter(|text| text.len() <= limits.max_title_bytes)
                .ok_or(Error::InvalidTool)?,
        ),
        None => None,
    };
    let Some(input_schema) = object.get("inputSchema") else {
        return Err(Error::InvalidTool);
    };
    prepare_schema(input_schema, true)?;
    let output_schema = object.get("outputSchema");
    if let Some(output_schema) = output_schema {
        prepare_schema(output_schema, false)?;
    }
    let icons = object.get("icons");
    if let Some(icons) = icons {
        validate_icons(icons, limits)?;
    }
    let annotations = object.get("annotations");
    if let Some(annotations) = annotations {
        validate_tool_annotations(annotations, limits)?;
    }
    let metadata = object.get("_meta");
    if let Some(metadata) = metadata
        && !metadata.is_object()
    {
        return Err(Error::InvalidTool);
    }

    Ok(Tool {
        name: name.to_owned(),
        title: title.map(str::to_owned),
        description: description.to_owned(),
        input_schema_json: stringify_value(input_schema, limits.max_schema_bytes)?,
        output_schema_json: output_schema
            .map(|value| stringify_value(value, limits.max_schema_bytes))
            .transpose()?,
        icons_json: icons
            .map(|value| stringify_value(value, limits.max_metadata_bytes))
            .transpose()?,
        annotations_json: annotations
            .map(|value| stringify_value(value, limits.max_metadata_bytes))
            .transpose()?,
        metadata_json: metadata
            .map(|value| stringify_value(value, limits.max_metadata_bytes))
            .transpose()?,
    })
}

fn parse_protocol_error(value: &Value, limits: &Limits) -> Result<ProtocolError, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidEnvelope);
    };
    let (Some(code), Some(message)) = (object.get("code"), object.get("message")) else {
        return Err(Error::InvalidEnvelope);
    };
    let parsed_code = code.as_i64().ok_or(Error::InvalidEnvelope)?;
    let message = message
        .as_str()
        .filter(|text| text.len() <= limits.max_description_bytes)
        .ok_or(Error::InvalidEnvelope)?;
    Ok(ProtocolError {
        code: parsed_code,
        message: message.to_owned(),
        data_json: object
            .get("data")
            .map(|data| stringify_value(data, limits.max_metadata_bytes))
            .transpose()?,
    })
}

fn validate_content_item(value: &Value, limits: &Limits) -> Result<(), Error> {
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
        bounded_json_length(metadata, limits.max_metadata_bytes)?;
    }
    match kind {
        "text" => {
            require_bounded_string(object, "text", limits.max_text_field_bytes)?;
            Ok(())
        }
        "image" | "audio" => {
            let data_limit = if kind == "image" {
                limits.max_image_bytes
            } else {
                limits.max_content_field_bytes
            };
            let data = require_bounded_string(object, "data", data_limit)?;
            require_bounded_string(object, "mimeType", limits.max_title_bytes)?;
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
            validate_embedded_resource(resource, limits)
        }
        _ => Err(Error::InvalidContent),
    }
}

fn mrtr_limits(limits: &Limits) -> mrtr::Limits {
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
    require_bounded_string(object, "uri", limits.max_content_field_bytes)?;
    require_bounded_string(object, "name", limits.max_title_bytes)?;
    optional_bounded_string(object, "title", limits.max_title_bytes)?;
    optional_bounded_string(object, "description", limits.max_description_bytes)?;
    optional_bounded_string(object, "mimeType", limits.max_title_bytes)?;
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

fn validate_embedded_resource(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidContent);
    };
    require_bounded_string(object, "uri", limits.max_content_field_bytes)?;
    optional_bounded_string(object, "mimeType", limits.max_title_bytes)?;
    if let Some(metadata) = object.get("_meta") {
        if !metadata.is_object() {
            return Err(Error::InvalidContent);
        }
        bounded_json_length(metadata, limits.max_metadata_bytes)?;
    }
    let text = object.get("text");
    let blob = object.get("blob");
    if text.is_none() == blob.is_none() {
        return Err(Error::InvalidContent);
    }
    if let Some(content) = text {
        let readable = content
            .as_str()
            .filter(|value| value.len() <= limits.max_content_field_bytes);
        if readable.is_none() {
            return Err(Error::InvalidContent);
        }
    }
    if let Some(content) = blob {
        let readable = content
            .as_str()
            .filter(|value| value.len() <= limits.max_content_field_bytes)
            .filter(|value| valid_base64(value));
        if readable.is_none() {
            return Err(Error::InvalidContent);
        }
    }
    Ok(())
}

fn validate_icons(value: &Value, limits: &Limits) -> Result<(), Error> {
    let readable = value.as_array().filter(|items| items.len() <= limits.max_icons);
    let Some(icons) = readable else {
        return Err(Error::InvalidTool);
    };
    for icon in icons {
        let Some(object) = icon.as_object() else {
            return Err(Error::InvalidTool);
        };
        require_bounded_string(object, "src", limits.max_content_field_bytes).map_err(|_| Error::InvalidTool)?;
        optional_bounded_string(object, "mimeType", limits.max_title_bytes).map_err(|_| Error::InvalidTool)?;
        if let Some(sizes) = object.get("sizes") {
            let readable = sizes.as_array().filter(|items| items.len() <= limits.max_icon_sizes);
            let Some(sizes) = readable else {
                return Err(Error::InvalidTool);
            };
            for size in sizes {
                let readable = size.as_str().filter(|text| text.len() <= limits.max_title_bytes);
                if readable.is_none() {
                    return Err(Error::InvalidTool);
                }
            }
        }
        if let Some(theme) = object.get("theme")
            && !matches!(theme.as_str(), Some("light" | "dark"))
        {
            return Err(Error::InvalidTool);
        }
    }
    Ok(())
}

fn validate_tool_annotations(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidTool);
    };
    optional_bounded_string(object, "title", limits.max_title_bytes).map_err(|_| Error::InvalidTool)?;
    for name in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
        if let Some(hint) = object.get(name)
            && !hint.is_boolean()
        {
            return Err(Error::InvalidTool);
        }
    }
    bounded_json_length(value, limits.max_metadata_bytes)?;
    Ok(())
}

fn validate_annotations(value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidContent);
    };
    if let Some(audience) = object.get("audience") {
        let readable = audience.as_array().filter(|items| items.len() <= 2);
        let Some(roles) = readable else {
            return Err(Error::InvalidContent);
        };
        for role in roles {
            if !matches!(role.as_str(), Some("user" | "assistant")) {
                return Err(Error::InvalidContent);
            }
        }
    }
    if let Some(priority) = object.get("priority") {
        let number = json_number(priority).ok_or(Error::InvalidContent)?;
        if !(0.0..=1.0).contains(&number) {
            return Err(Error::InvalidContent);
        }
    }
    optional_bounded_string(object, "lastModified", limits.max_title_bytes)?;
    bounded_json_length(value, limits.max_metadata_bytes)?;
    Ok(())
}

fn require_complete_result(result: &Map<String, Value>, protocol: Protocol) -> Result<(), Error> {
    let _ = protocol;
    if let Some(value) = result.get("resultType")
        && value.as_str() != Some("complete")
    {
        return Err(Error::UnsupportedResultType);
    }
    Ok(())
}

fn require_bounded_string<'object>(
    object: &'object Map<String, Value>,
    name: &str,
    max_bytes: usize,
) -> Result<&'object str, Error> {
    object
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| text.len() <= max_bytes)
        .ok_or(Error::InvalidContent)
}

fn optional_bounded_string(object: &Map<String, Value>, name: &str, max_bytes: usize) -> Result<(), Error> {
    let Some(value) = object.get(name) else {
        return Ok(());
    };
    let readable = value.as_str().filter(|text| text.len() <= max_bytes);
    if readable.is_none() {
        return Err(Error::InvalidContent);
    }
    Ok(())
}

fn bounded_json_length(value: &Value, max_bytes: usize) -> Result<usize, Error> {
    let length = serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL).len();
    if length > max_bytes {
        return Err(Error::MetadataLimitExceeded);
    }
    Ok(length)
}

fn stringify_value(value: &Value, max_bytes: usize) -> Result<String, Error> {
    let output = serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL);
    if output.len() > max_bytes {
        return Err(Error::MetadataLimitExceeded);
    }
    Ok(output)
}

fn valid_base64(value: &str) -> bool {
    trogonai_harness_text::base64::decode(value).is_ok()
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

fn json_number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

#[cfg(test)]
mod tests;
