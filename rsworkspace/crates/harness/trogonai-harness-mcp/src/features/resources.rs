//! The resource catalog: what a server will hand over, and under what name.
//!
//! Nothing here talks to a server, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

use std::collections::HashSet;
use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::feature_cache;
use crate::features::common;
use crate::mrtr;
use crate::number;

pub use crate::features::common::{CacheScope, Protocol, ProtocolError, ResourceContent, ResourceData};
pub use crate::mrtr::InputRequired;

mod constants;
pub use constants::DEFAULT_TEMPLATE_MATCH_STEPS;
use constants::{MAX_TEMPLATE_EXPRESSIONS, SERIALIZE_CANNOT_FAIL, TEXT_SERIALIZE_CANNOT_FAIL, WRITE_CANNOT_FAIL};

/// How much of a resource catalog this client is willing to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// How many pages one catalog may be assembled from.
    pub max_pages: usize,
    /// How many resources one catalog may hold.
    pub max_resources: usize,
    /// How many templates one catalog may hold.
    pub max_templates: usize,
    /// One pagination cursor.
    pub max_cursor_bytes: usize,
    /// The bounds shared with every other feature.
    pub common: common::Limits,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pages: 64,
            max_resources: 4096,
            max_templates: 4096,
            max_cursor_bytes: 4096,
            common: common::Limits::default(),
        }
    }
}

/// Why a resource exchange was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The listing is not the shape the list methods return.
    #[error("the resource listing is not well-formed")]
    InvalidListResult,
    /// One entry of the listing is not a resource.
    #[error("the resource is not well-formed")]
    InvalidResource,
    /// One entry of the listing is not a template this client can match.
    #[error("the resource template is not well-formed")]
    InvalidTemplate,
    /// Two pages, or one page, named the same URI twice.
    #[error("the same resource was listed twice")]
    DuplicateResource,
    /// Two pages, or one page, named the same template twice.
    #[error("the same template was listed twice")]
    DuplicateTemplate,
    /// A page handed back a cursor an earlier page already used.
    #[error("the same cursor was handed back twice")]
    DuplicateCursor,
    /// Pages of one catalog disagree about who may cache it.
    #[error("the pages disagree about the cache scope")]
    InconsistentCacheScope,
    /// The server paginated further than this client will follow.
    #[error("the listing spans too many pages")]
    PaginationLimitExceeded,
    /// The catalog holds more resources than this client will keep.
    #[error("the listing carries too many resources")]
    ResourceLimitExceeded,
    /// The catalog holds more templates than this client will keep.
    #[error("the listing carries too many templates")]
    TemplateLimitExceeded,
    /// The answer is not the shape `resources/read` returns.
    #[error("the resource read result is not well-formed")]
    InvalidReadResult,
    /// The read carries more content than this client will read.
    #[error("the read carries too much content")]
    ContentLimitExceeded,
    /// The round-trip requests attached to the result are not well-formed.
    #[error("the input requests are not well-formed")]
    InvalidInputRequired,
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
    /// A content item is not one of the shapes a resource may carry.
    #[error("the content is not well-formed")]
    InvalidContent,
    /// Something exceeded one of the shared bounds.
    #[error("the response exceeds its limits")]
    MetadataLimitExceeded,
    /// The JSON nests deeper than anything here will walk.
    #[error("the response nests too deeply")]
    JsonDepthLimitExceeded,
    /// The answers to the round-trip requests are not well-formed.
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

/// One resource a server offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Descriptor {
    /// What a `resources/read` asks for.
    pub uri: String,
    /// What the resource is called.
    pub name: String,
    /// A display name, when the server gave one.
    pub title: Option<String>,
    /// What the server says the resource is.
    pub description: Option<String>,
    /// The mime type, when the server named one.
    pub mime_type: Option<String>,
    /// How large the server says it is.
    pub size: Option<u64>,
    /// The server's icons, kept as JSON.
    pub icons_json: Option<String>,
    /// The server's annotations, kept as JSON.
    pub annotations_json: Option<String>,
    /// The server's `_meta`, kept as JSON.
    pub metadata_json: Option<String>,
}

/// One family of resources, named by a URI template.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Template {
    /// The RFC 6570 template the family is named by.
    pub uri_template: String,
    /// What the family is called.
    pub name: String,
    /// A display name, when the server gave one.
    pub title: Option<String>,
    /// What the server says the family is.
    pub description: Option<String>,
    /// The mime type, when the server named one.
    pub mime_type: Option<String>,
    /// The server's icons, kept as JSON.
    pub icons_json: Option<String>,
    /// The server's annotations, kept as JSON.
    pub annotations_json: Option<String>,
    /// The server's `_meta`, kept as JSON.
    pub metadata_json: Option<String>,
}

/// One page of a `resources/list` answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourcePage {
    /// The resources this page listed.
    pub items: Vec<Descriptor>,
    /// The cursor that asks for the next page, when there is one.
    pub next_cursor: Option<String>,
    /// How long, and for whom, the page may be cached.
    pub cache: common::CacheHints,
}

/// One page of a `resources/templates/list` answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplatePage {
    /// The templates this page listed.
    pub items: Vec<Template>,
    /// The cursor that asks for the next page, when there is one.
    pub next_cursor: Option<String>,
    /// How long, and for whom, the page may be cached.
    pub cache: common::CacheHints,
}

/// A whole resource listing, assembled from its pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceCatalog {
    /// Every resource, sorted by URI then name.
    pub items: Vec<Descriptor>,
    /// When the first page arrived.
    pub fetched_at_ms: u64,
    /// When the shortest-lived page stops being fresh.
    pub expires_at_ms: u64,
    /// Who may cache the catalog.
    pub cache_scope: CacheScope,
}

impl ResourceCatalog {
    /// Whether the catalog listed this exact URI.
    #[must_use]
    pub fn contains_uri(&self, uri: &str) -> bool {
        self.items.iter().any(|item| item.uri == uri)
    }
}

/// A whole template listing, assembled from its pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateCatalog {
    /// Every template, sorted by template then name.
    pub items: Vec<Template>,
    /// When the first page arrived.
    pub fetched_at_ms: u64,
    /// When the shortest-lived page stops being fresh.
    pub expires_at_ms: u64,
    /// Who may cache the catalog.
    pub cache_scope: CacheScope,
}

#[derive(Clone, Debug)]
struct Pagination {
    cursors: HashSet<String>,
    protocol: Protocol,
    pages: usize,
    first_received_at_ms: Option<u64>,
    expires_at_ms: Option<u64>,
    cache_scope: Option<CacheScope>,
}

impl Pagination {
    fn new(protocol: Protocol) -> Self {
        Self {
            cursors: HashSet::new(),
            protocol,
            pages: 0,
            first_received_at_ms: None,
            expires_at_ms: None,
            cache_scope: None,
        }
    }

    fn accept(
        &mut self,
        next_cursor: Option<String>,
        cache: common::CacheHints,
        received_at_ms: u64,
        max_pages: usize,
    ) -> Result<(), Error> {
        let next_pages = self.pages.checked_add(1).ok_or(Error::PaginationLimitExceeded)?;
        if next_pages > max_pages {
            return Err(Error::PaginationLimitExceeded);
        }
        if let Some(cursor) = &next_cursor
            && self.cursors.contains(cursor)
        {
            return Err(Error::DuplicateCursor);
        }
        if let Some(scope) = self.cache_scope
            && scope != cache.scope
        {
            return Err(Error::InconsistentCacheScope);
        }
        if let Some(cursor) = next_cursor {
            self.cursors.insert(cursor);
        }
        self.pages = next_pages;
        if self.first_received_at_ms.is_none() {
            self.first_received_at_ms = Some(received_at_ms);
        }
        self.cache_scope = self.cache_scope.or(Some(cache.scope));
        let page_expiry = feature_cache::page_expiry(
            match self.protocol {
                Protocol::Legacy => feature_cache::Protocol::Legacy,
                Protocol::Modern => feature_cache::Protocol::Modern,
            },
            received_at_ms,
            cache.ttl_ms,
        );
        self.expires_at_ms = Some(feature_cache::earliest_expiry(self.expires_at_ms, page_expiry));
        Ok(())
    }
}

/// Assembles a [`ResourceCatalog`] out of pages that have to agree.
#[derive(Clone, Debug)]
pub struct ResourceCatalogBuilder {
    items: Vec<Descriptor>,
    pagination: Pagination,
}

impl ResourceCatalogBuilder {
    /// Starts an empty catalog for one protocol revision.
    #[must_use]
    pub fn new(protocol: Protocol) -> Self {
        Self {
            items: Vec::new(),
            pagination: Pagination::new(protocol),
        }
    }

    /// Folds one page into the catalog.
    ///
    /// # Errors
    ///
    /// [`Error::DuplicateResource`], [`Error::DuplicateCursor`] and
    /// [`Error::InconsistentCacheScope`] when the page disagrees with what came
    /// before, and [`Error::PaginationLimitExceeded`] or
    /// [`Error::ResourceLimitExceeded`] when it takes the catalog past `limits`.
    pub fn append_page(&mut self, page: ResourcePage, received_at_ms: u64, limits: &Limits) -> Result<(), Error> {
        self.pagination
            .accept(page.next_cursor, page.cache, received_at_ms, limits.max_pages)?;
        let total = self
            .items
            .len()
            .checked_add(page.items.len())
            .ok_or(Error::ResourceLimitExceeded)?;
        if total > limits.max_resources {
            return Err(Error::ResourceLimitExceeded);
        }
        for (index, item) in page.items.iter().enumerate() {
            let repeated = self
                .items
                .iter()
                .chain(&page.items[..index])
                .any(|existing| existing.uri == item.uri);
            if repeated {
                return Err(Error::DuplicateResource);
            }
        }
        self.items.extend(page.items);
        Ok(())
    }

    /// Closes the catalog, sorted by URI then name.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidListResult`] when no page was ever folded in.
    pub fn finish(&mut self) -> Result<ResourceCatalog, Error> {
        if self.pagination.pages == 0 {
            return Err(Error::InvalidListResult);
        }
        let mut items = std::mem::take(&mut self.items);
        items.sort_by(|left, right| left.uri.cmp(&right.uri).then_with(|| left.name.cmp(&right.name)));
        Ok(ResourceCatalog {
            items,
            fetched_at_ms: self.pagination.first_received_at_ms.unwrap_or_default(),
            expires_at_ms: self.pagination.expires_at_ms.unwrap_or_default(),
            cache_scope: self.pagination.cache_scope.unwrap_or_default(),
        })
    }
}

/// Assembles a [`TemplateCatalog`] out of pages that have to agree.
#[derive(Clone, Debug)]
pub struct TemplateCatalogBuilder {
    items: Vec<Template>,
    pagination: Pagination,
}

impl TemplateCatalogBuilder {
    /// Starts an empty catalog for one protocol revision.
    #[must_use]
    pub fn new(protocol: Protocol) -> Self {
        Self {
            items: Vec::new(),
            pagination: Pagination::new(protocol),
        }
    }

    /// Folds one page into the catalog.
    ///
    /// # Errors
    ///
    /// [`Error::DuplicateTemplate`], [`Error::DuplicateCursor`] and
    /// [`Error::InconsistentCacheScope`] when the page disagrees with what came
    /// before, and [`Error::PaginationLimitExceeded`] or
    /// [`Error::TemplateLimitExceeded`] when it takes the catalog past `limits`.
    pub fn append_page(&mut self, page: TemplatePage, received_at_ms: u64, limits: &Limits) -> Result<(), Error> {
        self.pagination
            .accept(page.next_cursor, page.cache, received_at_ms, limits.max_pages)?;
        let total = self
            .items
            .len()
            .checked_add(page.items.len())
            .ok_or(Error::TemplateLimitExceeded)?;
        if total > limits.max_templates {
            return Err(Error::TemplateLimitExceeded);
        }
        for (index, item) in page.items.iter().enumerate() {
            let repeated = self
                .items
                .iter()
                .chain(&page.items[..index])
                .any(|existing| existing.uri_template == item.uri_template);
            if repeated {
                return Err(Error::DuplicateTemplate);
            }
        }
        self.items.extend(page.items);
        Ok(())
    }

    /// Closes the catalog, sorted by template then name.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidListResult`] when no page was ever folded in.
    pub fn finish(&mut self) -> Result<TemplateCatalog, Error> {
        if self.pagination.pages == 0 {
            return Err(Error::InvalidListResult);
        }
        let mut items = std::mem::take(&mut self.items);
        items.sort_by(|left, right| {
            left.uri_template
                .cmp(&right.uri_template)
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(TemplateCatalog {
            items,
            fetched_at_ms: self.pagination.first_received_at_ms.unwrap_or_default(),
            expires_at_ms: self.pagination.expires_at_ms.unwrap_or_default(),
            cache_scope: self.pagination.cache_scope.unwrap_or_default(),
        })
    }
}

/// What a `resources/read` handed over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadResult {
    /// The contents, in the order the server sent them.
    pub contents: Vec<ResourceContent>,
    /// How long, and for whom, the read may be cached.
    pub cache: common::CacheHints,
    /// Whether the read may be cached at all.
    pub cache_eligible: bool,
}

/// What the request that produced a read carried.
///
/// A read that depended on answers somebody typed is not the same read anybody
/// else would get, so it is never cached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ReadRequestProvenance {
    /// Whether the request carried answers to round-trip questions.
    pub input_responses_present: bool,
    /// Whether the request carried opaque server state.
    pub request_state_present: bool,
}

impl ReadRequestProvenance {
    const fn cache_eligible(self) -> bool {
        !self.input_responses_present && !self.request_state_present
    }
}

/// What a `resources/read` came back as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    /// The server handed the resource over.
    Complete(ReadResult),
    /// The server needs answers before it will.
    InputRequired(InputRequired),
    /// The server answered with an error.
    ProtocolFailure(ProtocolError),
}

/// Whether a failed read may be answered from a stale cached copy.
///
/// The argument is the name of the error the transport reported, because the
/// reference matches on an `anyerror` whose members come from every layer the
/// request passed through. Only a transport that dropped qualifies: a refusal,
/// a timeout, or an authentication failure means the server had something to
/// say, and answering those from a stale copy would hide it.
#[must_use]
pub fn stale_fallback_eligible(error_name: &str) -> bool {
    matches!(
        error_name,
        "McpConnectionClosed"
            | "ConnectionResetByPeer"
            | "ConnectionTimedOut"
            | "HttpConnectionClosing"
            | "BrokenPipe"
            | "EndOfStream"
    )
}

/// Reads one page of a `resources/list` answer.
///
/// # Errors
///
/// [`Error::InvalidListResult`] for anything that is not this listing, and
/// [`Error::InvalidResource`] for an entry that is not a resource.
pub fn parse_resource_page(response: &str, protocol: Protocol, limits: &Limits) -> Result<ResourcePage, Error> {
    let parsed = common::parse_envelope(response, &limits.common)?;
    let result = common::complete_result(&parsed, protocol).map_err(map_common_result_error)?;
    let Some(value) = result.get("resources") else {
        return Err(Error::InvalidListResult);
    };
    let readable = value.as_array().filter(|items| items.len() <= limits.max_resources);
    let Some(entries) = readable else {
        return Err(Error::InvalidListResult);
    };
    let mut items = Vec::with_capacity(entries.len());
    for item in entries {
        items.push(parse_descriptor(item, &limits.common)?);
    }
    Ok(ResourcePage {
        items,
        next_cursor: parse_cursor(result, limits.max_cursor_bytes)?,
        cache: common::parse_cache_hints(result)?,
    })
}

/// Reads one page of a `resources/templates/list` answer.
///
/// # Errors
///
/// [`Error::InvalidListResult`] for anything that is not this listing, and
/// [`Error::InvalidTemplate`] for a template this client could never match.
pub fn parse_template_page(response: &str, protocol: Protocol, limits: &Limits) -> Result<TemplatePage, Error> {
    let parsed = common::parse_envelope(response, &limits.common)?;
    let result = common::complete_result(&parsed, protocol).map_err(map_common_result_error)?;
    let Some(value) = result.get("resourceTemplates") else {
        return Err(Error::InvalidListResult);
    };
    let readable = value.as_array().filter(|items| items.len() <= limits.max_templates);
    let Some(entries) = readable else {
        return Err(Error::InvalidListResult);
    };
    let mut items = Vec::with_capacity(entries.len());
    for item in entries {
        items.push(parse_template(item, &limits.common)?);
    }
    Ok(TemplatePage {
        items,
        next_cursor: parse_cursor(result, limits.max_cursor_bytes)?,
        cache: common::parse_cache_hints(result)?,
    })
}

/// Reads a `resources/read` answer from a request that carried nothing.
///
/// # Errors
///
/// The same as [`parse_read_outcome_for_request`].
pub fn parse_read_outcome(response: &str, protocol: Protocol, limits: &Limits) -> Result<ReadOutcome, Error> {
    parse_read_outcome_for_request(response, protocol, limits, ReadRequestProvenance::default())
}

/// Reads a `resources/read` answer, knowing what the request that produced it
/// carried.
///
/// # Errors
///
/// [`Error::InvalidReadResult`] for anything that is not one of the three
/// outcomes, [`Error::UnsupportedResultType`] when the server asked for input
/// on a protocol that has no way to answer, and [`Error::ContentLimitExceeded`]
/// for a read larger than `limits`.
pub fn parse_read_outcome_for_request(
    response: &str,
    protocol: Protocol,
    limits: &Limits,
    provenance: ReadRequestProvenance,
) -> Result<ReadOutcome, Error> {
    let parsed = common::parse_envelope(response, &limits.common)?;
    let Some(envelope) = parsed.as_object() else {
        return Err(Error::InvalidReadResult);
    };
    if let Some(protocol_error) = envelope.get("error") {
        return Ok(ReadOutcome::ProtocolFailure(common::parse_protocol_error(
            protocol_error,
            &limits.common,
        )?));
    }
    let Some(result) = envelope.get("result") else {
        return Err(Error::InvalidReadResult);
    };
    let Some(fields) = result.as_object() else {
        return Err(Error::InvalidReadResult);
    };
    if let Some(result_type) = fields.get("resultType") {
        let Some(name) = result_type.as_str() else {
            return Err(Error::InvalidReadResult);
        };
        if name == "input_required" {
            if protocol != Protocol::Modern {
                return Err(Error::UnsupportedResultType);
            }
            return Ok(ReadOutcome::InputRequired(mrtr::parse_input_required(
                result,
                &common::mrtr_limits(&limits.common),
            )?));
        }
        if name != "complete" {
            return Err(Error::UnsupportedResultType);
        }
    }
    let Some(contents_value) = fields.get("contents") else {
        return Err(Error::InvalidReadResult);
    };
    let readable = contents_value
        .as_array()
        .filter(|items| items.len() <= limits.common.max_content_items);
    let Some(entries) = readable else {
        return Err(Error::ContentLimitExceeded);
    };
    let mut contents = Vec::with_capacity(entries.len());
    let mut total_content_bytes: usize = 0;
    for content in entries {
        let content = common::parse_resource_content(content, &limits.common)?;
        total_content_bytes = total_content_bytes
            .checked_add(resource_content_bytes(&content))
            .ok_or(Error::ContentLimitExceeded)?;
        if total_content_bytes > limits.common.max_total_content_bytes {
            return Err(Error::ContentLimitExceeded);
        }
        contents.push(content);
    }
    Ok(ReadOutcome::Complete(ReadResult {
        contents,
        cache: common::parse_cache_hints(result)?,
        cache_eligible: provenance.cache_eligible(),
    }))
}

fn resource_content_bytes(content: &ResourceContent) -> usize {
    let mut total = content.uri.len();
    for value in [&content.mime_type, &content.annotations_json, &content.metadata_json]
        .into_iter()
        .flatten()
    {
        total = total.saturating_add(value.len());
    }
    let data = match &content.data {
        ResourceData::Text(value) | ResourceData::Blob(value) => value.len(),
    };
    total.saturating_add(data)
}

/// Writes a `resources/list` request.
#[must_use]
pub fn build_list_request(
    request_id: u64,
    protocol: Protocol,
    cursor: Option<&str>,
    modern_metadata_json: &str,
) -> String {
    build_paginated_request(request_id, protocol, "resources/list", cursor, modern_metadata_json)
}

/// Writes a `resources/templates/list` request.
#[must_use]
pub fn build_templates_list_request(
    request_id: u64,
    protocol: Protocol,
    cursor: Option<&str>,
    modern_metadata_json: &str,
) -> String {
    build_paginated_request(
        request_id,
        protocol,
        "resources/templates/list",
        cursor,
        modern_metadata_json,
    )
}

/// Writes a `resources/read` request, continuing a round trip when there is
/// one.
///
/// # Errors
///
/// [`Error::InvalidInputResponses`] when the answers or the carried-back state
/// are not JSON.
pub fn build_read_request(
    request_id: u64,
    protocol: Protocol,
    uri: &str,
    modern_metadata_json: &str,
    input_responses_json: Option<&str>,
    request_state_json: Option<&str>,
) -> Result<String, Error> {
    let mut out = String::new();
    write!(
        out,
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"resources/read\",\"params\":{{"
    )
    .expect(WRITE_CANNOT_FAIL);
    if protocol == Protocol::Modern {
        out.push_str("\"_meta\":");
        out.push_str(modern_metadata_json);
        out.push(',');
    }
    out.push_str("\"uri\":");
    push_json_string(&mut out, uri);
    if let Some(responses) = input_responses_json {
        out.push_str(",\"inputResponses\":");
        push_compact_json(&mut out, responses)?;
        if let Some(state) = request_state_json {
            out.push_str(",\"requestState\":");
            push_compact_json(&mut out, state)?;
        }
    }
    out.push_str("}}");
    Ok(out)
}

/// Whether a template could have produced this URI, on the default budget.
#[must_use]
pub fn template_may_resolve(template: &str, uri: &str) -> bool {
    let mut budget = TemplateMatchBudget::new(DEFAULT_TEMPLATE_MATCH_STEPS);
    match_template_with_budget(template, uri, &mut budget) == TemplateMatchResult::Matches
}

/// What matching a template against a URI concluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TemplateMatchResult {
    /// The template could have produced the URI.
    Matches,
    /// It could not.
    NoMatch,
    /// Deciding would have cost more work than the budget allowed.
    WorkLimitExceeded,
}

/// A shared allowance of comparison work.
///
/// One budget is spent across every candidate in a catalog, so a catalog of
/// adversarial templates costs a bounded amount of work in total rather than a
/// bounded amount each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TemplateMatchBudget {
    /// How much work is left.
    pub remaining: usize,
    /// Whether the budget ran out at any point.
    pub exhausted: bool,
}

impl TemplateMatchBudget {
    /// Starts a budget with room for `max_steps` byte comparisons.
    #[must_use]
    pub const fn new(max_steps: usize) -> Self {
        Self {
            remaining: max_steps,
            exhausted: false,
        }
    }

    fn consume(&mut self, count: usize) -> bool {
        if count > self.remaining {
            self.remaining = 0;
            self.exhausted = true;
            return false;
        }
        self.remaining -= count;
        true
    }
}

/// Whether a template could have produced this URI, charging a shared budget.
#[must_use]
pub fn match_template_with_budget(template: &str, uri: &str, budget: &mut TemplateMatchBudget) -> TemplateMatchResult {
    let template = template.as_bytes();
    let uri = uri.as_bytes();
    let max_uri_bytes = common::Limits::default().max_uri_bytes;
    if template.len() > max_uri_bytes || uri.len() > max_uri_bytes {
        return TemplateMatchResult::NoMatch;
    }
    let Some(parse_steps) = template.len().checked_mul(2) else {
        budget.exhausted = true;
        budget.remaining = 0;
        return TemplateMatchResult::WorkLimitExceeded;
    };
    if !budget.consume(parse_steps) {
        return TemplateMatchResult::WorkLimitExceeded;
    }
    let Some(parsed) = parse_uri_template(template) else {
        return TemplateMatchResult::NoMatch;
    };
    let matches = match_template_from(&parsed, uri, 0, 0, budget);
    if budget.exhausted {
        return TemplateMatchResult::WorkLimitExceeded;
    }
    if matches {
        TemplateMatchResult::Matches
    } else {
        TemplateMatchResult::NoMatch
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TemplateOperator {
    Simple,
    Reserved,
    Fragment,
    Label,
    Path,
    PathParameter,
    Query,
    QueryContinuation,
}

#[derive(Clone, Copy, Debug)]
struct TemplateExpression<'template> {
    open: usize,
    close: usize,
    operator: TemplateOperator,
    variable: &'template [u8],
}

#[derive(Clone, Debug)]
struct ParsedTemplate<'template> {
    source: &'template [u8],
    expressions: Vec<TemplateExpression<'template>>,
}

fn parse_uri_template(template: &[u8]) -> Option<ParsedTemplate<'_>> {
    let mut expressions: Vec<TemplateExpression<'_>> = Vec::new();
    let mut literal_start = 0;
    let mut index = 0;
    while index < template.len() {
        if template[index] == b'}' {
            return None;
        }
        if template[index] != b'{' {
            index += 1;
            continue;
        }
        if !expressions.is_empty() && literal_start == index {
            return None;
        }
        if !valid_template_literal(&template[literal_start..index]) {
            return None;
        }
        if expressions.len() >= MAX_TEMPLATE_EXPRESSIONS {
            return None;
        }
        let open = index;
        index += 1;
        let expression_start = index;
        while index < template.len() && template[index] != b'}' {
            if template[index] == b'{' {
                return None;
            }
            index += 1;
        }
        if index >= template.len() || index == expression_start {
            return None;
        }
        let close = index;
        expressions.push(parse_template_expression(
            &template[expression_start..close],
            open,
            close,
        )?);
        index += 1;
        literal_start = index;
    }
    if !valid_template_literal(&template[literal_start..]) {
        return None;
    }
    Some(ParsedTemplate {
        source: template,
        expressions,
    })
}

fn parse_template_expression(expression: &[u8], open: usize, close: usize) -> Option<TemplateExpression<'_>> {
    let operator = match expression[0] {
        b'+' => TemplateOperator::Reserved,
        b'#' => TemplateOperator::Fragment,
        b'.' => TemplateOperator::Label,
        b'/' => TemplateOperator::Path,
        b';' => TemplateOperator::PathParameter,
        b'?' => TemplateOperator::Query,
        b'&' => TemplateOperator::QueryContinuation,
        _ => TemplateOperator::Simple,
    };
    let variable_start = usize::from(operator != TemplateOperator::Simple);
    let variable = &expression[variable_start..];
    if !valid_template_variable(variable) {
        return None;
    }
    Some(TemplateExpression {
        open,
        close,
        operator,
        variable,
    })
}

fn valid_template_variable(variable: &[u8]) -> bool {
    if variable.is_empty() || variable[0] == b'.' || variable[variable.len() - 1] == b'.' {
        return false;
    }
    let mut previous_dot = false;
    for &byte in variable {
        if byte == b'.' {
            if previous_dot {
                return false;
            }
            previous_dot = true;
            continue;
        }
        previous_dot = false;
        if !byte.is_ascii_alphanumeric() && byte != b'_' {
            return false;
        }
    }
    true
}

fn valid_template_literal(literal: &[u8]) -> bool {
    let mut index = 0;
    while index < literal.len() {
        let byte = literal[index];
        if byte == b'%' {
            if index + 2 >= literal.len()
                || !literal[index + 1].is_ascii_hexdigit()
                || !literal[index + 2].is_ascii_hexdigit()
            {
                return false;
            }
            index += 3;
            continue;
        }
        if !is_unreserved(byte) && !is_reserved(byte) {
            return false;
        }
        index += 1;
    }
    true
}

fn match_template_from(
    parsed: &ParsedTemplate<'_>,
    uri: &[u8],
    expression_index: usize,
    uri_index: usize,
    budget: &mut TemplateMatchBudget,
) -> bool {
    let literal_start = if expression_index == 0 {
        0
    } else {
        parsed.expressions[expression_index - 1].close + 1
    };
    if expression_index == parsed.expressions.len() {
        return bounded_equal(&parsed.source[literal_start..], &uri[uri_index..], budget);
    }

    let expression = parsed.expressions[expression_index];
    let literal = &parsed.source[literal_start..expression.open];
    if !bounded_starts_with(&uri[uri_index..], literal, budget) {
        return false;
    }
    let value_start = uri_index + literal.len();
    let next_literal_end = if expression_index + 1 < parsed.expressions.len() {
        parsed.expressions[expression_index + 1].open
    } else {
        parsed.source.len()
    };
    let next_literal = &parsed.source[expression.close + 1..next_literal_end];

    if expression_index + 1 == parsed.expressions.len() && next_literal.is_empty() {
        return expression_matches(&expression, &uri[value_start..], budget);
    }

    if !next_literal.is_empty() {
        let mut search_start = value_start;
        while let Some(value_end) = find_template_literal(uri, next_literal, search_start, budget) {
            if expression_matches(&expression, &uri[value_start..value_end], budget)
                && match_template_from(parsed, uri, expression_index + 1, value_end, budget)
            {
                return true;
            }
            if budget.exhausted {
                return false;
            }
            let Some(next_start) = value_end.checked_add(1) else {
                return false;
            };
            search_start = next_start;
        }
        return false;
    }

    // Catalog parsing rejects adjacent expressions because they have no literal
    // boundary for deterministic bounded matching.
    false
}

fn find_template_literal(uri: &[u8], literal: &[u8], start: usize, budget: &mut TemplateMatchBudget) -> Option<usize> {
    if literal.is_empty() || start > uri.len() {
        return None;
    }
    let mut search_start = start;
    while search_start < uri.len() {
        let Some(offset) = uri[search_start..].iter().position(|&byte| byte == literal[0]) else {
            budget.consume(uri.len() - search_start);
            return None;
        };
        let index = search_start + offset;
        if !budget.consume(index - search_start + 1) {
            return None;
        }
        if literal.len() > uri.len() - index {
            return None;
        }
        if bounded_equal(&uri[index..index + literal.len()], literal, budget) {
            return Some(index);
        }
        if budget.exhausted {
            return None;
        }
        search_start = index + 1;
    }
    None
}

fn bounded_starts_with(value: &[u8], prefix: &[u8], budget: &mut TemplateMatchBudget) -> bool {
    if prefix.len() > value.len() {
        return false;
    }
    bounded_equal(&value[..prefix.len()], prefix, budget)
}

fn bounded_equal(left: &[u8], right: &[u8], budget: &mut TemplateMatchBudget) -> bool {
    if left.len() != right.len() {
        return false;
    }
    if !budget.consume(left.len()) {
        return false;
    }
    left == right
}

fn expression_matches(expression: &TemplateExpression<'_>, value: &[u8], budget: &mut TemplateMatchBudget) -> bool {
    match expression.operator {
        TemplateOperator::Simple => valid_expanded_value(value, false, budget),
        TemplateOperator::Reserved => valid_expanded_value(value, true, budget),
        TemplateOperator::Fragment => {
            value.is_empty() || (value[0] == b'#' && valid_expanded_value(&value[1..], true, budget))
        }
        TemplateOperator::Label => {
            value.is_empty() || (value[0] == b'.' && valid_expanded_value(&value[1..], false, budget))
        }
        TemplateOperator::Path => {
            value.is_empty() || (value[0] == b'/' && valid_expanded_value(&value[1..], false, budget))
        }
        TemplateOperator::PathParameter => named_expansion_matches(b';', expression.variable, value, true, budget),
        TemplateOperator::Query => named_expansion_matches(b'?', expression.variable, value, false, budget),
        TemplateOperator::QueryContinuation => named_expansion_matches(b'&', expression.variable, value, false, budget),
    }
}

fn named_expansion_matches(
    prefix: u8,
    variable: &[u8],
    value: &[u8],
    value_optional: bool,
    budget: &mut TemplateMatchBudget,
) -> bool {
    if value.is_empty() {
        return true;
    }
    if value[0] != prefix
        || value.len() < variable.len() + 1
        || !bounded_equal(&value[1..variable.len() + 1], variable, budget)
    {
        return false;
    }
    let remainder = &value[variable.len() + 1..];
    if remainder.is_empty() {
        return value_optional;
    }
    if remainder[0] != b'=' {
        return false;
    }
    valid_expanded_value(&remainder[1..], false, budget)
}

fn valid_expanded_value(value: &[u8], allow_reserved: bool, budget: &mut TemplateMatchBudget) -> bool {
    let mut index = 0;
    while index < value.len() {
        let byte = value[index];
        if byte == b'%' {
            if !budget.consume(3) {
                return false;
            }
            if index + 2 >= value.len()
                || !value[index + 1].is_ascii_hexdigit()
                || !value[index + 2].is_ascii_hexdigit()
            {
                return false;
            }
            index += 3;
            continue;
        }
        if !budget.consume(1) {
            return false;
        }
        if !(is_unreserved(byte) || (allow_reserved && is_reserved(byte))) {
            return false;
        }
        index += 1;
    }
    true
}

const fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

const fn is_reserved(byte: u8) -> bool {
    matches!(
        byte,
        b':' | b'/'
            | b'?'
            | b'#'
            | b'['
            | b']'
            | b'@'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
    )
}

fn parse_descriptor(value: &Value, limits: &common::Limits) -> Result<Descriptor, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidResource);
    };
    let uri = common::required_string(object, "uri", limits.max_uri_bytes).map_err(|_| Error::InvalidResource)?;
    let name = common::required_string(object, "name", limits.max_name_bytes).map_err(|_| Error::InvalidResource)?;
    let fields = parse_descriptor_fields(object, limits)?;
    Ok(Descriptor {
        uri: uri.to_owned(),
        name: name.to_owned(),
        title: fields.title,
        description: fields.description,
        mime_type: fields.mime_type,
        size: fields.size,
        icons_json: fields.icons_json,
        annotations_json: fields.annotations_json,
        metadata_json: fields.metadata_json,
    })
}

fn parse_template(value: &Value, limits: &common::Limits) -> Result<Template, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::InvalidTemplate);
    };
    let uri_template =
        common::required_string(object, "uriTemplate", limits.max_uri_bytes).map_err(|_| Error::InvalidTemplate)?;
    if parse_uri_template(uri_template.as_bytes()).is_none() {
        return Err(Error::InvalidTemplate);
    }
    let name = common::required_string(object, "name", limits.max_name_bytes).map_err(|_| Error::InvalidTemplate)?;
    let fields = parse_descriptor_fields(object, limits).map_err(|_| Error::InvalidTemplate)?;
    Ok(Template {
        uri_template: uri_template.to_owned(),
        name: name.to_owned(),
        title: fields.title,
        description: fields.description,
        mime_type: fields.mime_type,
        icons_json: fields.icons_json,
        annotations_json: fields.annotations_json,
        metadata_json: fields.metadata_json,
    })
}

struct DescriptorFields {
    title: Option<String>,
    description: Option<String>,
    mime_type: Option<String>,
    size: Option<u64>,
    icons_json: Option<String>,
    annotations_json: Option<String>,
    metadata_json: Option<String>,
}

fn parse_descriptor_fields(object: &Map<String, Value>, limits: &common::Limits) -> Result<DescriptorFields, Error> {
    let title = common::optional_string(object, "title", limits.max_title_bytes)?;
    let description = common::optional_string(object, "description", limits.max_description_bytes)?;
    let mime_type = common::optional_string(object, "mimeType", limits.max_title_bytes)?;
    if let Some(icons) = object.get("icons") {
        common::validate_icons(icons, limits)?;
    }
    if let Some(annotations) = object.get("annotations") {
        common::validate_annotations(annotations, limits)?;
    }
    if let Some(metadata) = object.get("_meta") {
        if !metadata.is_object() {
            return Err(Error::InvalidContent);
        }
        common::bounded_json_length(metadata, limits.max_metadata_bytes, limits.max_json_depth)?;
    }
    let size = match object.get("size") {
        Some(value) => Some(non_negative_u64(value).ok_or(Error::InvalidContent)?),
        None => None,
    };
    let stringify = |name: &str| -> Result<Option<String>, Error> {
        match object.get(name) {
            Some(value) => Ok(Some(common::stringify_value(
                value,
                limits.max_metadata_bytes,
                limits.max_json_depth,
            )?)),
            None => Ok(None),
        }
    };
    Ok(DescriptorFields {
        title: title.map(str::to_owned),
        description: description.map(str::to_owned),
        mime_type: mime_type.map(str::to_owned),
        size,
        icons_json: stringify("icons")?,
        annotations_json: stringify("annotations")?,
        metadata_json: stringify("_meta")?,
    })
}

fn build_paginated_request(
    request_id: u64,
    protocol: Protocol,
    method: &str,
    cursor: Option<&str>,
    modern_metadata_json: &str,
) -> String {
    let mut out = String::new();
    write!(out, "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":").expect(WRITE_CANNOT_FAIL);
    push_json_string(&mut out, method);
    out.push_str(",\"params\":{");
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

fn parse_cursor(result: &Value, max_bytes: usize) -> Result<Option<String>, Error> {
    let Some(cursor) = result.get("nextCursor") else {
        return Ok(None);
    };
    let readable = cursor.as_str().filter(|text| text.len() <= max_bytes);
    let Some(text) = readable else {
        return Err(Error::InvalidListResult);
    };
    Ok(Some(text.to_owned()))
}

fn map_common_result_error(error: common::Error) -> Error {
    match error {
        common::Error::ProtocolFailure => Error::ProtocolFailure,
        common::Error::UnsupportedResultType => Error::UnsupportedResultType,
        _ => Error::InvalidListResult,
    }
}

fn non_negative_u64(value: &Value) -> Option<u64> {
    number::from_value(value, &number::Limits::default())
        .ok()
        .flatten()
        .and_then(|number| number.to_non_negative_usize())
        .and_then(|count| u64::try_from(count).ok())
}

fn push_compact_json(out: &mut String, json: &str) -> Result<(), Error> {
    let parsed: Value = serde_json::from_str(json).map_err(|_| Error::InvalidInputResponses)?;
    out.push_str(&serde_json::to_string(&parsed).expect(SERIALIZE_CANNOT_FAIL));
    Ok(())
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL));
}

#[cfg(test)]
mod tests;
