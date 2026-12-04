//! Whether a tool definition the caller already holds is still current.
//!
//! Copies only what is already published. Nothing is connected or refreshed
//! here: a name missing from the catalog means unavailable, not an invitation
//! to go fetch it.

use trogonai_harness_types::McpToolBinding;

use crate::access_policy::Target;
use crate::runtime::{DefinitionSnapshot, SelectedTool, ToolSchemaResult};
use crate::server_runtime::access_guard::OperationAccessGuard;
use crate::server_runtime::access_view::RevokedTools;
use crate::server_runtime::catalog_refresh::WatchedServer;
use crate::server_runtime::lookup::{Reach, lookup_tool};
use crate::server_runtime::tool_binding::binding_for_snapshot;
use crate::server_runtime::tool_queries::{QueryError, SchemaBounds, ToolQuery, render_named_schema};

/// Copies one published tool definition when the caller's binding is stale.
///
/// Returns [`DefinitionSnapshot::Current`] when `known` still matches what is
/// published, [`DefinitionSnapshot::Unavailable`] when the tool cannot be read
/// right now, and [`DefinitionSnapshot::Updated`] when a fresh schema is owed.
///
/// # Errors
///
/// [`QueryError::Access`] when authority moved on after the snapshot was built.
pub async fn snapshot_tool_definition<'reader>(
    watched: &mut [WatchedServer<'reader>],
    name: &str,
    known: McpToolBinding,
    bounds: SchemaBounds<'_>,
    query: ToolQuery<'_, 'reader>,
    runtime_generation: u64,
    retiring: bool,
) -> Result<DefinitionSnapshot, QueryError> {
    if retiring {
        return Ok(DefinitionSnapshot::Unavailable);
    }
    let Ok(mut guard) =
        OperationAccessGuard::new(query.connect.access.access, query.connect.access.runtime_generation).await
    else {
        return Ok(DefinitionSnapshot::Unavailable);
    };
    if guard.authorize(Target::Tool(name)).is_err() {
        return Ok(DefinitionSnapshot::Unavailable);
    }

    let snapshot = read_definition_snapshot(watched, name, known, bounds, query.revoked, runtime_generation)?;
    if let Err(error) = guard.refresh_and_authorize(Target::Tool(name)).await {
        if matches!(snapshot, DefinitionSnapshot::Updated(_)) {
            return Ok(DefinitionSnapshot::Unavailable);
        }
        return Err(error.into());
    }
    Ok(snapshot)
}

fn read_definition_snapshot(
    watched: &[WatchedServer<'_>],
    name: &str,
    known: McpToolBinding,
    bounds: SchemaBounds<'_>,
    revoked: &dyn RevokedTools,
    runtime_generation: u64,
) -> Result<DefinitionSnapshot, QueryError> {
    let Some(found) = lookup_tool(watched.iter().map(|entry| &entry.server), name, Reach::Listable, false) else {
        return Ok(DefinitionSnapshot::Unavailable);
    };
    if revoked.revoked(name) {
        return Ok(DefinitionSnapshot::Unavailable);
    }
    if watched.iter().any(|entry| {
        entry.server.config.name == found.server.config.name
            && entry
                .subscription
                .as_ref()
                .is_some_and(|state| state.has_invalidation())
    }) {
        return Ok(DefinitionSnapshot::Unavailable);
    }
    let current = binding_for_snapshot(runtime_generation, found.server, found.tool);
    if known.same_definition(current) {
        return Ok(DefinitionSnapshot::Current);
    }
    let Some(projection) = render_named_schema(watched, name, bounds, revoked)? else {
        return Ok(DefinitionSnapshot::Unavailable);
    };
    let ToolSchemaResult::Selected(payload) = projection else {
        return Ok(DefinitionSnapshot::Unavailable);
    };
    Ok(DefinitionSnapshot::Updated(SelectedTool {
        name: name.to_owned(),
        schema_json: payload.model_output,
        mcp_binding: Some(current),
    }))
}
