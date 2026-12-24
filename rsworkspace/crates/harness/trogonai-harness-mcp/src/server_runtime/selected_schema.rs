//! One tool's schema, projected for the model under byte limits.

use trogonai_harness_text::line_safe_prefix;

use crate::model_scalar_json::encoded_json_scalar;
use crate::runtime::{SchemaPayload, ToolSchemaResult};
use crate::server_runtime::catalog::McpTool;
use crate::server_runtime::tool_rendering::{ContextBound, render_schema_notice, tool_schema_json_with_limit_marker};

/// The bounds one schema projection is held to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits<'source> {
    /// How much of a server's instructions travels with the schema.
    pub server_instructions: ContextBound<'source>,
    /// How large the whole rendered schema may be before it is refused.
    pub selected_schema: ContextBound<'source>,
}

/// Builds the schema one tool would be shown, or the refusal that says why not.
///
/// The caller supplies the tool and whatever the server said about itself; no
/// catalog lookup or authority check happens here. Those belong to whoever
/// holds the connections and calls this once a tool has already been chosen.
#[must_use]
pub fn project(tool: &McpTool, server_instructions: Option<&str>, limits: Limits<'_>) -> ToolSchemaResult {
    let observed = server_instructions.map_or(0, str::len);
    let instructions =
        server_instructions.map(|text| line_safe_prefix(text, limits.server_instructions.effective_bytes));
    let instructions_truncated = instructions
        .zip(server_instructions)
        .is_some_and(|(kept, written)| kept.len() < written.len());
    let schema =
        tool_schema_json_with_limit_marker(tool, instructions, instructions_truncated, limits.server_instructions);
    if schema.len() > limits.selected_schema.effective_bytes {
        let observed_bytes = schema.len();
        let model_output = format!(
            "{{\"context_limit_rejection\":{{\"name\":\"mcp_selected_schema_bytes\",\"tool\":{},\"action\":\"rejected\",\"observed_bytes\":{observed_bytes},\"effective_bytes\":{},\"source\":\"{}\",\"override\":\"--context-limit mcp_selected_schema_bytes=BYTES|off\"}}}}",
            encoded_json_scalar(&tool.prefixed_name),
            limits.selected_schema.effective_bytes,
            limits.selected_schema.source,
        );
        return ToolSchemaResult::Rejected(SchemaPayload {
            model_output,
            notice: Some(render_schema_notice(
                &tool.prefixed_name,
                "rejected",
                observed_bytes,
                limits.selected_schema,
                "mcp_selected_schema_bytes",
            )),
            binding: None,
        });
    }
    let notice = instructions_truncated.then(|| {
        render_schema_notice(
            &tool.prefixed_name,
            "instructions truncated",
            observed,
            limits.server_instructions,
            "mcp_server_instructions_bytes",
        )
    });
    ToolSchemaResult::Selected(SchemaPayload {
        model_output: schema,
        notice,
        binding: None,
    })
}

#[cfg(test)]
mod tests;
