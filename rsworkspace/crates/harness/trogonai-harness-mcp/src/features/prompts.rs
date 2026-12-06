//! The prompt catalog: what a server offers to say on somebody's behalf.
//!
//! Nothing here talks to a server, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

use std::collections::HashSet;
use std::fmt::Write as _;

use serde_json::Value;

use crate::feature_cache;
use crate::features::common;
use crate::mrtr;

pub use crate::features::common::{CacheScope, Protocol, ProtocolError};
pub use crate::mrtr::InputRequired;

mod constants;
use constants::{SERIALIZE_CANNOT_FAIL, TEXT_SERIALIZE_CANNOT_FAIL, VALIDATED_CONTENT, WRITE_CANNOT_FAIL};

/// How much of a prompt catalog this client is willing to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// How many pages one catalog may be assembled from.
    pub max_pages: usize,
    /// How many prompts one catalog may hold.
    pub max_prompts: usize,
    /// How many arguments one prompt may declare.
    pub max_arguments: usize,
    /// How many messages one rendered prompt may carry.
    pub max_messages: usize,
    /// One pagination cursor.
    pub max_cursor_bytes: usize,
    /// The arguments sent with one `prompts/get`.
    pub max_arguments_json_bytes: usize,
    /// One rendered content item.
    pub max_result_json_bytes: usize,
    /// The bounds shared with every other feature.
    pub common: common::Limits,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pages: 64,
            max_prompts: 4096,
            max_arguments: 128,
            max_messages: 256,
            max_cursor_bytes: 4096,
            max_arguments_json_bytes: 128 * 1024,
            max_result_json_bytes: 4 * 1024 * 1024,
            common: common::Limits::default(),
        }
    }
}

/// Why a prompt exchange was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The listing is not the shape `prompts/list` returns.
    #[error("the prompt listing is not well-formed")]
    InvalidListResult,
    /// One entry of the listing is not a prompt.
    #[error("the prompt is not well-formed")]
    InvalidPrompt,
    /// One declared argument is not an argument.
    #[error("the prompt argument is not well-formed")]
    InvalidArgument,
    /// Two pages, or one page, named the same prompt twice.
    #[error("the same prompt was listed twice")]
    DuplicatePrompt,
    /// One prompt declared the same argument twice.
    #[error("the same argument was declared twice")]
    DuplicateArgument,
    /// A page handed back a cursor an earlier page already used.
    #[error("the same cursor was handed back twice")]
    DuplicateCursor,
    /// Pages of one catalog disagree about who may cache it.
    #[error("the pages disagree about the cache scope")]
    InconsistentCacheScope,
    /// The server paginated further than this client will follow.
    #[error("the listing spans too many pages")]
    PaginationLimitExceeded,
    /// The catalog holds more prompts than this client will keep.
    #[error("the listing carries too many prompts")]
    PromptLimitExceeded,
    /// One prompt declares more arguments than this client will keep.
    #[error("the prompt declares too many arguments")]
    ArgumentLimitExceeded,
    /// The answer is not the shape `prompts/get` returns.
    #[error("the prompt result is not well-formed")]
    InvalidGetResult,
    /// The rendered prompt carries more messages or text than this client
    /// will read.
    #[error("the prompt carries too many messages")]
    MessageLimitExceeded,
    /// One message is not a message.
    #[error("the prompt message is not well-formed")]
    InvalidMessage,
    /// The arguments do not answer what the prompt declared.
    #[error("the prompt arguments are not well-formed")]
    InvalidArguments,
    /// The JSON-RPC envelope is not one.
    #[error("the response envelope is not well-formed")]
    InvalidEnvelope,
    /// The server answered with an error rather than a result.
    #[error("the server answered with a protocol error")]
    ProtocolFailure,
    /// The result is not the shape the method returns.
    #[error("the result is not well-formed")]
    InvalidResult,
    /// The result names a `resultType` this client does not implement.
    #[error("the result type is not supported")]
    UnsupportedResultType,
    /// A content item is not one of the shapes a prompt may carry.
    #[error("the content is not well-formed")]
    InvalidContent,
    /// Something exceeded one of the shared bounds.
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

impl From<common::Error> for Error {
    fn from(error: common::Error) -> Self {
        match error {
            common::Error::InvalidEnvelope => Self::InvalidEnvelope,
            common::Error::ProtocolFailure => Self::ProtocolFailure,
            common::Error::InvalidResult => Self::InvalidResult,
            common::Error::UnsupportedResultType => Self::UnsupportedResultType,
            common::Error::InvalidContent => Self::InvalidContent,
            common::Error::MetadataLimitExceeded => Self::MetadataLimitExceeded,
            common::Error::JsonDepthLimitExceeded => Self::JsonDepthLimitExceeded,
            common::Error::InvalidInputRequired => Self::InvalidInputRequired,
            common::Error::InvalidInputResponses => Self::InvalidInputResponses,
        }
    }
}

impl From<mrtr::Error> for Error {
    fn from(error: mrtr::Error) -> Self {
        Self::from(common::Error::from(error))
    }
}

/// One argument a prompt declares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Argument {
    /// What the argument is called.
    pub name: String,
    /// What the server says it is for.
    pub description: Option<String>,
    /// Whether the prompt cannot be rendered without it.
    pub required: bool,
}

/// One prompt a server offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prompt {
    /// The name a `prompts/get` asks for.
    pub name: String,
    /// A display name, when the server gave one.
    pub title: Option<String>,
    /// What the server says the prompt does.
    pub description: Option<String>,
    /// What must be filled in to render it.
    pub arguments: Vec<Argument>,
    /// The server's icons, kept as JSON.
    pub icons_json: Option<String>,
    /// The server's `_meta`, kept as JSON.
    pub metadata_json: Option<String>,
}

impl Prompt {
    /// Finds a declared argument by name.
    #[must_use]
    pub fn argument_named(&self, name: &str) -> Option<&Argument> {
        self.arguments.iter().find(|argument| argument.name == name)
    }
}

/// One page of a prompt listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The prompts this page listed.
    pub prompts: Vec<Prompt>,
    /// The cursor that asks for the next page, when there is one.
    pub next_cursor: Option<String>,
    /// How long, and for whom, the page may be cached.
    pub cache: common::CacheHints,
}

/// A whole prompt listing, assembled from its pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    /// Every prompt, sorted by name.
    pub prompts: Vec<Prompt>,
    /// When the first page arrived.
    pub fetched_at_ms: u64,
    /// When the shortest-lived page stops being fresh.
    pub expires_at_ms: u64,
    /// Who may cache the catalog.
    pub cache_scope: CacheScope,
}

impl Catalog {
    /// Finds a prompt by name.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&Prompt> {
        self.prompts.iter().find(|prompt| prompt.name == name)
    }
}

/// Assembles a [`Catalog`] out of pages that have to agree with each other.
#[derive(Clone, Debug)]
pub struct CatalogBuilder {
    prompts: Vec<Prompt>,
    cursors: HashSet<String>,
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
            prompts: Vec::new(),
            cursors: HashSet::new(),
            protocol,
            pages: 0,
            first_received_at_ms: None,
            expires_at_ms: None,
            cache_scope: None,
        }
    }

    /// Folds one page into the catalog.
    ///
    /// # Errors
    ///
    /// [`Error::DuplicatePrompt`], [`Error::DuplicateCursor`] and
    /// [`Error::InconsistentCacheScope`] when the page disagrees with what came
    /// before, and [`Error::PaginationLimitExceeded`] or
    /// [`Error::PromptLimitExceeded`] when it takes the catalog past `limits`.
    pub fn append_page(&mut self, page: Page, received_at_ms: u64, limits: &Limits) -> Result<(), Error> {
        let next_pages = self.pages.checked_add(1).ok_or(Error::PaginationLimitExceeded)?;
        if next_pages > limits.max_pages {
            return Err(Error::PaginationLimitExceeded);
        }
        let total = self
            .prompts
            .len()
            .checked_add(page.prompts.len())
            .ok_or(Error::PromptLimitExceeded)?;
        if total > limits.max_prompts {
            return Err(Error::PromptLimitExceeded);
        }
        if let Some(cursor) = &page.next_cursor
            && self.cursors.contains(cursor)
        {
            return Err(Error::DuplicateCursor);
        }
        if let Some(scope) = self.cache_scope
            && scope != page.cache.scope
        {
            return Err(Error::InconsistentCacheScope);
        }
        for (index, prompt) in page.prompts.iter().enumerate() {
            let repeated = self
                .prompts
                .iter()
                .chain(&page.prompts[..index])
                .any(|existing| existing.name == prompt.name);
            if repeated {
                return Err(Error::DuplicatePrompt);
            }
        }
        if let Some(cursor) = page.next_cursor {
            self.cursors.insert(cursor);
        }
        self.pages = next_pages;
        if self.first_received_at_ms.is_none() {
            self.first_received_at_ms = Some(received_at_ms);
        }
        self.cache_scope = self.cache_scope.or(Some(page.cache.scope));
        let page_expiry = feature_cache::page_expiry(
            match self.protocol {
                Protocol::Legacy => feature_cache::Protocol::Legacy,
                Protocol::Modern => feature_cache::Protocol::Modern,
            },
            received_at_ms,
            page.cache.ttl_ms,
        );
        self.expires_at_ms = Some(feature_cache::earliest_expiry(self.expires_at_ms, page_expiry));
        self.prompts.extend(page.prompts);
        Ok(())
    }

    /// Closes the catalog, sorted by name.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidListResult`] when no page was ever folded in, because a
    /// catalog nobody listed is not an empty catalog.
    pub fn finish(&mut self) -> Result<Catalog, Error> {
        if self.pages == 0 {
            return Err(Error::InvalidListResult);
        }
        let mut prompts = std::mem::take(&mut self.prompts);
        prompts.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(Catalog {
            prompts,
            fetched_at_ms: self.first_received_at_ms.unwrap_or_default(),
            expires_at_ms: self.expires_at_ms.unwrap_or_default(),
            cache_scope: self.cache_scope.unwrap_or_default(),
        })
    }
}

/// Who a rendered message is attributed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// The person the prompt speaks for.
    User,
    /// The model.
    Assistant,
}

impl Role {
    /// The wire name of this role.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// Which of the five shapes a message's content takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContentKind {
    /// Plain text.
    Text,
    /// An inline image.
    Image,
    /// Inline audio.
    Audio,
    /// A pointer to a resource.
    ResourceLink,
    /// An embedded resource.
    Resource,
}

impl ContentKind {
    /// The wire name of this shape.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::ResourceLink => "resource_link",
            Self::Resource => "resource",
        }
    }
}

/// One message of a rendered prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Who the message is attributed to.
    pub role: Role,
    /// Which shape the content takes.
    pub content_kind: ContentKind,
    /// The content itself, kept as JSON.
    pub content_json: String,
}

/// A rendered prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetResult {
    /// What the server says the rendering is, when it said.
    pub description: Option<String>,
    /// The messages, in order.
    pub messages: Vec<Message>,
    /// How long, and for whom, the rendering may be cached.
    pub cache: common::CacheHints,
}

/// What a `prompts/get` came back as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GetOutcome {
    /// The prompt rendered.
    Complete(GetResult),
    /// The server needs answers before it can render.
    InputRequired(InputRequired),
    /// The server answered with an error.
    ProtocolFailure(ProtocolError),
}

/// Reads one page of a `prompts/list` answer.
///
/// # Errors
///
/// [`Error::InvalidListResult`] for anything that is not this listing, and the
/// bound-specific errors for a page larger than `limits`.
pub fn parse_list_page(response: &str, protocol: Protocol, limits: &Limits) -> Result<Page, Error> {
    let parsed = common::parse_envelope(response, &limits.common)?;
    let result = common::complete_result(&parsed, protocol).map_err(map_common_list_error)?;
    let Some(prompts_value) = result.get("prompts") else {
        return Err(Error::InvalidListResult);
    };
    let readable = prompts_value
        .as_array()
        .filter(|items| items.len() <= limits.max_prompts);
    let Some(items) = readable else {
        return Err(Error::InvalidListResult);
    };
    let mut prompts = Vec::with_capacity(items.len());
    for prompt in items {
        prompts.push(parse_prompt(prompt, limits)?);
    }
    let next_cursor = match result.get("nextCursor") {
        Some(cursor) => {
            let readable = cursor.as_str().filter(|text| text.len() <= limits.max_cursor_bytes);
            let Some(text) = readable else {
                return Err(Error::InvalidListResult);
            };
            Some(text.to_owned())
        }
        None => None,
    };
    Ok(Page {
        prompts,
        next_cursor,
        cache: common::parse_cache_hints(result)?,
    })
}

/// Reads a `prompts/get` answer, whichever of the three things it came back as.
///
/// # Errors
///
/// [`Error::InvalidGetResult`] for anything that is not one of the three,
/// [`Error::UnsupportedResultType`] when the server asked for input on a
/// protocol that has no way to answer, and [`Error::MessageLimitExceeded`] for
/// a rendering larger than `limits`.
pub fn parse_get_outcome(response: &str, protocol: Protocol, limits: &Limits) -> Result<GetOutcome, Error> {
    let parsed = common::parse_envelope(response, &limits.common)?;
    let Some(envelope) = parsed.as_object() else {
        return Err(Error::InvalidGetResult);
    };
    if let Some(protocol_error) = envelope.get("error") {
        return Ok(GetOutcome::ProtocolFailure(common::parse_protocol_error(
            protocol_error,
            &limits.common,
        )?));
    }
    let Some(result) = envelope.get("result") else {
        return Err(Error::InvalidGetResult);
    };
    let Some(fields) = result.as_object() else {
        return Err(Error::InvalidGetResult);
    };
    if let Some(result_type) = fields.get("resultType") {
        let Some(name) = result_type.as_str() else {
            return Err(Error::InvalidGetResult);
        };
        if name == "input_required" {
            if protocol != Protocol::Modern {
                return Err(Error::UnsupportedResultType);
            }
            return Ok(GetOutcome::InputRequired(mrtr::parse_input_required(
                result,
                &common::mrtr_limits(&limits.common),
            )?));
        }
        if name != "complete" {
            return Err(Error::UnsupportedResultType);
        }
    }
    let description =
        common::optional_string(fields, "description", limits.common.max_description_bytes)?.map(str::to_owned);
    let Some(messages_value) = fields.get("messages") else {
        return Err(Error::InvalidGetResult);
    };
    let readable = messages_value
        .as_array()
        .filter(|items| items.len() <= limits.max_messages);
    let Some(items) = readable else {
        return Err(Error::MessageLimitExceeded);
    };
    let mut messages = Vec::with_capacity(items.len());
    let mut total_content_bytes = description.as_ref().map_or(0, String::len);
    for message in items {
        let message = parse_message(message, limits)?;
        total_content_bytes = total_content_bytes
            .checked_add(message.content_json.len())
            .ok_or(Error::MessageLimitExceeded)?;
        if total_content_bytes > limits.common.max_total_content_bytes {
            return Err(Error::MessageLimitExceeded);
        }
        messages.push(message);
    }
    Ok(GetOutcome::Complete(GetResult {
        description,
        messages,
        cache: common::parse_cache_hints(result)?,
    }))
}

/// Checks that the arguments answer exactly what the prompt declared.
///
/// # Errors
///
/// [`Error::InvalidArguments`] when a required argument is missing, an argument
/// is not a string, an argument was never declared, or the whole object is past
/// `limits`.
pub fn validate_arguments_json(prompt: &Prompt, arguments_json: &str, limits: &Limits) -> Result<(), Error> {
    if arguments_json.len() > limits.max_arguments_json_bytes {
        return Err(Error::InvalidArguments);
    }
    let parsed: Value = serde_json::from_str(arguments_json).map_err(|_| Error::InvalidArguments)?;
    let readable = parsed.as_object().filter(|object| object.len() <= limits.max_arguments);
    let Some(object) = readable else {
        return Err(Error::InvalidArguments);
    };
    common::validate_json_depth(&parsed, limits.common.max_json_depth).map_err(|_| Error::InvalidArguments)?;
    for argument in &prompt.arguments {
        match object.get(&argument.name) {
            None if argument.required => return Err(Error::InvalidArguments),
            Some(value) if !value.is_string() => return Err(Error::InvalidArguments),
            _ => {}
        }
    }
    for name in object.keys() {
        if prompt.argument_named(name).is_none() {
            return Err(Error::InvalidArguments);
        }
    }
    Ok(())
}

/// Writes a `prompts/list` request.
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
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"prompts/list\",\"params\":{{"
    )
    .expect(WRITE_CANNOT_FAIL);
    let mut wrote = false;
    if protocol == Protocol::Modern {
        out.push_str("\"_meta\":");
        out.push_str(modern_metadata_json);
        wrote = true;
    }
    if let Some(value) = cursor {
        if wrote {
            out.push(',');
        }
        out.push_str("\"cursor\":");
        push_json_string(&mut out, value);
    }
    out.push_str("}}");
    out
}

/// Writes a `prompts/get` request, continuing a round trip when there is one.
///
/// # Errors
///
/// [`Error::InvalidArguments`] when the arguments are not JSON, and
/// [`Error::InvalidInputResponses`] when the answers or the carried-back state
/// are not.
pub fn build_get_request(
    request_id: u64,
    protocol: Protocol,
    name: &str,
    arguments_json: &str,
    modern_metadata_json: &str,
    input_responses_json: Option<&str>,
    request_state_json: Option<&str>,
) -> Result<String, Error> {
    let mut out = String::new();
    write!(
        out,
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"prompts/get\",\"params\":{{"
    )
    .expect(WRITE_CANNOT_FAIL);
    if protocol == Protocol::Modern {
        out.push_str("\"_meta\":");
        out.push_str(modern_metadata_json);
        out.push(',');
    }
    out.push_str("\"name\":");
    push_json_string(&mut out, name);
    out.push_str(",\"arguments\":");
    push_compact_json(&mut out, arguments_json, Error::InvalidArguments)?;
    if let Some(responses) = input_responses_json {
        out.push_str(",\"inputResponses\":");
        push_compact_json(&mut out, responses, Error::InvalidInputResponses)?;
        if let Some(state) = request_state_json {
            out.push_str(",\"requestState\":");
            push_compact_json(&mut out, state, Error::InvalidInputResponses)?;
        }
    }
    out.push_str("}}");
    Ok(out)
}

fn parse_prompt(value: &Value, limits: &Limits) -> Result<Prompt, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidPrompt);
    };
    let name =
        common::required_string(object, "name", limits.common.max_name_bytes).map_err(|_| Error::InvalidPrompt)?;
    let title =
        common::optional_string(object, "title", limits.common.max_title_bytes).map_err(|_| Error::InvalidPrompt)?;
    let description = common::optional_string(object, "description", limits.common.max_description_bytes)
        .map_err(|_| Error::InvalidPrompt)?;
    if let Some(icons) = object.get("icons") {
        common::validate_icons(icons, &limits.common).map_err(|_| Error::InvalidPrompt)?;
    }
    if let Some(metadata) = object.get("_meta") {
        if !metadata.is_object() {
            return Err(Error::InvalidPrompt);
        }
        common::bounded_json_length(metadata, limits.common.max_metadata_bytes, limits.common.max_json_depth)
            .map_err(|_| Error::InvalidPrompt)?;
    }
    let argument_values: &[Value] = match object.get("arguments") {
        Some(arguments) => {
            let readable = arguments.as_array().filter(|items| items.len() <= limits.max_arguments);
            let Some(items) = readable else {
                return Err(Error::ArgumentLimitExceeded);
            };
            items
        }
        None => &[],
    };
    let mut arguments: Vec<Argument> = Vec::with_capacity(argument_values.len());
    for argument_value in argument_values {
        let argument = parse_argument(argument_value, &limits.common)?;
        if arguments.iter().any(|previous| previous.name == argument.name) {
            return Err(Error::DuplicateArgument);
        }
        arguments.push(argument);
    }
    let icons_json = match object.get("icons") {
        Some(icons) => Some(common::stringify_value(
            icons,
            limits.common.max_metadata_bytes,
            limits.common.max_json_depth,
        )?),
        None => None,
    };
    let metadata_json = match object.get("_meta") {
        Some(metadata) => Some(common::stringify_value(
            metadata,
            limits.common.max_metadata_bytes,
            limits.common.max_json_depth,
        )?),
        None => None,
    };
    Ok(Prompt {
        name: name.to_owned(),
        title: title.map(str::to_owned),
        description: description.map(str::to_owned),
        arguments,
        icons_json,
        metadata_json,
    })
}

fn parse_argument(value: &Value, limits: &common::Limits) -> Result<Argument, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidArgument);
    };
    let name = common::required_string(object, "name", limits.max_name_bytes).map_err(|_| Error::InvalidArgument)?;
    let description = common::optional_string(object, "description", limits.max_description_bytes)
        .map_err(|_| Error::InvalidArgument)?;
    let required = match object.get("required") {
        Some(value) => value.as_bool().ok_or(Error::InvalidArgument)?,
        None => false,
    };
    Ok(Argument {
        name: name.to_owned(),
        description: description.map(str::to_owned),
        required,
    })
}

fn parse_message(value: &Value, limits: &Limits) -> Result<Message, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidMessage);
    };
    let role = match object.get("role").and_then(Value::as_str) {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        _ => return Err(Error::InvalidMessage),
    };
    let Some(content) = object.get("content") else {
        return Err(Error::InvalidMessage);
    };
    common::validate_prompt_content(content, &limits.common)?;
    let kind = match content.get("type").and_then(Value::as_str).expect(VALIDATED_CONTENT) {
        "text" => ContentKind::Text,
        "image" => ContentKind::Image,
        "audio" => ContentKind::Audio,
        "resource_link" => ContentKind::ResourceLink,
        _ => ContentKind::Resource,
    };
    Ok(Message {
        role,
        content_kind: kind,
        content_json: common::stringify_value(content, limits.max_result_json_bytes, limits.common.max_json_depth)?,
    })
}

fn map_common_list_error(error: common::Error) -> Error {
    match error {
        common::Error::ProtocolFailure => Error::ProtocolFailure,
        common::Error::UnsupportedResultType => Error::UnsupportedResultType,
        _ => Error::InvalidListResult,
    }
}

fn push_compact_json(out: &mut String, json: &str, failure: Error) -> Result<(), Error> {
    let parsed: Value = serde_json::from_str(json).map_err(|_| failure)?;
    out.push_str(&serde_json::to_string(&parsed).expect(SERIALIZE_CANNOT_FAIL));
    Ok(())
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL));
}

#[cfg(test)]
mod tests;
