//! What the two MCP meta-tools are asked for, and what a selection says back.
//!
//! A missing or badly typed `limit` is not an error here, the way a missing
//! `query` is. The limit is the model's suggestion about how much to read, and
//! zero means the search decides for itself, so a search that arrives with a
//! nonsense limit still runs against the catalogue rather than being handed back
//! as a mistake. A search with no query has nothing to run at all.
//!
//! The name a selection confirms is written through the model-markup encoder
//! before it goes back, because it came from a server describing itself and the
//! sentence it lands in is markup the model reads as structure.
//!
//! Running the search and the selection is [`crate::mcp_dispatch`].

use serde_json::Value;
use trogonai_harness_contracts::ToolError;
use trogonai_harness_text::ModelScalar;

mod constants;
pub use constants::{MCP_DISPATCH_RISK, NO_MCP_RUNTIME};

/// A request to search the dynamic MCP tool catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSearchToolsInput {
    /// What to look for.
    pub query: String,
    /// How many matches to return, or zero to let the search decide.
    pub limit: usize,
}

/// A request to load one dynamic MCP tool's schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSelectToolInput {
    /// The exact name of the tool being selected.
    pub name: String,
}

/// Reads an `mcp_search_tools` call.
///
/// # Errors
///
/// Returns [`ToolError::InvalidArguments`] when the arguments are not an object
/// or carry no string `query`.
pub fn decode_search(arguments: &Value) -> Result<McpSearchToolsInput, ToolError> {
    let Some(object) = arguments.as_object() else {
        return Err(ToolError::InvalidArguments(
            "Invalid mcp_search_tools arguments.".to_owned(),
        ));
    };

    let Some(query) = object.get("query").and_then(Value::as_str) else {
        return Err(ToolError::InvalidArguments(
            "mcp_search_tools requires a string query.".to_owned(),
        ));
    };

    let limit = object.get("limit").and_then(Value::as_i64).unwrap_or(0).max(0);

    Ok(McpSearchToolsInput {
        query: query.to_owned(),
        limit: usize::try_from(limit).unwrap_or(usize::MAX),
    })
}

/// Reads an `mcp_select_tool` call.
///
/// # Errors
///
/// Returns [`ToolError::InvalidArguments`] when the arguments are not an object
/// or carry no string `name`.
pub fn decode_select(arguments: &Value) -> Result<McpSelectToolInput, ToolError> {
    let Some(object) = arguments.as_object() else {
        return Err(ToolError::InvalidArguments(
            "Invalid mcp_select_tool arguments.".to_owned(),
        ));
    };

    let Some(name) = object.get("name").and_then(Value::as_str) else {
        return Err(ToolError::InvalidArguments(
            "mcp_select_tool requires an exact dynamic tool name.".to_owned(),
        ));
    };

    Ok(McpSelectToolInput { name: name.to_owned() })
}

/// What the model is told once a dynamic tool has been selected.
#[must_use]
pub fn selected_tool_message(name: &str) -> String {
    let encoded = ModelScalar::encode(name);
    let encoded = encoded.as_str();
    format!(
        "Selected dynamic MCP tool `{encoded}`. Its executable schema will be available on the next model step; call `{encoded}` with arguments matching the selected schema."
    )
}

/// What the model is told when the name it selected is not one it may have,
/// with the closest names it may select instead, when there are any.
///
/// Models often drop the `mcp_<server>_` prefix, and a bare refusal leaves them
/// nothing to correct it with.
#[must_use]
pub fn unselectable_tool_message(name: &str, closest: &[String]) -> String {
    let refusal = format!("Dynamic MCP tool not found or not allowed: {name}");
    if closest.is_empty() {
        return refusal;
    }
    let names: Vec<String> = closest
        .iter()
        .map(|candidate| format!("`{}`", ModelScalar::encode(candidate).as_str()))
        .collect();
    format!(
        "{refusal}. Closest tools you may select: {}. Call mcp_select_tool with one of these exact names.",
        names.join(", ")
    )
}

#[cfg(test)]
mod tests;
