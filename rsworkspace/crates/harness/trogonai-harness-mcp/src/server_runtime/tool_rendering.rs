//! What a search over MCP tools hands back, and what it says it left out.
//!
//! Everything here is rendered from values already settled. A tool's
//! description is somebody else's text, so it is encoded for the model before
//! it is measured and cut, and the cut is reported rather than hidden: a
//! caller shown a shortened description is told how long it was, what bound
//! held it, who set that bound, and the flag that lifts it.
//!
//! Two things come out of one search. The result is JSON for the model, and
//! the notice is a line for the person, saying what the model was not shown.
//! They are rendered separately because they go to different readers, and the
//! notice is nothing at all when nothing was cut.

use crate::runtime::SelectedTool;
use trogonai_harness_text::ModelScalar;

use crate::server_runtime::bounded_scalar::bounded_encoded_scalar;
use crate::server_runtime::catalog::McpTool;

mod constants;
pub(crate) mod model_schema;
use constants::TEXT_SERIALIZE_CANNOT_FAIL;

/// A byte bound in force, and the name of whoever set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContextBound<'source> {
    /// The byte count actually enforced.
    pub effective_bytes: usize,
    /// The name of whoever set it, as it is shown.
    pub source: &'source str,
}

/// How far down a list of matches a search got before its bound stopped it.
///
/// Count, total, cursor, and observed weight are decided together: how many
/// were kept is what the observed weight was measured over, and the cursor
/// names where ranking continues when more matches exist.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SearchSelection {
    /// How many of the matches were kept.
    pub selected_count: usize,
    /// How many documents matched before paging.
    pub total_matches: usize,
    /// How many bytes the rendered results were measured at.
    pub observed_bytes: usize,
    /// Whether the bound on the whole result is what stopped the walk.
    pub limit_triggered: bool,
    /// Where ranking continues after the kept prefix, if anywhere.
    pub next_cursor: Option<String>,
}

/// One tool, as the model is shown it in a search result.
///
/// A preview includes its purpose until the full schema is admitted.
#[must_use]
pub fn tool_metadata_json(tool: &McpTool, description_limit: ContextBound<'_>) -> String {
    tool_metadata_with_schema(tool, description_limit, false)
}

fn tool_metadata_with_schema(tool: &McpTool, description_limit: ContextBound<'_>, schema_loaded: bool) -> String {
    let bounded = bounded_encoded_scalar(&tool.description, description_limit.effective_bytes);
    let mut out = String::new();
    out.push_str("{\"name\":");
    push_encoded_json_scalar(&mut out, &tool.prefixed_name);
    out.push_str(",\"server\":");
    push_encoded_json_scalar(&mut out, &tool.server_name);
    out.push_str(",\"description\":");
    push_json_string(&mut out, &bounded.text);
    if !schema_loaded {
        out.push_str(",\"purpose\":");
        push_json_string(&mut out, &bounded.text);
    }
    out.push_str(if schema_loaded {
        ",\"schema_loaded\":true"
    } else {
        ",\"schema_loaded\":false"
    });
    out.push_str(",\"usage\":[");
    for (index, tag) in tool.tags.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_encoded_json_scalar(&mut out, tag);
    }
    out.push(']');
    if !schema_loaded && bounded.observed_bytes > description_limit.effective_bytes {
        out.push_str(&format!(
            ",\"context_limit\":{{\"name\":\"mcp_description_bytes\",\"action\":\"truncated\",\"observed_bytes\":{},\"effective_bytes\":{},\"source\":",
            bounded.observed_bytes, description_limit.effective_bytes,
        ));
        push_json_string(&mut out, description_limit.source);
        out.push_str(",\"override\":\"--context-limit mcp_description_bytes=BYTES|off\"}");
    }
    out.push('}');
    out
}

/// The tools a search kept, as the model is shown them.
#[must_use]
pub fn render_search_result(
    matches: &[McpTool],
    selection: &SearchSelection,
    description_limit: ContextBound<'_>,
    result_limit: ContextBound<'_>,
) -> String {
    render_search_result_with_schemas(matches, selection, description_limit, result_limit, &[])
}

pub(super) fn render_search_result_with_schemas(
    matches: &[McpTool],
    selection: &SearchSelection,
    description_limit: ContextBound<'_>,
    result_limit: ContextBound<'_>,
    selected: &[SelectedTool],
) -> String {
    let (kept, omitted) = split_selection(matches, selection.selected_count);
    let mut out = String::from("{\"tools\":[");
    for (index, tool) in kept.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&tool_metadata_with_schema(
            tool,
            description_limit,
            selected.iter().any(|schema| schema.name == tool.prefixed_name),
        ));
    }
    out.push_str(&format!(
        "],\"count\":{},\"total_matches\":{},\"more_available\":{},\"next_cursor\":",
        selection.selected_count,
        selection.total_matches,
        selection.next_cursor.is_some()
    ));
    match &selection.next_cursor {
        Some(cursor) => push_json_string(&mut out, cursor),
        None => out.push_str("null"),
    }
    if selection.limit_triggered {
        out.push_str(&format!(
            ",\"context_limit\":{{\"name\":\"mcp_search_result_bytes\",\"action\":\"omitted\",\"omitted_count\":{},\"observed_bytes\":{},\"effective_bytes\":{},\"source\":",
            omitted.len(), selection.observed_bytes, result_limit.effective_bytes,
        ));
        push_json_string(&mut out, result_limit.source);
        out.push_str(",\"override\":\"--context-limit mcp_search_result_bytes=BYTES|off\"}");
    }
    out.push('}');
    out
}

/// What a search left out, said to the person rather than to the model.
///
/// Returns nothing when the model was shown everything it matched, at the
/// length it was written at.
#[must_use]
pub fn render_search_notice(
    matches: &[McpTool],
    selection: &SearchSelection,
    description_limit: ContextBound<'_>,
    result_limit: ContextBound<'_>,
) -> Option<String> {
    render_search_notice_with_schemas(matches, selection, description_limit, result_limit, &[])
}

pub(super) fn render_search_notice_with_schemas(
    matches: &[McpTool],
    selection: &SearchSelection,
    description_limit: ContextBound<'_>,
    result_limit: ContextBound<'_>,
    selected: &[SelectedTool],
) -> Option<String> {
    let (kept, omitted) = split_selection(matches, selection.selected_count);
    let mut out = String::new();
    for tool in kept {
        if selected.iter().any(|schema| schema.name == tool.prefixed_name) {
            continue;
        }
        let encoded = ModelScalar::encode(&tool.description).into_string();
        if encoded.len() <= description_limit.effective_bytes {
            continue;
        }
        out.push_str("[context] MCP description for \"");
        out.push_str(ModelScalar::encode(&tool.prefixed_name).as_str());
        out.push_str(&format!(
            "\" truncated: observed={} bytes effective={} bytes source={}; override with --context-limit mcp_description_bytes=BYTES|off\n",
            encoded.len(), description_limit.effective_bytes, description_limit.source,
        ));
    }
    if selection.limit_triggered {
        out.push_str(&format!("[context] MCP search omitted {} tool(s) (", omitted.len()));
        for (index, tool) in omitted.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(ModelScalar::encode(&tool.prefixed_name).as_str());
        }
        out.push_str(&format!(
            "): observed={} bytes effective={} bytes source={}; override with --context-limit mcp_search_result_bytes=BYTES|off",
            selection.observed_bytes, result_limit.effective_bytes, result_limit.source,
        ));
    }
    if out.is_empty() { None } else { Some(out) }
}

/// One tool, as the provider is told about it, with what was cut said inside it.
///
/// The description a provider is sent is the tool's own text with the server's
/// instructions appended, because a server that says something about itself is
/// saying it about every tool it publishes. When those instructions did not fit
/// whole, the marker saying so goes into the same text: a provider reading a
/// description has no other place to be told it is reading a shortened one.
///
/// The envelope is written here rather than reached for. The crate that speaks
/// to providers writes the same four fields straight into a request body, and
/// it sits above this one in the dependency graph; a schema asked for by name
/// is wanted as text, so the text is built here.
#[must_use]
pub fn tool_schema_json_with_limit_marker(
    tool: &McpTool,
    instructions: Option<&str>,
    instructions_truncated: bool,
    instruction_limit: ContextBound<'_>,
) -> String {
    let description = ModelScalar::encode(&tool.description).into_string();
    let merged = match instructions {
        None => description,
        Some(text) => {
            let encoded = ModelScalar::encode(text).into_string();
            if instructions_truncated {
                format!(
                    "{description}\n\nServer instructions: {encoded}\n<context_limit name=\"mcp_server_instructions_bytes\" action=\"truncated\" observed_bytes=\"{}\" effective_bytes=\"{}\" source=\"{}\" override=\"--context-limit mcp_server_instructions_bytes=BYTES|off\" />",
                    tool.server_instructions.as_ref().map_or(0, String::len),
                    instruction_limit.effective_bytes,
                    instruction_limit.source,
                )
            } else {
                format!("{description}\n\nServer instructions: {encoded}")
            }
        }
    };
    let mut out = String::from("{\"type\":\"function\",\"name\":");
    push_json_string(&mut out, &tool.prefixed_name);
    out.push_str(",\"description\":");
    push_json_string(&mut out, &merged);
    out.push_str(",\"inputSchema\":");
    out.push_str(&model_schema::without_restated_titles(&tool.input_schema_json));
    out.push('}');
    out
}

/// What was done to one tool's schema, said to the person.
#[must_use]
pub fn render_schema_notice(
    tool_name: &str,
    action: &str,
    observed_bytes: usize,
    limit: ContextBound<'_>,
    limit_name: &str,
) -> String {
    let mut out = String::from("[context] MCP schema \"");
    out.push_str(ModelScalar::encode(tool_name).as_str());
    out.push_str(&format!(
        "\" {action}: observed={observed_bytes} bytes effective={} bytes source={}; override with --context-limit {limit_name}=BYTES|off",
        limit.effective_bytes, limit.source,
    ));
    out
}

/// The matches a search kept, and the ones it did not.
fn split_selection(matches: &[McpTool], selected_count: usize) -> (&[McpTool], &[McpTool]) {
    matches.split_at(selected_count.min(matches.len()))
}

fn push_encoded_json_scalar(out: &mut String, value: &str) {
    push_json_string(out, ModelScalar::encode(value).as_str());
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL));
}

#[cfg(test)]
mod tests;
