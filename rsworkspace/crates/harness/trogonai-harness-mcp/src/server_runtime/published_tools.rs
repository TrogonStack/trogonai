//! Turning what a server published into tools the model can be shown.
//!
//! A server names its own tools, and two servers may name theirs the same. The
//! model is shown one flat list, so every published tool is given a second
//! name that carries the server it came from, sanitized to what a tool name is
//! allowed to be, capped to a length, and made unique against both the builtin
//! tools and the tools every other server already claimed.
//!
//! A name is claimed once per server-and-tool identity: asking again for the
//! same pair returns the alias it was already given rather than claiming a
//! second one. A caller building one server's catalog hands in the set of
//! names already taken and gets it back with this server's names added,
//! which is why [`McpServer::retract_tool_names`] exists to give them back
//! when the catalog goes.
//!
//! The searchable text and the tags are built once, here, rather than at every
//! search. Both are ASCII-lowercased, and both are tokenized the same way, so a
//! query written in any casing finds a tool named in any other.
//!
//! [`McpServer::retract_tool_names`]: crate::server_runtime::server::McpServer::retract_tool_names

use std::collections::{HashMap, HashSet};

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_text::ascii::contains_ignore_case;

use crate::contract::McpTransport;
use crate::features::tools;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::server_runtime::catalog::{McpTool, ToolCatalogSnapshot};
use crate::server_runtime::limits::MAX_MCP_TOOL_TAGS;
use crate::streamable_http::validate_tool_input_schema_headers;

mod constants;
pub use constants::MAX_TOOL_NAME_BYTES;
use constants::{TRACE_SCOPE, UNDESCRIBED};

/// Whether a prefixed tool name belongs to `server_name`.
#[must_use]
pub fn matches_server(name: &str, server_name: &str) -> bool {
    let Some(segment) = name.strip_prefix("mcp_") else {
        return false;
    };
    let source = if server_name.is_empty() { "server" } else { server_name };
    if segment.len() <= source.len() {
        return false;
    }
    for (index, byte) in source.bytes().enumerate() {
        let normalized = if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' {
            byte
        } else {
            b'_'
        };
        if segment.as_bytes()[index] != normalized {
            return false;
        }
    }
    segment.as_bytes()[source.len()] == b'_'
}

/// The names a published tool may not be given.
pub trait ReservedToolNames {
    /// Whether something other than an MCP server already answers to this name.
    fn is_reserved(&self, name: &str) -> bool;
}

/// Nothing is reserved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NoReservedToolNames;

impl ReservedToolNames for NoReservedToolNames {
    fn is_reserved(&self, _name: &str) -> bool {
        false
    }
}

/// Whether a byte is one a search token is made of.
const fn is_search_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// The runs of search bytes in a piece of text, in order.
///
/// Every byte a token is made of is ASCII, so a token is ASCII whatever the
/// text around it was.
fn search_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    for byte in text.bytes() {
        if is_search_byte(byte) {
            token.push(char::from(byte));
        } else if !token.is_empty() {
            tokens.push(std::mem::take(&mut token));
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

/// Writes a name segment with everything a tool name may not carry replaced.
///
/// A byte that is not allowed becomes an underscore rather than disappearing,
/// so two tools whose names differ only in punctuation stay different names.
fn write_sanitized_segment(out: &mut String, segment: &str) {
    for byte in segment.bytes() {
        out.push(if is_search_byte(byte) { char::from(byte) } else { '_' });
    }
}

/// The name a server's tool is shown under before uniqueness is settled.
pub(crate) fn base_tool_name(server_name: &str, tool_name: &str) -> String {
    let mut name = String::from("mcp_");
    if server_name.is_empty() {
        name.push_str("server");
    } else {
        write_sanitized_segment(&mut name, server_name);
    }
    name.push('_');
    if tool_name.is_empty() {
        name.push_str("tool");
    } else {
        write_sanitized_segment(&mut name, tool_name);
    }
    name
}

/// The base name capped to length, with a disambiguating number when one is
/// needed.
///
/// The number is what has to survive: it is the whole reason the candidate
/// differs from the last one, so the base is cut back far enough to leave room
/// for it rather than the other way round.
pub(crate) fn candidate_with_suffix(base: &str, suffix: Option<usize>) -> String {
    let Some(index) = suffix else {
        return base[..base.len().min(MAX_TOOL_NAME_BYTES)].to_owned();
    };
    let suffix = format!("_{index}");
    let kept = base.len().min(MAX_TOOL_NAME_BYTES.saturating_sub(suffix.len()));
    format!("{}{suffix}", &base[..kept])
}

/// The name one published tool is shown to the model under.
///
/// `by_identity` is checked before anything is claimed: a server-and-tool
/// pair asked about a second time gets back the alias it already has instead
/// of walking the suffix-collision loop again and claiming a different one.
/// Otherwise nothing else answers to it: not a builtin tool, and not a tool
/// any other server already claimed.
#[must_use]
pub fn allocate_tool_name(
    server_name: &str,
    tool_name: &str,
    reserved: &dyn ReservedToolNames,
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
) -> String {
    let identity = format!("{}:{server_name}{tool_name}", server_name.len());
    if let Some(existing) = by_identity.get(&identity) {
        return existing.clone();
    }
    let base = base_tool_name(server_name, tool_name);
    let mut suffix = None;
    let candidate = loop {
        let candidate = candidate_with_suffix(&base, suffix);
        if !reserved.is_reserved(&candidate) && !claimed.contains(&candidate) {
            break candidate;
        }
        suffix = Some(suffix.map_or(2, |index: usize| index + 1));
    };
    claimed.insert(candidate.clone());
    by_identity.insert(identity, candidate.clone());
    candidate
}

/// Adds one tag, if there is room for it and it is not already there.
fn append_tag(tags: &mut Vec<String>, raw: &str) {
    if raw.is_empty() || tags.len() >= MAX_MCP_TOOL_TAGS {
        return;
    }
    let normalized = raw.to_ascii_lowercase();
    if !tags.contains(&normalized) {
        tags.push(normalized);
    }
}

/// The tags one published tool is findable under.
#[must_use]
pub fn tool_tags(server_name: &str, tool_name: &str) -> Vec<String> {
    let mut tags = Vec::new();
    append_tag(&mut tags, "mcp");
    for token in search_tokens(server_name) {
        append_tag(&mut tags, &token);
    }
    for token in search_tokens(tool_name) {
        append_tag(&mut tags, &token);
    }
    tags
}

/// The text a search over tools matches against.
#[must_use]
pub fn search_text(
    server_name: &str,
    tool_name: &str,
    description: &str,
    input_schema_json: &str,
    tags: &[String],
) -> String {
    let mut text = format!("{server_name} {tool_name} {description} {input_schema_json}");
    for tag in tags {
        text.push(' ');
        text.push_str(tag);
    }
    text.to_ascii_lowercase()
}

/// Whether one tool answers a search.
///
/// Every token in the query has to be found, in the tool's own searchable text
/// or in what its server said about itself. A query with no tokens in it at all
/// matches nothing unless it is empty, because a query of punctuation is a
/// query somebody meant something by.
#[must_use]
pub fn tool_matches_query(tool: &McpTool, server_instructions: &str, query: &str) -> bool {
    let tokens = search_tokens(query);
    if tokens.is_empty() {
        return query.is_empty();
    }
    tokens
        .iter()
        .all(|token| contains_ignore_case(&tool.search_text, token) || contains_ignore_case(server_instructions, token))
}

/// What one server's published tools are built against.
#[derive(Clone, Copy)]
pub struct ToolPublication<'call> {
    /// The server that published them.
    pub server_name: &'call str,
    /// What that server said about itself, which a search also matches on.
    pub server_instructions: Option<&'call str>,
    /// How the runtime talks to it.
    pub transport: McpTransport,
    /// Which protocol revision the tools arrived under.
    pub protocol: StdioProtocol,
    /// The names something other than a server already answers to.
    pub reserved: &'call dyn ReservedToolNames,
    /// Where an excluded tool is reported.
    pub tracer: &'call Tracer,
}

impl std::fmt::Debug for ToolPublication<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolPublication")
            .field("server_name", &self.server_name)
            .field("transport", &self.transport)
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

impl ToolPublication<'_> {
    /// Whether a tool's input schema has to survive header projection.
    ///
    /// Only the modern HTTP transport projects headers out of arguments, so
    /// only there is a schema that cannot be projected a reason to leave the
    /// tool out. Anywhere else the annotations are inert and the tool is fine.
    const fn projects_headers(&self) -> bool {
        matches!(self.transport, McpTransport::Http) && matches!(self.protocol, StdioProtocol::Modern)
    }
}

/// Builds the catalog one server's published tools become.
///
/// The names this claims are added to `claimed`, so the next server's catalog
/// is built against them.
///
/// A tool whose input schema cannot be projected into headers where headers
/// are projected is left out rather than published: it would be a tool the
/// model could be asked to call and nothing could carry out.
#[must_use]
pub fn build_protocol_tools(
    publication: &ToolPublication<'_>,
    protocol_tools: &[tools::Tool],
    claimed: &mut HashSet<String>,
    by_identity: &mut HashMap<String, String>,
) -> ToolCatalogSnapshot {
    let mut catalog = ToolCatalogSnapshot::default();
    for protocol_tool in protocol_tools {
        if publication.projects_headers()
            && let Err(error) = validate_tool_input_schema_headers(&protocol_tool.input_schema_json)
        {
            trace_log!(
                publication.tracer,
                TRACE_SCOPE,
                "excluded modern HTTP tool server={} tool={} reason={}",
                publication.server_name,
                protocol_tool.name,
                error
            );
            continue;
        }

        let description = if protocol_tool.description.is_empty() {
            UNDESCRIBED
        } else {
            &protocol_tool.description
        };
        let prefixed_name = allocate_tool_name(
            publication.server_name,
            &protocol_tool.name,
            publication.reserved,
            claimed,
            by_identity,
        );
        let tags = tool_tags(publication.server_name, &protocol_tool.name);
        let search_text = search_text(
            publication.server_name,
            &protocol_tool.name,
            description,
            &protocol_tool.input_schema_json,
            &tags,
        );

        catalog.tools.push(McpTool {
            server_name: publication.server_name.to_owned(),
            original_name: protocol_tool.name.clone(),
            prefixed_name,
            title: protocol_tool.title.clone(),
            description: description.to_owned(),
            input_schema_json: protocol_tool.input_schema_json.clone(),
            output_schema_json: protocol_tool.output_schema_json.clone(),
            icons_json: protocol_tool.icons_json.clone(),
            annotations_json: protocol_tool.annotations_json.clone(),
            metadata_json: protocol_tool.metadata_json.clone(),
            tags,
            search_text,
            server_instructions: publication.server_instructions.map(str::to_owned),
        });
    }
    catalog
}

/// Whether a byte is one a tool name or search token may carry.
#[must_use]
pub const fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

#[cfg(test)]
mod tests;
