//! Asking the published tools a question: what one looks like, which ones
//! answer a search, and whether a set of arguments would be accepted.
//!
//! All three are reads, and all three are held to the same discipline. The
//! authority asking is checked before the catalogs are touched and again after
//! the answer has been built, because a grant withdrawn halfway through means
//! the answer was never theirs to have. Nothing is answered at all while
//! discovery is still running: a name missing from a half-built catalog does
//! not mean it is missing.
//!
//! Every one of them refreshes first. A catalog that has aged out is brought up
//! to date before it is read, so a question asked twice does not get an answer
//! from before and an answer from after without anything having changed in
//! between.

use std::collections::{HashMap, HashSet};

use trogonai_harness_text::{
    CapabilityDocument, CapabilityDomain, CapabilityKind, CapabilityPage, CapabilityRelevancePolicy, CapabilityRequest,
    LexicalPreparedQuery, prefix_by_bytes, retrieve_capabilities,
};

use crate::access_policy::Target;
use crate::features::tools;
use crate::runtime::{
    DirectorySearch, DirectoryServer, DirectoryTool, SearchResult, SelectedTool, ToolSchemaResult, UpfrontTools,
    ValidationResult,
};
use crate::server_runtime::access_guard::{AccessError, OperationAccessGuard};
use crate::server_runtime::access_view::RevokedTools;
use crate::server_runtime::authentication_notice::{GuidancePolicy, append_unavailable_guidance};
use crate::server_runtime::catalog::{McpTool, ServerState};
use crate::server_runtime::catalog_identity::{
    CatalogAuthWitness, CatalogChangedError, catalog_auth_witness, server_catalog_available,
    validate_catalog_auth_witness, validate_catalog_auth_witnesses,
};
use crate::server_runtime::catalog_refresh::{
    RefreshError, WatchedServer, refresh_all_tool_catalogs, refresh_tool_catalog_for_name,
};
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::connection::{ConnectionControl, catalog_operation_deadline_ms};
use crate::server_runtime::limits::{
    DEFAULT_MCP_SEARCH_LIMIT, DEFAULT_MCP_SELECTED_SCHEMA_BYTES, MAX_MCP_SEARCH_LIMIT,
    MCP_SERVER_INSTRUCTION_SEARCH_BYTES, MCP_TOOL_DESCRIPTION_SEARCH_BYTES, MCP_TOOL_SCHEMA_SEARCH_BYTES,
};
use crate::server_runtime::lookup::{Reach, lookup_tool};
use crate::server_runtime::selected_schema::{self, Limits as SchemaLimits};
use crate::server_runtime::server::McpServer;
use crate::server_runtime::tool_binding::binding_for_snapshot;
use crate::server_runtime::tool_rendering::model_schema::without_restated_titles;
use crate::server_runtime::tool_rendering::{
    ContextBound, SearchSelection, render_search_notice_with_schemas, render_search_result_with_schemas,
};
use crate::stdio::elapsed_millis;
use crate::tool_subscription::ReaderStatus;
use trogonai_harness_host::SearchDetail;
use trogonai_harness_host::trace::preview;

mod constants;
use constants::{DIRECTORY_SERVER_DESCRIPTION_BYTES, DISCOVERING_LISTING, SERVER_NOT_FOUND_LISTING};

/// Why a question about the published tools could not be answered.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// Whoever asked may not, or may no longer.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// A catalog could not be brought up to date.
    #[error(transparent)]
    Refresh(Box<RefreshError>),
    /// A server was authenticated as somebody else while the answer was being
    /// built.
    #[error(transparent)]
    Catalog(#[from] CatalogChangedError),
}

impl From<RefreshError> for QueryError {
    fn from(error: RefreshError) -> Self {
        Self::Refresh(Box::new(error))
    }
}

/// Everything a question about the published tools needs beyond the question
/// itself.
pub struct ToolQuery<'call, 'reader> {
    /// The tool names already spoken for across the runtime.
    pub claimed: &'call mut HashSet<String>,
    /// What a catalog is refreshed through.
    pub connect: ServerConnect<'call>,
    /// Who is watching the connections for change notifications.
    pub reader: &'reader dyn ReaderStatus,
    /// Which published tools policy has revoked outright.
    pub revoked: &'call dyn RevokedTools,
    /// Whether the catalogs are still being built for the first time.
    pub discovering: bool,
    /// Supported recovery actions and human notice policy for this caller.
    pub guidance: GuidancePolicy,
}

impl std::fmt::Debug for ToolQuery<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolQuery")
            .field("claimed", &self.claimed.len())
            .field("discovering", &self.discovering)
            .finish_non_exhaustive()
    }
}

/// The bounds one tool's schema is held to.
#[derive(Clone, Copy, Debug)]
pub struct SchemaBounds<'source> {
    /// How much of a server's instructions travels with the schema.
    pub instructions: ContextBound<'source>,
    /// How large the whole rendered schema may be before it is refused.
    pub schema: ContextBound<'source>,
}

/// One tool that matched a search, still tied to the server that published it.
#[derive(Clone, Copy)]
struct ToolSearchMatch<'server> {
    server: &'server McpServer,
    tool: &'server McpTool,
}

/// The bounds a search over the published tools is held to.
#[derive(Clone, Copy, Debug)]
pub struct SearchBounds<'source> {
    /// How much of one tool's description is shown.
    pub description: ContextBound<'source>,
    /// How large the whole result may be before matches are dropped from it.
    pub result: ContextBound<'source>,
}

/// What is being searched for, and how much of the answer is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SearchRequest<'request> {
    /// The words to match.
    pub text: &'request str,
    /// How many matches to show. Zero means whatever the default is.
    pub limit: usize,
}

/// A search whose query text is already normalized and may name one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreparedToolSearch<'request> {
    /// The words to match.
    pub text: &'request str,
    /// How many matches to show. Zero means whatever the default is.
    pub limit: usize,
    /// When set, only tools published by this server are considered.
    pub server: Option<&'request str>,
}

/// One tool's schema, as the model would be shown it.
///
/// Returns nothing when no reachable server publishes the name, when policy has
/// revoked it outright, or when the catalogs are still being built.
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, when the catalog holding the
/// name could not be brought up to date, or when the server publishing it was
/// authenticated as somebody else while the schema was being rendered.
pub async fn tool_schema_json_by_name<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    bounds: SchemaBounds<'_>,
    mut query: ToolQuery<'_, 'reader>,
) -> Result<Option<ToolSchemaResult>, QueryError> {
    let Some(mut guard) = admit_by_name(watched, name, &mut query).await? else {
        return Ok(None);
    };
    let result = render_named_schema(watched, name, bounds, query.revoked)?;
    guard.refresh_and_authorize(Target::Tool(name)).await?;
    Ok(result)
}

pub(crate) fn render_named_schema(
    watched: &[WatchedServer<'_>],
    name: &str,
    bounds: SchemaBounds<'_>,
    revoked: &dyn RevokedTools,
) -> Result<Option<ToolSchemaResult>, CatalogChangedError> {
    with_listed_tool(watched, name, revoked, |tool| {
        selected_schema::project(
            tool,
            tool.server_instructions.as_deref(),
            SchemaLimits {
                server_instructions: bounds.instructions,
                selected_schema: bounds.schema,
            },
        )
    })
}

/// Admits a question about the one tool called `name` and brings the catalog
/// that publishes it up to date, or answers `None` while the catalogs are
/// still being built.
async fn admit_by_name<'call, 'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    query: &mut ToolQuery<'call, 'reader>,
) -> Result<Option<OperationAccessGuard<'call>>, QueryError> {
    if query.discovering {
        return Ok(None);
    }
    let mut guard =
        OperationAccessGuard::new(query.connect.access.access, query.connect.access.runtime_generation).await?;
    guard.authorize(Target::Tool(name))?;
    let connect = with_catalog_deadline(watched, query.connect);
    refresh_tool_catalog_for_name(
        watched,
        name,
        &mut *query.claimed,
        &mut HashMap::new(),
        connect,
        query.reader,
    )
    .await?;
    guard.refresh().await?;
    guard.authorize(Target::Tool(name))?;
    if let Some(found) = lookup_tool(
        watched.iter().map(|watched| &watched.server),
        name,
        Reach::Listable,
        false,
    ) {
        guard.authorize_owned_server(found.server)?;
    }
    Ok(Some(guard))
}

/// Admits a question about every published tool and brings every catalog up
/// to date, or answers `None` while the catalogs are still being built and
/// none is published yet.
async fn admit_all<'call, 'reader>(
    watched: &mut [WatchedServer<'reader>],
    query: &mut ToolQuery<'call, 'reader>,
) -> Result<Option<OperationAccessGuard<'call>>, QueryError> {
    if query.discovering && !any_published_catalog(watched) {
        return Ok(None);
    }
    let mut guard =
        OperationAccessGuard::new(query.connect.access.access, query.connect.access.runtime_generation).await?;
    refresh_all_tool_catalogs(watched, &mut *query.claimed, query.connect, query.reader).await?;
    guard.refresh().await?;
    Ok(Some(guard))
}

/// `project` applied to the listable tool called `name`, checked against the
/// catalog it was read from, or `None` when no reachable server publishes the
/// name or policy has revoked it.
fn with_listed_tool<T>(
    watched: &[WatchedServer<'_>],
    name: &str,
    revoked: &dyn RevokedTools,
    project: impl FnOnce(&McpTool) -> T,
) -> Result<Option<T>, CatalogChangedError> {
    let Some(found) = lookup_tool(
        watched.iter().map(|watched| &watched.server),
        name,
        Reach::Listable,
        false,
    ) else {
        return Ok(None);
    };
    let witness = catalog_auth_witness(found.server);
    if revoked.revoked(&found.tool.prefixed_name) {
        return Ok(None);
    }
    let result = project(found.tool);
    validate_catalog_auth_witness(found.server, witness)?;
    Ok(Some(result))
}

/// The published tools that answer a search.
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, or when a server whose tools are
/// in the answer was authenticated as somebody else while it was being built.
pub async fn search_tools<'reader>(
    watched: &mut [WatchedServer<'reader>],
    search: SearchRequest<'_>,
    bounds: SearchBounds<'_>,
    query: ToolQuery<'_, 'reader>,
) -> Result<SearchResult, QueryError> {
    search_tools_prepared(
        watched,
        PreparedToolSearch {
            text: search.text,
            limit: search.limit,
            server: None,
        },
        bounds,
        query,
    )
    .await
}

/// The published tools that answer a prepared search.
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, or when a server whose tools are
/// in the answer was authenticated as somebody else while it was being built.
pub async fn search_tools_prepared<'reader>(
    watched: &mut [WatchedServer<'reader>],
    search: PreparedToolSearch<'_>,
    bounds: SearchBounds<'_>,
    mut query: ToolQuery<'_, 'reader>,
) -> Result<SearchResult, QueryError> {
    let Some(mut guard) = admit_all(watched, &mut query).await? else {
        return Ok(SearchResult {
            model_output: DISCOVERING_LISTING.to_owned(),
            notice: None,
            selected_tools: Vec::new(),
        });
    };

    let mut result = collect_search(
        watched,
        search,
        bounds,
        query.revoked,
        &guard,
        query.connect.access.runtime_generation,
    )?;
    append_unavailable_guidance(
        &mut result,
        watched.iter().map(|watched| &watched.server),
        &guard,
        search.server,
        query.guidance,
        bounds.result.effective_bytes,
    );
    guard.refresh().await?;
    Ok(result)
}

fn search_schema_bounds<'source>(bounds: SearchBounds<'source>) -> SchemaBounds<'source> {
    SchemaBounds {
        instructions: ContextBound {
            effective_bytes: MCP_SERVER_INSTRUCTION_SEARCH_BYTES,
            source: bounds.description.source,
        },
        schema: ContextBound {
            effective_bytes: DEFAULT_MCP_SELECTED_SCHEMA_BYTES,
            source: bounds.result.source,
        },
    }
}

fn append_search_notice(notice: &mut Option<String>, message: String) {
    let combined = match notice.take() {
        Some(current) => format!("{current}\n{message}"),
        None => message,
    };
    *notice = Some(combined);
}

fn select_search_schemas(
    runtime_generation: u64,
    matches: &[ToolSearchMatch<'_>],
    schema_bounds: SchemaBounds<'_>,
    notice: &mut Option<String>,
) -> Vec<SelectedTool> {
    let mut selected = Vec::new();
    let mut remaining = schema_bounds.schema.effective_bytes;
    for matched in matches {
        let projection = selected_schema::project(
            matched.tool,
            matched.server.connection.instructions.as_deref(),
            SchemaLimits {
                server_instructions: schema_bounds.instructions,
                selected_schema: schema_bounds.schema,
            },
        );
        let payload = match projection {
            ToolSchemaResult::Selected(payload) => payload,
            ToolSchemaResult::Rejected(payload) => {
                if let Some(message) = payload.notice {
                    append_search_notice(notice, message);
                }
                continue;
            }
        };
        if let Some(message) = payload.notice.clone() {
            append_search_notice(notice, message);
        }
        if payload.model_output.len() > remaining {
            append_search_notice(
                notice,
                "[context] Additional MCP schemas exceed the search loading budget; narrow the search or select a tool explicitly.".to_owned(),
            );
            break;
        }
        remaining = remaining.saturating_sub(payload.model_output.len());
        selected.push(SelectedTool {
            name: matched.tool.prefixed_name.clone(),
            schema_json: payload.model_output,
            mcp_binding: Some(binding_for_snapshot(runtime_generation, matched.server, matched.tool)),
        });
    }
    selected
}

fn any_published_catalog(watched: &[WatchedServer<'_>]) -> bool {
    watched.iter().any(|entry| {
        entry.server.is_published()
            && entry.server.state == ServerState::Ready
            && server_catalog_available(&entry.server)
    })
}

fn collect_search(
    watched: &[WatchedServer<'_>],
    search: PreparedToolSearch<'_>,
    bounds: SearchBounds<'_>,
    revoked: &dyn RevokedTools,
    guard: &OperationAccessGuard<'_>,
    runtime_generation: u64,
) -> Result<SearchResult, CatalogChangedError> {
    let Some((page, matches)) = ranked_matches(watched, search, revoked, guard) else {
        return Ok(SearchResult {
            model_output: SERVER_NOT_FOUND_LISTING.to_owned(),
            notice: None,
            selected_tools: Vec::new(),
        });
    };
    let witnesses = match_witnesses(&matches);

    let matched_tools: Vec<McpTool> = matches.iter().map(|matched| matched.tool.clone()).collect();
    let schema_bounds = search_schema_bounds(bounds);
    let total_matches = page.total_matches;
    let mut selected_count = matched_tools.len();
    let mut observed_bytes = 0;
    loop {
        // The retained count never exceeds the page, so the cursor is always
        // there; were it not, the result would just offer no continuation.
        let next_cursor = page.cursor_after(selected_count).ok().flatten();
        let selection = SearchSelection {
            selected_count,
            total_matches,
            observed_bytes,
            limit_triggered: selected_count < matched_tools.len(),
            next_cursor,
        };
        let mut schema_notice = None;
        let selected = select_search_schemas(
            runtime_generation,
            &matches[..selected_count],
            schema_bounds,
            &mut schema_notice,
        );
        let model_output =
            render_search_result_with_schemas(&matched_tools, &selection, bounds.description, bounds.result, &selected);
        if observed_bytes == 0 {
            observed_bytes = model_output.len();
        }
        if model_output.len() <= bounds.result.effective_bytes || selected_count == 0 {
            let selection = SearchSelection {
                observed_bytes,
                ..selection
            };
            let mut notice = render_search_notice_with_schemas(
                &matched_tools,
                &selection,
                bounds.description,
                bounds.result,
                &selected,
            );
            if let Some(message) = schema_notice {
                append_search_notice(&mut notice, message);
            }
            validate_catalog_auth_witnesses(&witnesses)?;
            return Ok(SearchResult {
                model_output,
                notice,
                selected_tools: selected,
            });
        }
        selected_count -= 1;
    }
}

/// The published tools a search matches, best first, with the page they were
/// ranked on.
///
/// Only tools on ready, published servers that the guard allows and policy has
/// not revoked are candidates. `None` when the search names a server that is
/// not configured.
fn ranked_matches<'server>(
    watched: &'server [WatchedServer<'_>],
    search: PreparedToolSearch<'_>,
    revoked: &dyn RevokedTools,
    guard: &OperationAccessGuard<'_>,
) -> Option<(CapabilityPage, Vec<ToolSearchMatch<'server>>)> {
    let capped_limit = if search.limit == 0 {
        DEFAULT_MCP_SEARCH_LIMIT
    } else {
        search.limit
    }
    .min(MAX_MCP_SEARCH_LIMIT);
    let mut server_configured = search.server.is_none();
    for server in watched.iter().map(|watched| &watched.server) {
        if let Some(name) = search.server
            && server.config.name == name
        {
            server_configured = true;
        }
    }
    if !server_configured {
        return None;
    }

    let mut candidates: Vec<ToolSearchMatch<'_>> = Vec::new();
    let mut documents: Vec<CapabilityDocument> = Vec::new();
    for server in watched.iter().map(|watched| &watched.server) {
        if let Some(name) = search.server
            && server.config.name != name
        {
            continue;
        }
        if !reachable_server(server, guard) {
            continue;
        }
        let searchable_instructions = server
            .connection
            .instructions
            .as_deref()
            .map_or("", |text| prefix_by_bytes(text, MCP_SERVER_INSTRUCTION_SEARCH_BYTES));
        for tool in &server.connection.tool_catalog.tools {
            if !listable_tool(tool, guard, revoked) {
                continue;
            }
            let searchable_description = prefix_by_bytes(&tool.description, MCP_TOOL_DESCRIPTION_SEARCH_BYTES);
            let searchable_schema = prefix_by_bytes(&tool.input_schema_json, MCP_TOOL_SCHEMA_SEARCH_BYTES);
            let title = tool.title.as_deref().unwrap_or("");
            let tag_refs: Vec<&str> = tool.tags.iter().map(String::as_str).collect();
            documents.push(CapabilityDocument::new(
                [&tool.original_name, &tool.prefixed_name],
                &tool.prefixed_name,
                [&server.config.name, &tool.original_name, &tool.prefixed_name, title],
                &tag_refs,
                [searchable_description, searchable_schema, searchable_instructions],
            ));
            candidates.push(ToolSearchMatch { server, tool });
        }
    }

    let prepared = match LexicalPreparedQuery::prepare(search.text) {
        Ok(prepared) => prepared,
        Err(_) => LexicalPreparedQuery::prepare("").ok()?,
    };
    let request = CapabilityRequest {
        query: &prepared,
        kind: CapabilityKind::Mcp,
        server: search.server,
        limit: capped_limit,
        cursor: None,
        relevance_policy: CapabilityRelevancePolicy::Compatible,
    };
    // A search without a cursor has nothing to continue from that could fail.
    let page = retrieve_capabilities(&request, CapabilityDomain::Mcp, &documents).ok()?;
    let matches: Vec<ToolSearchMatch<'_>> = page
        .matches
        .iter()
        .map(|matched| candidates[matched.document_index])
        .collect();
    Some((page, matches))
}

/// Whether `server`'s tools may be listed to this caller at all.
fn reachable_server(server: &McpServer, guard: &OperationAccessGuard<'_>) -> bool {
    server.is_published()
        && server.state == ServerState::Ready
        && server_catalog_available(server)
        && guard.allows(Target::ToolServer(&server.config.name))
        && guard.authorize_owned_server(server).is_ok()
}

/// Whether `tool` may be listed to this caller: the guard allows it and policy
/// has not revoked it.
fn listable_tool(tool: &McpTool, guard: &OperationAccessGuard<'_>, revoked: &dyn RevokedTools) -> bool {
    guard.allows(Target::Tool(&tool.prefixed_name)) && !revoked.revoked(&tool.prefixed_name)
}

/// One witness per server the matches came from, to check the answer against
/// once it is built.
fn match_witnesses<'server>(matches: &[ToolSearchMatch<'server>]) -> Vec<CatalogAuthWitness<'server>> {
    let mut witnesses = Vec::new();
    for matched in matches {
        if let Some(generation) = catalog_auth_witness(matched.server)
            && !witnesses
                .iter()
                .any(|witness: &CatalogAuthWitness<'_>| std::ptr::eq(witness.server, matched.server))
        {
            witnesses.push(CatalogAuthWitness {
                server: matched.server,
                generation,
            });
        }
    }
    witnesses
}

/// A tool as a program sees it, saying as much as `detail` asks for.
fn directory_tool(tool: &McpTool, detail: SearchDetail) -> DirectoryTool {
    DirectoryTool {
        name: tool.prefixed_name.clone(),
        server: tool.server_name.clone(),
        description: tool.description.clone(),
        input_schema_json: (detail == SearchDetail::Schema)
            .then(|| without_restated_titles(&tool.input_schema_json).into_owned()),
    }
}

/// The servers whose tools a program may reach, as data.
///
/// Nothing is rendered for the model and nothing is selected for
/// advertisement; see [`crate::runtime::DynamicToolDirectory`].
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, or when a catalog could not be
/// brought up to date.
pub async fn directory_servers<'reader>(
    watched: &mut [WatchedServer<'reader>],
    mut query: ToolQuery<'_, 'reader>,
) -> Result<Vec<DirectoryServer>, QueryError> {
    let Some(mut guard) = admit_all(watched, &mut query).await? else {
        return Ok(Vec::new());
    };
    let servers = watched
        .iter()
        .map(|watched| &watched.server)
        .filter(|server| reachable_server(server, &guard))
        .map(|server| DirectoryServer {
            server: server.config.name.clone(),
            description: server
                .connection
                .instructions
                .as_deref()
                .map(|text| preview(text, DIRECTORY_SERVER_DESCRIPTION_BYTES))
                .filter(|line| !line.is_empty())
                .map(str::to_owned),
            tools: server
                .connection
                .tool_catalog
                .tools
                .iter()
                .filter(|tool| listable_tool(tool, &guard, query.revoked))
                .count(),
        })
        .collect();
    guard.refresh().await?;
    Ok(servers)
}

/// The tools a turn should offer from its first request, selected, in catalog order, and
/// whether they are every tool search could find.
///
/// Each reachable server is taken whole or not at all: every tool it lists when their
/// rendered schemas fit in what is left of `budget` bytes, none otherwise, so a model never
/// sees half a server and wonders where the rest went. A server left out stays behind search.
///
/// A tool list that is fixed from the first request keeps the provider's prompt cache: each
/// tool search that adds to the list mid-turn changes the start of every later request, and
/// with it everything the cache had.
///
/// The schemas are rendered and bound as a search's picks are, from the one catalog read this
/// query makes, so offering a server's tools costs one refresh rather than one per tool.
///
/// The answer is complete only when no server was left out: one over budget, one whose schema
/// would not render, and one not reachable yet (connecting, failed, or held back) could all
/// still be found by search, so any of them keeps search on offer.
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, or when a catalog could not be
/// brought up to date.
pub async fn upfront_tools<'reader>(
    watched: &mut [WatchedServer<'reader>],
    budget: usize,
    bounds: SchemaBounds<'_>,
    mut query: ToolQuery<'_, 'reader>,
) -> Result<UpfrontTools, QueryError> {
    if watched.is_empty() || budget == 0 {
        return Ok(UpfrontTools {
            tools: Vec::new(),
            complete: watched.is_empty(),
        });
    }
    let Some(mut guard) = admit_all(watched, &mut query).await? else {
        return Ok(UpfrontTools::default());
    };
    let runtime_generation = query.connect.access.runtime_generation;
    let mut left = budget;
    let mut offered = UpfrontTools {
        tools: Vec::new(),
        complete: true,
    };
    for server in watched.iter().map(|watched| &watched.server) {
        if !reachable_server(server, &guard) {
            offered.complete = false;
            continue;
        }
        let mut tools = Vec::new();
        let mut bytes = 0;
        let mut fits = true;
        for tool in &server.connection.tool_catalog.tools {
            if !listable_tool(tool, &guard, query.revoked) {
                continue;
            }
            let projection = selected_schema::project(
                tool,
                server.connection.instructions.as_deref(),
                SchemaLimits {
                    server_instructions: bounds.instructions,
                    selected_schema: bounds.schema,
                },
            );
            let ToolSchemaResult::Selected(payload) = projection else {
                fits = false;
                break;
            };
            bytes += payload.model_output.len();
            if bytes > left {
                fits = false;
                break;
            }
            tools.push(SelectedTool {
                name: tool.prefixed_name.clone(),
                schema_json: payload.model_output,
                mcp_binding: Some(binding_for_snapshot(runtime_generation, server, tool)),
            });
        }
        if !fits {
            offered.complete = false;
            continue;
        }
        left -= bytes;
        offered.tools.append(&mut tools);
    }
    guard.refresh().await?;
    Ok(offered)
}

/// The published tools that answer a program's search, as data, best first.
///
/// Ranked exactly as [`search_tools`] ranks them, but nothing is rendered for
/// the model and nothing is selected for advertisement. A search naming a
/// server that is not configured finds nothing.
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, or when a server whose tools are
/// in the answer was authenticated as somebody else while it was being built.
pub async fn directory_search<'reader>(
    watched: &mut [WatchedServer<'reader>],
    search: DirectorySearch<'_>,
    mut query: ToolQuery<'_, 'reader>,
) -> Result<Vec<DirectoryTool>, QueryError> {
    let Some(mut guard) = admit_all(watched, &mut query).await? else {
        return Ok(Vec::new());
    };
    let prepared = PreparedToolSearch {
        text: search.text,
        limit: search.limit,
        server: search.server,
    };
    let tools = match ranked_matches(watched, prepared, query.revoked, &guard) {
        Some((_, matches)) => {
            let tools = matches
                .iter()
                .map(|matched| directory_tool(matched.tool, search.detail))
                .collect();
            validate_catalog_auth_witnesses(&match_witnesses(&matches))?;
            tools
        }
        None => Vec::new(),
    };
    guard.refresh().await?;
    Ok(tools)
}

/// The tool called `name` with its input schema, as data.
///
/// Nothing is selected for advertisement. Answers nothing when no reachable
/// server publishes the name, when policy has revoked it, or when the catalogs
/// are still being built.
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, when the catalog holding the
/// name could not be brought up to date, or when the server publishing it was
/// authenticated as somebody else while it was being read.
pub async fn directory_describe<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    mut query: ToolQuery<'_, 'reader>,
) -> Result<Option<DirectoryTool>, QueryError> {
    let Some(mut guard) = admit_by_name(watched, name, &mut query).await? else {
        return Ok(None);
    };
    let tool = with_listed_tool(watched, name, query.revoked, |tool| {
        directory_tool(tool, SearchDetail::Schema)
    })?;
    guard.refresh_and_authorize(Target::Tool(name)).await?;
    Ok(tool)
}

/// Whether a set of arguments would be accepted by the tool they name.
///
/// # Errors
///
/// [`QueryError`] when the caller may not ask, or when the catalog holding the
/// name could not be brought up to date.
pub async fn validate_tool_arguments_by_name<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    arguments_json: &str,
    mut query: ToolQuery<'_, 'reader>,
) -> Result<ValidationResult, QueryError> {
    let Some(mut guard) = admit_by_name(watched, name, &mut query).await? else {
        return Ok(ValidationResult::NotAvailable);
    };
    let result = judge_arguments(watched, name, arguments_json, query.connect.limits);
    guard.refresh_and_authorize(Target::Tool(name)).await?;
    Ok(result)
}

fn judge_arguments(
    watched: &[WatchedServer<'_>],
    name: &str,
    arguments_json: &str,
    limits: &tools::Limits,
) -> ValidationResult {
    let Some(_found) = lookup_tool(
        watched.iter().map(|watched| &watched.server),
        name,
        Reach::Callable,
        false,
    ) else {
        return ValidationResult::NotAvailable;
    };
    match tools::validate_arguments(arguments_json, limits) {
        Err(error) => ValidationResult::Invalid(format!("Invalid arguments for MCP tool {name}: {error}")),
        Ok(()) => ValidationResult::Valid,
    }
}

/// The same connection, given the time a question that reaches every server is
/// allowed to take.
fn with_catalog_deadline<'call>(watched: &[WatchedServer<'_>], connect: ServerConnect<'call>) -> ServerConnect<'call> {
    let started_ms = elapsed_millis(connect.seams.clock);
    let deadline_ms = catalog_operation_deadline_ms(watched.iter().map(|watched| &watched.server), started_ms);
    ServerConnect {
        control: ConnectionControl {
            deadline_ms: Some(deadline_ms),
            ..connect.control
        },
        ..connect
    }
}

#[cfg(test)]
mod tests;
