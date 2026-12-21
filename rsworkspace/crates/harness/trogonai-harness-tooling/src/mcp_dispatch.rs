//! Running the two MCP meta-tools against the catalogue behind them.
//!
//! A notice travels beside both answers rather than inside them. The search
//! reports it and still succeeds; a refused selection reports it and still
//! fails, which is why a refusal with something to say is a reported failure
//! rather than a bare one.

use trogonai_harness_contracts::{ExecutionFailure, SelectedDynamicTool, ToolError, ToolObservations, ToolOutcome};
use trogonai_harness_mcp::runtime::{Access, DynamicToolCatalog, RuntimeError, SchemaPayload, ToolSchemaResult};

/// The catalogue these two calls dispatch to, and the authority they carry.
///
/// Re-exported so a crate that ships the meta-tools can name what it hands
/// them without taking a dependency on the MCP crate they came from.
pub use trogonai_harness_mcp::runtime::{Access as CatalogAccess, DynamicToolCatalog as Catalog};
use trogonai_harness_types::ToolName;

use crate::mcp_dispatch_args::{
    McpSearchToolsInput, McpSelectToolInput, NO_MCP_RUNTIME, selected_tool_message, unselectable_tool_message,
};

mod constants;
pub use constants::{CAPABILITY_SEARCH, MCP_SEARCH_TOOLS, MCP_SELECT_TOOL, is_idle_search_tool};

/// Searches the dynamic MCP tool catalogue.
///
/// # Errors
///
/// Returns [`ToolError::Failed`] when there is no catalogue to search, and when
/// the catalogue itself failed, in which case the failure body is the shared
/// execution-failure JSON.
pub async fn run_search(
    catalog: Option<&dyn DynamicToolCatalog>,
    input: &McpSearchToolsInput,
    access: Access<'_>,
) -> Result<ToolOutcome, ToolError> {
    let Some(catalog) = catalog else {
        return Err(ToolError::Failed(NO_MCP_RUNTIME.to_owned()));
    };

    let found = catalog
        .search(&input.query, input.limit, access, None)
        .await
        .map_err(|failure| execution_failure(const { ToolName::from_static(MCP_SEARCH_TOOLS) }, &failure))?;

    let outcome = ToolOutcome::text(found.model_output);
    Ok(match found.notice {
        Some(notice) => outcome.noticing(notice),
        None => outcome,
    })
}

/// Loads one dynamic MCP tool's schema so the model may call it next step.
///
/// # Errors
///
/// Returns [`ToolError::Failed`] when there is no catalogue behind the call,
/// when the catalogue failed, and when the name is not one the caller may have.
/// A refusal that has something to say alongside it comes back as
/// [`ToolError::Reported`].
pub async fn run_select(
    catalog: Option<&dyn DynamicToolCatalog>,
    input: &McpSelectToolInput,
    access: Access<'_>,
) -> Result<ToolOutcome, ToolError> {
    let Some(catalog) = catalog else {
        return Err(ToolError::Failed(NO_MCP_RUNTIME.to_owned()));
    };

    let Ok(selected) = ToolName::new(input.name.clone()) else {
        return Err(ToolError::Failed(unselectable_tool_message(&input.name, &[])));
    };

    let answer = catalog
        .schema_for(&input.name, access, None)
        .await
        .map_err(|failure| execution_failure(const { ToolName::from_static(MCP_SELECT_TOOL) }, &failure))?;

    let Some(answer) = answer else {
        let mut nearest = catalog.nearest(&input.name, access).await;
        nearest.retain(|candidate| candidate != &input.name);
        return Err(ToolError::Failed(unselectable_tool_message(&input.name, &nearest)));
    };

    let payload = match answer {
        ToolSchemaResult::Rejected(payload) => return Err(refusal(payload)),
        ToolSchemaResult::Selected(payload) => payload,
    };

    let outcome = ToolOutcome::text(selected_tool_message(&input.name)).selecting_tool(SelectedDynamicTool {
        name: selected,
        schema_json: payload.model_output,
        binding: payload.binding,
    });
    Ok(match payload.notice {
        Some(notice) => outcome.noticing(notice),
        None => outcome,
    })
}

/// The failure body a runtime error produces, under the meta-tool that hit it.
fn execution_failure(tool: ToolName, failure: &RuntimeError) -> ToolError {
    let RuntimeError::Failed { message } = failure;
    ToolError::Failed(ExecutionFailure::from_error_name(tool, message).to_json())
}

/// The failure a refused selection produces, carrying anything it had to say.
fn refusal(payload: SchemaPayload) -> ToolError {
    match payload.notice {
        Some(notice) => ToolError::Reported {
            message: payload.model_output,
            observations: Box::new(ToolObservations {
                context_notices: vec![notice],
                ..ToolObservations::default()
            }),
        },
        None => ToolError::Failed(payload.model_output),
    }
}

#[cfg(test)]
mod tests;
