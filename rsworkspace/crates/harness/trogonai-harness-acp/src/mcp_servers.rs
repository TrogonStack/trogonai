//! The MCP servers an editor names when it opens a session.
//!
//! An ACP client sends its whole server list with the request that starts or
//! resumes a session, and that list is authoritative: it replaces whatever was
//! configured before, and an omitted list means none rather than unchanged.
//! Every server on it is required, so a session whose servers will not start
//! is refused rather than opened without them.

use std::collections::HashSet;
use std::path::Path;

use trogonai_harness_mcp::contract::{ConfigScope, ConfigSource, EnvVar, HttpHeader, McpTransport, ServerConfig};
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::endpoint::{validate_endpoint, validate_static_headers};
use trogonai_harness_mcp::server_runtime::catalog::ServerState;
use trogonai_harness_mcp::server_runtime::discovery_pass::DiscoveryRun;
use trogonai_harness_mcp::server_runtime::roster::add_server;
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;
use trogonai_harness_mcp::tool_subscription::SubscriptionState;

use crate::wire::ProtocolVersion;

/// Why a client's MCP server list could not be read.
///
/// The message on each of these is what the client is told, so it names the
/// field at fault rather than describing the parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// The request carried no params at all.
    #[error("Missing params")]
    MissingParams,
    /// The params were not a JSON object.
    #[error("Invalid params")]
    InvalidParams,
    /// `mcpServers` was present but was not an array.
    #[error("mcpServers must be an array")]
    InvalidMcpServers,
    /// An entry of the array was not an object.
    #[error("Each mcpServers entry must be an object")]
    InvalidMcpServer,
    /// An entry did not say what the server is called.
    #[error("Each MCP server requires name")]
    MissingServerName,
    /// The name was not a non-empty string.
    #[error("MCP server name must be a non-empty string")]
    InvalidServerName,
    /// More than one entry used the same exact server name.
    #[error("Duplicate MCP server name: {0}")]
    DuplicateServerName(String),
    /// A stdio entry did not say what to run.
    #[error("Each stdio MCP server requires command")]
    MissingCommand,
    /// The command was not a non-empty string.
    #[error("MCP server command must be a non-empty string")]
    InvalidCommand,
    /// The command was a bare name rather than a path.
    #[error("MCP server command must be an absolute executable path")]
    CommandNotAbsolute,
    /// A stdio entry did not say what arguments to pass.
    #[error("Each stdio MCP server requires args")]
    MissingArgs,
    /// The arguments were not an array of strings.
    #[error("MCP server args must be an array of strings")]
    InvalidArgs,
    /// A stdio entry did not say what environment to pass.
    #[error("Each stdio MCP server requires env")]
    MissingEnv,
    /// The environment was not name/value string entries.
    #[error("MCP server env must be an array of name/value string entries")]
    InvalidEnv,
    /// A remote entry did not say where to reach the server.
    #[error("Each HTTP MCP server requires url")]
    MissingUrl,
    /// The endpoint was not one the runtime will talk to.
    #[error("MCP server url must be a valid HTTPS or explicit loopback HTTP endpoint")]
    InvalidUrl,
    /// A remote entry did not say what headers to send.
    #[error("Each HTTP MCP server requires headers")]
    MissingHeaders,
    /// The headers were malformed, duplicated, or reserved.
    #[error("MCP server headers must be valid unique name/value string entries")]
    InvalidHeaders,
    /// The `type` field named a transport the runtime does not speak.
    #[error("Unsupported MCP server transport")]
    InvalidTransport,
    /// A version 2 entry did not say which transport it uses. Version 1
    /// reads an entry without one as stdio; version 2 requires the tag.
    #[error("Each MCP server requires type")]
    MissingTransport,
}

/// A runtime that started, and what its servers are publishing to.
///
/// The subscriptions are handed back rather than kept on the runtime because
/// each is tied to the connection it was opened over; whoever holds the
/// session holds these for as long as it lasts.
pub struct PreparedRuntime<'reader> {
    /// The servers, connected.
    pub runtime: McpRuntime,
    /// What each connection is listening on, aligned with [`Self::runtime`]
    /// servers by index.
    pub subscriptions: Vec<Option<SubscriptionState<'reader>>>,
}

impl std::fmt::Debug for PreparedRuntime<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("PreparedRuntime")
            .field("runtime", &self.runtime)
            .field("subscriptions", &self.subscriptions.len())
            .finish()
    }
}

/// What came of trying to start the servers a session asked for.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Preparation<'reader> {
    /// They started, or there were none to start.
    Ready(Option<PreparedRuntime<'reader>>),
    /// One of them did not, and this is what the client is told.
    Failed(String),
}

/// Reads the server list a client speaking `version` sent.
///
/// An omitted list is authoritative empty rather than absent, so a session
/// opened without one is opened with no MCP servers at all.
///
/// The revisions spell an entry differently. Version 1 reads an untagged
/// entry as stdio, accepts the legacy `sse` transport, and requires every
/// list member (`args`, `env`, `headers`) to be present. Version 2 tags
/// every entry with `type`, has no `sse`, and lets an empty list be left out.
///
/// # Errors
///
/// A [`ParseError`] naming the field at fault. Its message is what goes back
/// to the client.
pub fn parse(version: ProtocolVersion, params_raw: Option<&str>) -> Result<Vec<ServerConfig>, ParseError> {
    let params = params_raw.ok_or(ParseError::MissingParams)?;
    let parsed: serde_json::Value = serde_json::from_str(params).map_err(|_| ParseError::InvalidParams)?;
    let object = parsed.as_object().ok_or(ParseError::InvalidParams)?;

    let Some(servers_value) = object.get("mcpServers") else {
        return Ok(Vec::new());
    };
    let servers = servers_value.as_array().ok_or(ParseError::InvalidMcpServers)?;

    let mut configs = Vec::with_capacity(servers.len());
    let mut names = HashSet::with_capacity(servers.len());
    for server_value in servers {
        let config = parse_server(version, server_value)?;
        if !names.insert(config.name.clone()) {
            return Err(ParseError::DuplicateServerName(config.name));
        }
        configs.push(config);
    }
    Ok(configs)
}

/// Reads the server list carried by `session/resume`.
///
/// It is the same list in the same shape; the separate name is what the server
/// module calls so the request it is reading stays legible at the call site.
///
/// # Errors
///
/// The same [`ParseError`] set as [`parse`].
pub fn parse_resume(version: ProtocolVersion, params_raw: Option<&str>) -> Result<Vec<ServerConfig>, ParseError> {
    parse(version, params_raw)
}

/// Starts every server a session asked for.
///
/// Every one of them is required, so the first that does not reach
/// [`ServerState::Ready`] ends this in [`Preparation::Failed`] with the line
/// the client is shown. A session that named no servers gets no runtime at
/// all rather than an empty one.
pub async fn prepare<'run, 'reader>(
    configs: Vec<ServerConfig>,
    elicitation: Capabilities,
    run: DiscoveryRun<'run, 'reader>,
) -> Preparation<'reader> {
    if configs.is_empty() {
        return Preparation::Ready(None);
    }

    let mut runtime = McpRuntime::new(elicitation);
    for config in configs {
        if add_server(&mut runtime.servers, config).is_err() {
            unreachable!("every config parsed here is acp-sourced and acp-scoped");
        }
    }
    let subscriptions = runtime.connect_all(run).await;

    for server in &runtime.servers {
        if server.state == ServerState::Ready {
            continue;
        }
        let reason = server
            .connection
            .last_error
            .as_deref()
            .unwrap_or_else(|| server.state.label());
        let acp_reason = if reason.starts_with("Authentication required.") {
            "Authentication required; supply an Authorization header in the ACP MCP server configuration."
        } else {
            reason
        };
        return Preparation::Failed(format!(
            "Required MCP server '{}' failed to start: {acp_reason}",
            server.config.name
        ));
    }

    Preparation::Ready(Some(PreparedRuntime { runtime, subscriptions }))
}

/// How a revision spells a server entry's list members: whether an empty
/// one may be left out.
#[derive(Clone, Copy)]
enum Lists {
    /// Version 1: every list is present, empty or not.
    Required,
    /// Version 2: an absent list is an empty one.
    Optional,
}

impl Lists {
    /// The member `name` of `object`, or an empty list where the revision
    /// lets it be left out, or `missing` where it does not.
    fn get<'a>(
        self,
        object: &'a serde_json::Map<String, serde_json::Value>,
        name: &str,
        missing: ParseError,
    ) -> Result<&'a serde_json::Value, ParseError> {
        static EMPTY: serde_json::Value = serde_json::Value::Array(Vec::new());
        match (object.get(name), self) {
            (Some(value), _) => Ok(value),
            (None, Self::Optional) => Ok(&EMPTY),
            (None, Self::Required) => Err(missing),
        }
    }
}

fn parse_server(version: ProtocolVersion, server_value: &serde_json::Value) -> Result<ServerConfig, ParseError> {
    let object = server_value.as_object().ok_or(ParseError::InvalidMcpServer)?;

    let name_value = object.get("name").ok_or(ParseError::MissingServerName)?;
    let name = name_value
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or(ParseError::InvalidServerName)?;

    let transport = object.get("type").map(serde_json::Value::as_str);
    match version {
        ProtocolVersion::V1 => match transport {
            None => parse_stdio_server(object, name, Lists::Required),
            Some(Some("http")) => parse_remote_server(object, name, McpTransport::Http, Lists::Required),
            Some(Some("sse")) => parse_remote_server(object, name, McpTransport::Sse, Lists::Required),
            Some(_) => Err(ParseError::InvalidTransport),
        },
        ProtocolVersion::V2 => match transport {
            None => Err(ParseError::MissingTransport),
            Some(Some("stdio")) => parse_stdio_server(object, name, Lists::Optional),
            Some(Some("http")) => parse_remote_server(object, name, McpTransport::Http, Lists::Optional),
            Some(_) => Err(ParseError::InvalidTransport),
        },
    }
}

fn parse_stdio_server(
    object: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    lists: Lists,
) -> Result<ServerConfig, ParseError> {
    let command_value = object.get("command").ok_or(ParseError::MissingCommand)?;
    let command = command_value
        .as_str()
        .filter(|command| !command.is_empty())
        .ok_or(ParseError::InvalidCommand)?;
    if !Path::new(command).is_absolute() {
        return Err(ParseError::CommandNotAbsolute);
    }
    let args_value = lists.get(object, "args", ParseError::MissingArgs)?;
    let env_value = lists.get(object, "env", ParseError::MissingEnv)?;

    Ok(ServerConfig {
        name: name.to_owned(),
        source: ConfigSource::Acp,
        scope: ConfigScope::AcpSession,
        required: true,
        command: Some(command.to_owned()),
        args: parse_args(args_value)?,
        env: parse_env(env_value)?,
        ..ServerConfig::default()
    })
}

fn parse_remote_server(
    object: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    transport: McpTransport,
    lists: Lists,
) -> Result<ServerConfig, ParseError> {
    let url_value = object.get("url").ok_or(ParseError::MissingUrl)?;
    let url = url_value
        .as_str()
        .filter(|url| !url.is_empty())
        .ok_or(ParseError::InvalidUrl)?;
    validate_endpoint(url).map_err(|_| ParseError::InvalidUrl)?;

    let headers_value = lists.get(object, "headers", ParseError::MissingHeaders)?;
    let headers = parse_http_headers(headers_value)?;

    Ok(ServerConfig {
        name: name.to_owned(),
        source: ConfigSource::Acp,
        scope: ConfigScope::AcpSession,
        required: true,
        transport,
        url: Some(url.to_owned()),
        headers,
        ..ServerConfig::default()
    })
}

fn parse_http_headers(headers_value: &serde_json::Value) -> Result<Vec<HttpHeader>, ParseError> {
    let entries = headers_value.as_array().ok_or(ParseError::InvalidHeaders)?;

    let mut headers = Vec::with_capacity(entries.len());
    for entry in entries {
        let object = entry.as_object().ok_or(ParseError::InvalidHeaders)?;
        let name = object
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or(ParseError::InvalidHeaders)?;
        let value = object
            .get("value")
            .and_then(serde_json::Value::as_str)
            .ok_or(ParseError::InvalidHeaders)?;
        headers.push(HttpHeader {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }

    validate_static_headers(&headers).map_err(|_| ParseError::InvalidHeaders)?;
    Ok(headers)
}

fn parse_args(args_value: &serde_json::Value) -> Result<Vec<String>, ParseError> {
    let entries = args_value.as_array().ok_or(ParseError::InvalidArgs)?;
    entries
        .iter()
        .map(|entry| entry.as_str().map(str::to_owned).ok_or(ParseError::InvalidArgs))
        .collect()
}

fn parse_env(env_value: &serde_json::Value) -> Result<Vec<EnvVar>, ParseError> {
    let entries = env_value.as_array().ok_or(ParseError::InvalidEnv)?;
    entries
        .iter()
        .map(|entry| {
            let object = entry.as_object().ok_or(ParseError::InvalidEnv)?;
            let key = object
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|key| !key.is_empty())
                .ok_or(ParseError::InvalidEnv)?;
            let value = object
                .get("value")
                .and_then(serde_json::Value::as_str)
                .ok_or(ParseError::InvalidEnv)?;
            Ok(EnvVar {
                key: key.to_owned(),
                value: value.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
