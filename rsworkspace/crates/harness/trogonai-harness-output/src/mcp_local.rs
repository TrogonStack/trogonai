//! What the runtime knows about locally configured MCP servers before anything connects.

mod constants;
use constants::{TERMINAL_SAFE_NO_CEILING, WRITE_CANNOT_FAIL};

use serde::Serialize;
use std::fmt::Write as _;
use trogonai_harness_mcp::contract::WorkspaceAdmission;
use trogonai_harness_mcp::health::{ConfigurationIssue, ConfiguredServerSnapshot};
use trogonai_harness_text::TerminalSafe;

/// Every configured server and every parse problem, without live connection state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpLocalSnapshot<'a> {
    /// One entry per configured server.
    pub servers: &'a [ConfiguredServerSnapshot],
    /// Problems found while reading project configuration.
    pub configuration_issues: &'a [ConfigurationIssue],
    /// What went wrong while reading configuration, when the listing is partial.
    pub inspection_error: Option<&'a str>,
}

impl<'a> McpLocalSnapshot<'a> {
    /// The lines a status or doctor command appends after its own prefix.
    pub fn write_text(&self, out: &mut String, prefix: &str) {
        writeln!(out, "[{prefix}] mcp_connection_check=not_checked").expect(WRITE_CANNOT_FAIL);
        writeln!(
            out,
            "[{prefix}] mcp_servers={} mcp_configuration_issues={}",
            self.servers.len(),
            self.configuration_issues.len()
        )
        .expect(WRITE_CANNOT_FAIL);

        for server in self.servers {
            write!(out, "[{prefix}] mcp_server=").expect(WRITE_CANNOT_FAIL);
            write_terminal_safe(out, &server.configured_name);
            let admission = server
                .workspace_admission
                .map(WorkspaceAdmission::label)
                .unwrap_or("not_applicable");
            writeln!(
                out,
                " source={} scope={} admission={} transport={} connection=not_checked authentication=not_checked",
                server.source.label(),
                server.scope.label(),
                admission,
                server.transport.label(),
            )
            .expect(WRITE_CANNOT_FAIL);
        }

        for issue in self.configuration_issues {
            write!(out, "[{prefix}] mcp_configuration_issue=").expect(WRITE_CANNOT_FAIL);
            write_terminal_safe(out, &issue.message);
            out.push('\n');
        }

        if let Some(error_name) = self.inspection_error {
            writeln!(out, "[{prefix}] mcp_inspection_error={error_name}").expect(WRITE_CANNOT_FAIL);
        }
    }

    /// The document fragment a `--json` caller reads under `"mcp"`.
    pub fn write_json(&self, out: &mut String) {
        let document = McpLocalDocument {
            connection_check: "not_checked",
            servers: self
                .servers
                .iter()
                .map(|server| McpServerDocument {
                    name: &server.configured_name,
                    source: server.source.label(),
                    scope: server.scope.label(),
                    admission: server.workspace_admission.map(WorkspaceAdmission::label),
                    required: server.required,
                    transport: server.transport.label(),
                    connection: "not_checked",
                    authentication: "not_checked",
                })
                .collect(),
            configuration_issues: self
                .configuration_issues
                .iter()
                .map(|issue| issue.message.as_str())
                .collect(),
            inspection_error: self.inspection_error,
        };
        out.push_str(&serde_json::to_string(&document).expect("a local MCP document is always serializable"));
    }
}

fn write_terminal_safe(out: &mut String, raw: &str) {
    out.push_str(&TerminalSafe::encode(raw.as_bytes(), TERMINAL_SAFE_NO_CEILING).into_string());
}

#[derive(Debug, Serialize)]
struct McpLocalDocument<'a> {
    connection_check: &'static str,
    servers: Vec<McpServerDocument<'a>>,
    configuration_issues: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inspection_error: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct McpServerDocument<'a> {
    name: &'a str,
    source: &'static str,
    scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    admission: Option<&'static str>,
    required: bool,
    transport: &'static str,
    connection: &'static str,
    authentication: &'static str,
}

#[cfg(test)]
mod tests;
