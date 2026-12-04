//! Full-only session assembly record formatting.

pub use crate::constants::{SESSION_MCP_SERVER_PREVIEW_MAX, SESSION_TOOL_NAME_PREVIEW_MAX};

/// One MCP server summarized for the session assembly record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAssemblyMcpServer {
    /// Configured server name.
    pub name: String,
    /// Connection state label.
    pub connection: String,
    /// Advertised tool count, when known.
    pub tools: Option<usize>,
}

/// Facts rendered into the session assembly full-detail record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAssemblyFacts<'a> {
    /// Provider label.
    pub provider: &'a str,
    /// Model name.
    pub model: &'a str,
    /// Effort label.
    pub effort: &'a str,
    /// System prompt size in bytes, when known.
    pub system_prompt_bytes: Option<usize>,
    /// Advertised tool names.
    pub tool_names: &'a [&'a str],
    /// Skill catalog size, when discovery has finished.
    pub skill_count: Option<usize>,
    /// Connected MCP servers.
    pub mcp_servers: &'a [SessionAssemblyMcpServer],
}

/// Pure formatter for the full-only session assembly record body.
#[must_use]
pub fn write_session_assembly_body(facts: SessionAssemblyFacts<'_>) -> String {
    let mut body = format!(
        "provider: {} · model: {} · effort: {}\n",
        facts.provider, facts.model, facts.effort
    );
    if let Some(bytes) = facts.system_prompt_bytes {
        body.push_str(&format!("system prompt: ready · {bytes} bytes\n"));
    }
    body.push_str(&format!("tools: {} advertised", facts.tool_names.len()));
    if !facts.tool_names.is_empty() {
        body.push('(');
        let shown = facts.tool_names.len().min(SESSION_TOOL_NAME_PREVIEW_MAX);
        for (index, name) in facts.tool_names.iter().take(shown).enumerate() {
            if index > 0 {
                body.push_str(", ");
            }
            body.push_str(name);
        }
        if facts.tool_names.len() > shown {
            body.push_str(&format!(", +{} more", facts.tool_names.len() - shown));
        }
        body.push(')');
    }
    body.push('\n');
    match facts.skill_count {
        Some(count) => body.push_str(&format!("skills: {count} in catalog\n")),
        None => body.push_str("skills: discovering\n"),
    }
    if facts.mcp_servers.is_empty() {
        body.push_str("mcp: none");
        return body;
    }
    body.push_str(&format!(
        "mcp: {} server{}: ",
        facts.mcp_servers.len(),
        if facts.mcp_servers.len() == 1 { "" } else { "s" }
    ));
    let shown = facts.mcp_servers.len().min(SESSION_MCP_SERVER_PREVIEW_MAX);
    for (index, server) in facts.mcp_servers.iter().take(shown).enumerate() {
        if index > 0 {
            body.push_str(", ");
        }
        body.push_str(&server.name);
        body.push_str(" (");
        body.push_str(&server.connection);
        if let Some(tools) = server.tools {
            body.push_str(&format!(", {tools} tools"));
        }
        body.push(')');
    }
    if facts.mcp_servers.len() > shown {
        body.push_str(&format!(", +{} more", facts.mcp_servers.len() - shown));
    }
    body
}

#[cfg(test)]
#[path = "session_assembly_tests.rs"]
mod tests;
