//! The `/mcp` command over the host-owned MCP broker.
//!
//! The terminal guest holds no connections. The host does, behind the
//! `trogonstack:trogonai-mcp/client` import, so `/mcp` here reads what the host has
//! configured and shows it, and `/mcp resource` and `/mcp prompt` ask one
//! configured server through the same import. Adding, removing and
//! authenticating servers stay with the host; asking the guest for them
//! answers [`ProviderError::Unsupported`], which is a capability nobody wired
//! up rather than one that failed.
//!
//! The listing is written from what the broker says and nothing more. The
//! native `/mcp list` knows where a server was configured and how it is
//! reached; the broker does not say, and inventing a source or a transport to
//! fill the native layout would be a lie a person acts on.

use crate::constants::{HOST_ONLY_SUBCOMMANDS, NAME_ECHO_LIMIT, WRITE_CANNOT_FAIL};
use std::fmt::Write as _;
use std::sync::Arc;

use futures_util::FutureExt;
use trogonai_harness_host::NoFileSystem;
use trogonai_harness_mcp::command::McpCommands;
use trogonai_harness_mcp::command_provider::{Display, Outcome, Provider, ProviderError, Request, ServerCatalog};
use trogonai_harness_text::TerminalSafe;

use crate::bindings::trogonstack::trogonai_invocation::capability_discovery;
use crate::bindings::trogonstack::trogonai_invocation::types::Capability;
use crate::bindings::trogonstack::trogonai_mcp::client;

mod features;
use features::{HostFeatures, Listing};

/// One configured server as the broker reported it.
struct ServerEntry {
    server: client::ConfiguredServer,
    tools: ToolListing,
}

/// What asking one server for its tools came to.
enum ToolListing {
    /// The server offers no tools.
    NotOffered,
    /// Every tool it offers, by name.
    Names(Vec<String>),
    /// It offers tools and would not list them.
    Failed(ProviderError),
}

/// The listing and summary `/mcp` shows, read once from the host broker.
pub(crate) struct HostCatalog {
    listing: String,
    summary: String,
}

impl HostCatalog {
    /// Reads every configured server and its tools from the host broker. A
    /// server that cannot list its tools says so without hiding the others.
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
                match tool_names(&broker, &server.id).await {
                    Ok(names) => ToolListing::Names(names),
                    Err(error) => ToolListing::Failed(error),
                }
            } else {
                ToolListing::NotOffered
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
    let (subcommand, arguments) = trimmed.split_once([' ', '\t']).unwrap_or((trimmed, ""));
    match subcommand {
        "resource" | "prompt" if arguments.is_empty() => {
            let usage = if subcommand == "resource" {
                "usage: /mcp resource [list|templates|read|complete] ..."
            } else {
                "usage: /mcp prompt [list|get|complete] ..."
            };
            return Ok(Outcome::shown(Display::Line(usage.to_owned())));
        }
        "resource" | "prompt" => return browse(&format!("{subcommand} {arguments}"), request),
        _ => {}
    }
    if HOST_ONLY_SUBCOMMANDS.contains(&subcommand) {
        return Err(ProviderError::Unsupported);
    }
    Ok(Outcome::shown(Display::Line(
        "usage: /mcp [list|resource|prompt]".to_owned(),
    )))
}

/// Answers `resource` and `prompt` with the native command's own parsing and
/// wording, over the host broker. It is given no files or home, so none of the
/// commands that change a profile could act from here.
fn browse(command: &str, request: &Request<'_>) -> Result<Outcome, ProviderError> {
    let request = Request {
        home: None,
        catalog: request.catalog,
        authentication: None,
        features: Some(request.features.unwrap_or(&HostFeatures)),
    };
    McpCommands::new(Arc::new(NoFileSystem))
        .handle(command, &request)
        .now_or_never()
        .unwrap_or(Err(ProviderError::Unsupported))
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
    let mut listing = Listing::default();
    let mut names = Vec::new();
    let mut cursor = None;
    loop {
        let page = broker.list_tools(server.clone(), cursor).await.map_err(broker_error)?;
        for tool in page.tools {
            listing.count_item(tool.name.len())?;
            names.push(tool.name);
        }
        cursor = listing.turn_page(page.next_cursor)?;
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
            ToolListing::Names(names) if names.is_empty() => out.push_str("    tools=0\n"),
            ToolListing::Names(names) => {
                write!(out, "    tools={}:", names.len()).expect(WRITE_CANNOT_FAIL);
                for name in names {
                    write!(out, " {}", safe(name)).expect(WRITE_CANNOT_FAIL);
                }
                out.push('\n');
            }
            ToolListing::NotOffered => out.push_str("    tools=unavailable\n"),
            ToolListing::Failed(error) => {
                writeln!(out, "    tools=failed: {}", safe(&error.to_string())).expect(WRITE_CANNOT_FAIL);
            }
        }
        let offered = &server.capabilities;
        let features: Vec<&str> = [
            (offered.resources, "resources"),
            (offered.resource_templates, "templates"),
            (offered.prompts, "prompts"),
            (offered.completion, "completion"),
        ]
        .into_iter()
        .filter_map(|(offered, name)| offered.then_some(name))
        .collect();
        if !features.is_empty() {
            writeln!(out, "    features={}", features.join(",")).expect(WRITE_CANNOT_FAIL);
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
