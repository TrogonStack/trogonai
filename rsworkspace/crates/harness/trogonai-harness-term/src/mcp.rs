//! The `/mcp` command over the host-owned MCP broker.
//!
//! The terminal guest holds no connections. The host does, behind the
//! `trogonstack:trogonai-mcp/client` import, so `/mcp` here reads what the host has
//! configured and shows it. Adding, removing, authenticating, and browsing
//! features stay with the host; asking the guest for them answers
//! [`ProviderError::Unsupported`], which is a capability nobody wired up
//! rather than one that failed.
//!
//! The listing is written from what the broker says and nothing more. The
//! native `/mcp list` knows where a server was configured and how it is
//! reached; the broker does not say, and inventing a source or a transport to
//! fill the native layout would be a lie a person acts on.

use crate::constants::{HOST_ONLY_SUBCOMMANDS, NAME_ECHO_LIMIT, WRITE_CANNOT_FAIL};
use std::fmt::Write as _;

use trogonai_harness_mcp::command_provider::{Display, Outcome, ProviderError, Request, ServerCatalog};
use trogonai_harness_text::TerminalSafe;

use crate::bindings::trogonstack::trogonai_invocation::capability_discovery;
use crate::bindings::trogonstack::trogonai_invocation::types::Capability;
use crate::bindings::trogonstack::trogonai_mcp::client;

/// One configured server as the broker reported it, with its tool names when
/// it offers tools.
struct ServerEntry {
    server: client::ConfiguredServer,
    tools: Option<Vec<String>>,
}

/// The listing and summary `/mcp` shows, read once from the host broker.
pub(crate) struct HostCatalog {
    listing: String,
    summary: String,
}

impl HostCatalog {
    /// Reads every configured server and its tools from the host broker.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the host has not granted MCP to
    /// this guest; [`ProviderError::Failed`] when the broker refused.
    pub(crate) async fn load() -> Result<Self, ProviderError> {
        if !granted() {
            return Err(ProviderError::Unsupported);
        }
        let broker = client::open().await.map_err(broker_error)?;
        let servers = broker.configured().await.map_err(broker_error)?;
        let mut entries = Vec::with_capacity(servers.len());
        for server in servers {
            let tools = if server.capabilities.tools {
                Some(tool_names(&broker, &server.id).await?)
            } else {
                None
            };
            entries.push(ServerEntry { server, tools });
        }
        Ok(Self::from_entries(&entries))
    }

    fn from_entries(entries: &[ServerEntry]) -> Self {
        Self {
            listing: render_listing(entries),
            summary: render_summary(entries),
        }
    }
}

impl ServerCatalog for HostCatalog {
    fn list_servers_and_tools(&self) -> Result<String, ProviderError> {
        Ok(self.listing.clone())
    }

    fn summarize_servers(&self) -> Result<Option<String>, ProviderError> {
        Ok(Some(self.summary.clone()))
    }
}

/// Answers one `/mcp` invocation. `rest` is the command line after `/mcp`.
///
/// # Errors
///
/// Whatever the catalog reports, and [`ProviderError::Unsupported`] for a
/// subcommand only the host can carry out.
pub(crate) fn answer(rest: &str, request: &Request<'_>) -> Result<Outcome, ProviderError> {
    let trimmed = rest.trim_matches([' ', '\t']);
    if trimmed.is_empty() {
        let text = match request.catalog.summarize_servers()? {
            Some(summary) => summary,
            None => request.catalog.list_servers_and_tools()?,
        };
        return Ok(Outcome::shown(Display::Block(text)));
    }
    if trimmed == "list" {
        return Ok(Outcome::shown(Display::Block(
            request.catalog.list_servers_and_tools()?,
        )));
    }
    let subcommand = trimmed.split([' ', '\t']).next().unwrap_or_default();
    if HOST_ONLY_SUBCOMMANDS.contains(&subcommand) {
        return Err(ProviderError::Unsupported);
    }
    Ok(Outcome::shown(Display::Line("usage: /mcp [list]".to_owned())))
}

/// Whether `command` is `/mcp` or `/mcp <rest>`, and if so what `<rest>` is.
#[cfg(test)]
pub(crate) fn command_rest(command: &str) -> Option<&str> {
    let rest = command.strip_prefix("/mcp")?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(rest)
}

fn granted() -> bool {
    capability_discovery::catalog()
        .operations
        .into_iter()
        .any(|state| state.operation == Capability::McpClient && state.declared && state.granted && state.available)
}

async fn tool_names(broker: &client::Broker, server: &client::ServerId) -> Result<Vec<String>, ProviderError> {
    let mut names = Vec::new();
    let mut cursor = None;
    loop {
        let page = broker.list_tools(server.clone(), cursor).await.map_err(broker_error)?;
        names.extend(page.tools.into_iter().map(|tool| tool.name));
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(names);
        }
    }
}

fn render_listing(entries: &[ServerEntry]) -> String {
    if entries.is_empty() {
        return "No MCP servers configured.\n".to_owned();
    }
    let mut out = String::new();
    writeln!(out, "MCP servers ({} {}):", entries.len(), server_word(entries.len())).expect(WRITE_CANNOT_FAIL);
    for entry in entries {
        let server = &entry.server;
        writeln!(
            out,
            "  {} state={} auth={}",
            safe(&server.id.value),
            state_label(server.state),
            authentication_label(server.authentication),
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(info) = &server.info {
            writeln!(out, "    name={} version={}", safe(&info.name), safe(&info.version)).expect(WRITE_CANNOT_FAIL);
        }
        match &entry.tools {
            Some(names) if names.is_empty() => out.push_str("    tools=0\n"),
            Some(names) => {
                write!(out, "    tools={}:", names.len()).expect(WRITE_CANNOT_FAIL);
                for name in names {
                    write!(out, " {}", safe(name)).expect(WRITE_CANNOT_FAIL);
                }
                out.push('\n');
            }
            None => out.push_str("    tools=unavailable\n"),
        }
    }
    out
}

fn render_summary(entries: &[ServerEntry]) -> String {
    if entries.is_empty() {
        return "MCP: no servers configured.".to_owned();
    }
    let mut ready = 0_usize;
    let mut connecting = 0_usize;
    let mut needs_auth = 0_usize;
    let mut failed = 0_usize;
    for entry in entries {
        if matches!(
            entry.server.authentication,
            client::AuthenticationState::SignedOut | client::AuthenticationState::Expired
        ) {
            needs_auth += 1;
            continue;
        }
        match entry.server.state {
            client::ServerState::Ready => ready += 1,
            client::ServerState::Connecting => connecting += 1,
            client::ServerState::Failed => failed += 1,
            client::ServerState::Disconnected => {}
        }
    }
    format!(
        "MCP: {} {} \u{2014} {ready} ready, {connecting} connecting, {needs_auth} needs auth, {failed} failed.",
        entries.len(),
        server_word(entries.len()),
    )
}

fn safe(raw: &str) -> String {
    TerminalSafe::encode(raw.as_bytes(), NAME_ECHO_LIMIT).into_string()
}

const fn server_word(count: usize) -> &'static str {
    if count == 1 { "server" } else { "servers" }
}

const fn state_label(state: client::ServerState) -> &'static str {
    match state {
        client::ServerState::Disconnected => "disconnected",
        client::ServerState::Connecting => "connecting",
        client::ServerState::Ready => "ready",
        client::ServerState::Failed => "failed",
    }
}

const fn authentication_label(state: client::AuthenticationState) -> &'static str {
    match state {
        client::AuthenticationState::Unknown => "unknown",
        client::AuthenticationState::SignedOut => "signed-out",
        client::AuthenticationState::Ready => "ready",
        client::AuthenticationState::Expired => "expired",
        client::AuthenticationState::Failed => "failed",
    }
}

fn broker_error(error: client::BrokerError) -> ProviderError {
    match error {
        client::BrokerError::Denied => ProviderError::failed("the host denied MCP access"),
        client::BrokerError::Unavailable => ProviderError::failed("MCP is unavailable in this session"),
        client::BrokerError::Protocol(_)
        | client::BrokerError::Stale
        | client::BrokerError::Conflict
        | client::BrokerError::Overflow
        | client::BrokerError::Cancelled => ProviderError::failed(format!("MCP broker error: {error:?}")),
    }
}

#[cfg(test)]
mod tests;
