//! The MCP servers a profile configures, read from and written back to JSON.
//!
//! Two of those rules are worth naming. `Authorization` may never be written as
//! a static header, because a token in a configuration file is a token in a
//! backup, in a diff and in a screen share; it has to come from the environment
//! or from OAuth. And a remote entry is checked against
//! [`crate::endpoint::validate_endpoint`] on every read rather than once at
//! connect time, so an endpoint that would carry credentials in the clear is
//! refused while it is still text.

use std::fmt::Write as _;

pub use crate::config_error::ConfigError;
use serde_json::{Map, Value};

use crate::auth::{canonical_resource, validate_client_metadata_url};
use crate::contract::{
    AuthConfig, ConfigScope, ConfigSource, DEFAULT_OPERATION_TIMEOUT_MS, DEFAULT_RESTART_LIMIT,
    DEFAULT_STARTUP_TIMEOUT_MS, EnvVar, HttpHeader, HttpHeaderEnv, InvalidServerConfigError,
    MAX_PROFILE_CONFIG_WARNING_KEY_BYTES, McpTransport, ProfileConfigWarning, ProfileConfigWarningCause,
    ProfileEntryWarning, ServerConfig, WorkspaceAdmission, source_allows_scope, source_allows_workspace_admission,
};
use crate::endpoint::{validate_endpoint, validate_static_headers};

mod constants;
use constants::{MAX_PROFILE_CHILD_SCAN_ENTRIES, MAX_PROFILE_ROOT_SCAN_ENTRIES, WRITE_CANNOT_FAIL};

/// What a profile document holds after parsing, including any warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileParseResult {
    /// Every valid server the document configures.
    pub configs: Vec<ServerConfig>,
    /// Something about the document that should be surfaced without failing.
    pub diagnostic: Option<ProfileConfigWarning>,
    /// Whether the document may be edited in place.
    pub mutation_allowed: bool,
}

impl Default for ProfileParseResult {
    fn default() -> Self {
        Self {
            configs: Vec::new(),
            diagnostic: None,
            mutation_allowed: true,
        }
    }
}

/// Reads every server the document configures, in the order it names them.
///
/// A document with no `mcp` member configures no servers, which is not an
/// error: it is what a profile that has never had one looks like.
///
/// # Errors
///
/// [`ConfigError`] for the first entry that does not hold up. One unreadable
/// entry stops the read, because a partially applied configuration is one
/// nobody wrote.
pub fn load_config_from_json(json_text: &str) -> Result<Vec<ServerConfig>, ConfigError> {
    let document: Value = serde_json::from_str(json_text).map_err(|_| ConfigError::InvalidJson)?;
    let Value::Object(root) = document else {
        return Err(ConfigError::RootMustBeObject);
    };
    let Some(servers) = root.get("mcp") else {
        return Ok(Vec::new());
    };
    let Value::Object(servers) = servers else {
        return Err(ConfigError::ServersMustBeObject);
    };
    servers
        .iter()
        .map(|(name, value)| parse_server_config(name, value))
        .collect()
}

/// How one server entry is stamped when it is read from a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerEntryPolicy {
    /// Which product surface owns the entry.
    pub source: ConfigSource,
    /// How long the configuration is meant to last.
    pub scope: ConfigScope,
    /// Whether `required` is forced off regardless of the document.
    pub force_optional: bool,
    /// Whether credentials already on this machine may be presented.
    pub allow_stored_credentials: bool,
    /// Whether a static `Authorization` header may be written in the document.
    pub allow_authorization_header: bool,
    /// Whether a workspace-scoped server has been trusted to connect.
    pub workspace_admission: Option<WorkspaceAdmission>,
}

impl ServerEntryPolicy {
    /// The policy profile documents use.
    #[must_use]
    pub const fn profile() -> Self {
        Self {
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            force_optional: false,
            allow_stored_credentials: true,
            allow_authorization_header: false,
            workspace_admission: None,
        }
    }
}

/// Reads one server entry under the given policy.
///
/// # Errors
///
/// [`ConfigError`] naming the member that has to change.
pub fn parse_server_entry_with_policy(
    name: &str,
    value: &Value,
    policy: ServerEntryPolicy,
) -> Result<ServerConfig, ConfigError> {
    if !source_allows_scope(policy.source, policy.scope)
        || !source_allows_workspace_admission(policy.source, policy.workspace_admission)
    {
        return Err(ConfigError::InvalidType);
    }
    let Value::Object(object) = value else {
        return Err(ConfigError::ServerMustBeObject);
    };

    let type_string = match object.get("type") {
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => return Err(ConfigError::InvalidType),
        None => "local",
    };
    let transport = match type_string {
        "sse" => McpTransport::Sse,
        "http" | "streamable-http" => McpTransport::Http,
        "local" | "stdio" => McpTransport::Stdio,
        _ => return Err(ConfigError::InvalidType),
    };
    let enabled = match object.get("enabled") {
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return Err(ConfigError::InvalidEnabled),
        None => true,
    };
    let configured_required = match object.get("required") {
        Some(Value::Bool(required)) => *required,
        Some(_) => return Err(ConfigError::InvalidRequired),
        None => false,
    };
    let required = if policy.force_optional {
        false
    } else {
        configured_required
    };

    if transport == McpTransport::Stdio {
        return parse_stdio_server(name, object, policy, enabled, required);
    }
    parse_remote_server(name, object, policy, transport, enabled, required)
}

/// Reads one profile server entry, filed under `name`.
///
/// # Errors
///
/// [`ConfigError`] naming the member that has to change.
pub fn parse_server_config(name: &str, value: &Value) -> Result<ServerConfig, ConfigError> {
    parse_server_entry_with_policy(name, value, ServerEntryPolicy::profile())
}

fn parse_remote_server(
    name: &str,
    object: &Map<String, Value>,
    policy: ServerEntryPolicy,
    transport: McpTransport,
    enabled: bool,
    required: bool,
) -> Result<ServerConfig, ConfigError> {
    let url = match object.get("url") {
        Some(Value::String(url)) => url,
        Some(_) => return Err(ConfigError::InvalidUrl),
        None => return Err(ConfigError::MissingUrl),
    };
    validate_endpoint(url).map_err(|_| ConfigError::InvalidUrl)?;

    let startup_timeout_ms = parse_unsigned_policy(
        object,
        "startup_timeout_ms",
        u64::from(DEFAULT_STARTUP_TIMEOUT_MS),
        1,
        u64::from(u32::MAX),
    )
    .ok_or(ConfigError::InvalidStartupTimeout)?;
    let operation_timeout_ms = parse_unsigned_policy(
        object,
        "operation_timeout_ms",
        u64::from(DEFAULT_OPERATION_TIMEOUT_MS),
        1,
        u64::from(u32::MAX),
    )
    .ok_or(ConfigError::InvalidOperationTimeout)?;

    let env = parse_selected_environment(object)?;
    let headers = parse_remote_headers(object, policy.allow_authorization_header)?;
    let header_env = parse_profile_remote_header_env(object)?;
    let bearer_token_env = parse_optional_owned_string(object, "bearer_token_env")?;
    if let Some(env_name) = &bearer_token_env
        && !is_valid_env_name(env_name)
    {
        return Err(ConfigError::InvalidBearerEnvironment);
    }
    let auth = parse_profile_auth(object)?;

    Ok(ServerConfig {
        name: name.to_owned(),
        source: policy.source,
        scope: policy.scope,
        required,
        transport,
        url: Some(url.clone()),
        env,
        headers,
        header_env,
        bearer_token_env,
        auth,
        allow_stored_credentials: policy.allow_stored_credentials,
        enabled,
        workspace_admission: policy.workspace_admission,
        startup_timeout_ms: truncate_to_u32(startup_timeout_ms),
        operation_timeout_ms: truncate_to_u32(operation_timeout_ms),
        ..ServerConfig::default()
    })
}

fn parse_stdio_server(
    name: &str,
    object: &Map<String, Value>,
    policy: ServerEntryPolicy,
    enabled: bool,
    required: bool,
) -> Result<ServerConfig, ConfigError> {
    let startup_timeout_ms = parse_unsigned_policy(
        object,
        "startup_timeout_ms",
        u64::from(DEFAULT_STARTUP_TIMEOUT_MS),
        1,
        u64::from(u32::MAX),
    )
    .ok_or(ConfigError::InvalidStartupTimeout)?;
    let operation_timeout_ms = parse_unsigned_policy(
        object,
        "operation_timeout_ms",
        u64::from(DEFAULT_OPERATION_TIMEOUT_MS),
        1,
        u64::from(u32::MAX),
    )
    .ok_or(ConfigError::InvalidOperationTimeout)?;
    let restart_limit = parse_unsigned_policy(
        object,
        "restart_limit",
        u64::from(DEFAULT_RESTART_LIMIT),
        0,
        u64::from(u8::MAX),
    )
    .ok_or(ConfigError::InvalidRestartLimit)?;

    let command = parse_command_spec(object).ok_or(ConfigError::InvalidCommand)?;
    let env = parse_selected_environment(object)?;

    Ok(ServerConfig {
        name: name.to_owned(),
        source: policy.source,
        scope: policy.scope,
        required,
        transport: McpTransport::Stdio,
        command: Some(command.command),
        args: command.args,
        env,
        enabled,
        workspace_admission: policy.workspace_admission,
        startup_timeout_ms: truncate_to_u32(startup_timeout_ms),
        operation_timeout_ms: truncate_to_u32(operation_timeout_ms),
        restart_limit: truncate_to_u8(restart_limit),
        ..ServerConfig::default()
    })
}

/// Reads a profile document, including alias handling and suspicious-key scans.
///
/// # Errors
///
/// [`ConfigError`] when the document is present but not a configuration.
pub fn parse_profile_document(json_text: &str) -> Result<ProfileParseResult, ConfigError> {
    let document: Value = serde_json::from_str(json_text).map_err(|_| ConfigError::InvalidJson)?;
    let Value::Object(root) = document else {
        return Err(ConfigError::RootMustBeObject);
    };

    let canonical = root.get("mcp");
    let alias = root.get("mcpServers");
    if canonical.is_some() || alias.is_some() {
        let servers = canonical.or(alias).expect("checked above");
        let ParsedProfileServers {
            configs,
            entries,
            omitted,
        } = parse_profile_server_map(servers)?;
        let skipped = !entries.is_empty();
        let mut result = ProfileParseResult {
            configs,
            mutation_allowed: true,
            ..ProfileParseResult::default()
        };
        match scan_suspicious_profile_keys(&root) {
            SuspiciousKeyScan::Clear => {
                if canonical.is_some() && alias.is_some_and(profile_alias_is_non_empty) {
                    result.diagnostic = Some(ProfileConfigWarning::new(
                        ProfileConfigWarningCause::IgnoredMcpServersAlias,
                        Some("mcpServers"),
                        0,
                    ));
                }
            }
            SuspiciousKeyScan::Found {
                key,
                additional_matches,
            } => {
                result.diagnostic = Some(ProfileConfigWarning::new(
                    ProfileConfigWarningCause::SuspiciousServerKey,
                    Some(key.as_str()),
                    additional_matches,
                ));
                result.mutation_allowed = false;
            }
            SuspiciousKeyScan::Indeterminate => {
                result.diagnostic = Some(ProfileConfigWarning::new(
                    ProfileConfigWarningCause::SuspiciousKeyScanIndeterminate,
                    None,
                    0,
                ));
                result.mutation_allowed = false;
            }
        }
        if skipped {
            let warning = result.diagnostic.take().unwrap_or_else(|| {
                ProfileConfigWarning::new(ProfileConfigWarningCause::SkippedInvalidEntries, None, 0)
            });
            result.diagnostic = Some(warning.with_entries(entries, omitted));
            result.mutation_allowed = false;
        }
        return Ok(result);
    }

    Ok(match scan_suspicious_profile_keys(&root) {
        SuspiciousKeyScan::Clear => ProfileParseResult::default(),
        SuspiciousKeyScan::Found {
            key,
            additional_matches,
        } => ProfileParseResult {
            diagnostic: Some(ProfileConfigWarning::new(
                ProfileConfigWarningCause::SuspiciousServerKey,
                Some(key.as_str()),
                additional_matches,
            )),
            mutation_allowed: false,
            ..ProfileParseResult::default()
        },
        SuspiciousKeyScan::Indeterminate => ProfileParseResult {
            diagnostic: Some(ProfileConfigWarning::new(
                ProfileConfigWarningCause::SuspiciousKeyScanIndeterminate,
                None,
                0,
            )),
            mutation_allowed: false,
            ..ProfileParseResult::default()
        },
    })
}

/// Reads every server a profile document configures, without alias warnings.
///
/// # Errors
///
/// [`ConfigError`] when the document is present but not a configuration.
pub fn parse_profile_json(json_text: &str) -> Result<Vec<ServerConfig>, ConfigError> {
    Ok(parse_profile_document(json_text)?.configs)
}

/// The stable error name for a profile load failure.
#[must_use]
pub const fn profile_config_failure_name(error: ConfigError) -> &'static str {
    match error {
        ConfigError::InvalidJson => "McpConfigInvalidJson",
        ConfigError::RootMustBeObject => "McpConfigRootMustBeObject",
        ConfigError::ServersMustBeObject => "McpConfigServersMustBeObject",
        ConfigError::ServerMustBeObject => "McpConfigServerMustBeObject",
        ConfigError::InvalidType => "McpConfigInvalidType",
        ConfigError::MissingTransport => "McpConfigMissingTransport",
        ConfigError::InvalidEnabled => "McpConfigInvalidEnabled",
        ConfigError::InvalidRequired => "McpConfigInvalidRequired",
        ConfigError::MissingUrl => "McpConfigMissingUrl",
        ConfigError::InvalidUrl => "McpConfigInvalidUrl",
        ConfigError::InvalidStartupTimeout => "McpConfigInvalidStartupTimeout",
        ConfigError::InvalidOperationTimeout => "McpConfigInvalidOperationTimeout",
        ConfigError::InvalidRestartLimit => "McpConfigInvalidRestartLimit",
        ConfigError::InvalidCommand => "McpConfigInvalidCommand",
        ConfigError::MissingCommand => "McpConfigMissingCommand",
        ConfigError::InvalidEnvironment => "McpConfigInvalidEnvironment",
        ConfigError::InvalidHeaders => "McpConfigInvalidHeaders",
        ConfigError::InvalidBearerEnvironment => "McpConfigInvalidBearerEnvironment",
        ConfigError::InvalidOAuth => "McpConfigInvalidOAuth",
        ConfigError::InvalidServerName => "McpInvalidServerName",
    }
}

struct ParsedProfileServers {
    configs: Vec<ServerConfig>,
    entries: Vec<ProfileEntryWarning>,
    omitted: usize,
}

fn parse_profile_server_map(servers: &Value) -> Result<ParsedProfileServers, ConfigError> {
    let Value::Object(servers) = servers else {
        return Err(ConfigError::ServersMustBeObject);
    };
    let mut configs = Vec::new();
    let mut entries = Vec::new();
    let mut omitted = 0;
    for (name, value) in servers {
        let parsed = if !is_valid_server_name(name) {
            Err(ConfigError::InvalidServerName)
        } else if value.as_object().is_some_and(|entry| {
            entry.contains_key("url") && !entry.contains_key("type") && !entry.contains_key("command")
        }) {
            Err(ConfigError::MissingTransport)
        } else {
            parse_server_config(name, value)
        };
        match parsed {
            Ok(config) => configs.push(config),
            Err(reason) if entries.len() < 32 => entries.push(ProfileEntryWarning::new(name, reason)),
            Err(_) => omitted += 1,
        }
    }
    Ok(ParsedProfileServers {
        configs,
        entries,
        omitted,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SuspiciousKeyScan {
    Clear,
    Found { key: String, additional_matches: usize },
    Indeterminate,
}

fn scan_suspicious_profile_keys(root: &Map<String, Value>) -> SuspiciousKeyScan {
    if root.len() > MAX_PROFILE_ROOT_SCAN_ENTRIES {
        return SuspiciousKeyScan::Indeterminate;
    }

    let mut first: Option<&str> = None;
    let mut additional_matches = 0;
    for (key, value) in root {
        if key == "mcp" || key == "mcpServers" {
            continue;
        }
        if key.len() > MAX_PROFILE_CONFIG_WARNING_KEY_BYTES {
            if server_map_shape(value) == ServerMapShape::Indeterminate {
                return SuspiciousKeyScan::Indeterminate;
            }
            continue;
        }
        if !is_suspicious_normalized_key(key) {
            continue;
        }
        match server_map_shape(value) {
            ServerMapShape::Clear => {}
            ServerMapShape::Match => {
                if first.is_none() {
                    first = Some(key.as_str());
                } else {
                    additional_matches += 1;
                }
            }
            ServerMapShape::Indeterminate => return SuspiciousKeyScan::Indeterminate,
        }
    }

    first.map_or(SuspiciousKeyScan::Clear, |key| SuspiciousKeyScan::Found {
        key: key.to_owned(),
        additional_matches,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServerMapShape {
    Clear,
    Match,
    Indeterminate,
}

fn server_map_shape(value: &Value) -> ServerMapShape {
    let Value::Object(object) = value else {
        return ServerMapShape::Clear;
    };
    if object.len() > MAX_PROFILE_CHILD_SCAN_ENTRIES {
        return ServerMapShape::Indeterminate;
    }
    if object.values().any(server_entry_shape) {
        ServerMapShape::Match
    } else {
        ServerMapShape::Clear
    }
}

fn server_entry_shape(value: &Value) -> bool {
    let Value::Object(object) = value else {
        return false;
    };
    if let Some(command) = object.get("command")
        && matches!(command, Value::String(_) | Value::Array(_))
    {
        return true;
    }
    if object.get("url").is_some_and(|url| matches!(url, Value::String(_))) {
        return true;
    }
    if let Some(Value::String(kind)) = object.get("type") {
        return matches!(kind.as_str(), "local" | "stdio" | "http" | "streamable-http" | "sse");
    }
    false
}

fn is_suspicious_normalized_key(raw: &str) -> bool {
    let normalized: String = raw
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .map(|character| character.to_ascii_lowercase())
        .collect();
    matches!(
        normalized.as_str(),
        "mcpserver"
            | "mcpservers"
            | "modelcontextprotocol"
            | "modelcontextprotocolserver"
            | "modelcontextprotocolservers"
            | "servers"
    )
}

fn profile_alias_is_non_empty(value: &Value) -> bool {
    match value {
        Value::Object(object) => !object.is_empty(),
        Value::Array(array) => !array.is_empty(),
        Value::String(string) => !string.is_empty(),
        Value::Null => false,
        _ => true,
    }
}

/// Describes a stdio server that runs `command`, the way the `mcp add` surface
/// hands one over.
///
/// # Errors
///
/// [`ConfigError::MissingCommand`] when there is no program to run.
pub fn config_from_command_vector(name: &str, command: &[String]) -> Result<ServerConfig, ConfigError> {
    let Some((program, args)) = command.split_first() else {
        return Err(ConfigError::MissingCommand);
    };
    Ok(ServerConfig {
        name: name.to_owned(),
        source: ConfigSource::Profile,
        scope: ConfigScope::Profile,
        command: Some(program.clone()),
        args: args.to_vec(),
        enabled: true,
        ..ServerConfig::default()
    })
}

/// Describes a stdio server from a program and its arguments.
///
/// # Errors
///
/// [`ConfigError::MissingCommand`] when there is no program to run.
pub fn config_from_command_parts(
    name: &str,
    command: &str,
    command_args: &[String],
) -> Result<ServerConfig, ConfigError> {
    let mut parts = Vec::with_capacity(1 + command_args.len());
    parts.push(command.to_owned());
    parts.extend_from_slice(command_args);
    config_from_command_vector(name, &parts)
}

/// The server called `name`, when one of `configs` is.
#[must_use]
pub fn find_config<'configs>(configs: &'configs [ServerConfig], name: &str) -> Option<&'configs ServerConfig> {
    configs.iter().find(|config| config.name == name)
}

/// Writes `configs` back as the document they were read from.
///
/// # Errors
///
/// Returns [`InvalidServerConfigError`] when a configuration names no target its
/// own transport can reach, which is not a document that could be read back.
pub fn render_config_json(configs: &[ServerConfig]) -> Result<String, InvalidServerConfigError> {
    let mut out = String::from("{\"mcp\":{");
    for (index, config) in configs.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, &config.name);
        out.push_str(":{");

        match config.transport {
            McpTransport::Stdio => {
                out.push_str("\"type\":\"local\",\"command\":[");
                write_json_string(&mut out, config.stdio_command()?);
                for arg in &config.args {
                    out.push(',');
                    write_json_string(&mut out, arg);
                }
                out.push(']');
            }
            McpTransport::Sse => {
                out.push_str("\"type\":\"sse\",\"url\":");
                write_json_string(&mut out, config.remote_url()?);
            }
            McpTransport::Http => {
                out.push_str("\"type\":\"http\",\"url\":");
                write_json_string(&mut out, config.remote_url()?);
            }
        }

        write!(out, ",\"enabled\":{}", config.enabled).expect(WRITE_CANNOT_FAIL);
        if config.required {
            out.push_str(",\"required\":true");
        }
        write!(
            out,
            ",\"startup_timeout_ms\":{},\"operation_timeout_ms\":{}",
            config.startup_timeout_ms, config.operation_timeout_ms
        )
        .expect(WRITE_CANNOT_FAIL);
        if config.transport == McpTransport::Stdio {
            write!(out, ",\"restart_limit\":{}", config.restart_limit).expect(WRITE_CANNOT_FAIL);
        }
        if !config.headers.is_empty() {
            out.push_str(",\"headers\":{");
            for (header_index, header) in config.headers.iter().enumerate() {
                if header_index > 0 {
                    out.push(',');
                }
                write_json_string(&mut out, &header.name);
                out.push(':');
                write_json_string(&mut out, &header.value);
            }
            out.push('}');
        }
        if !config.header_env.is_empty() {
            out.push_str(",\"header_env\":{");
            for (reference_index, reference) in config.header_env.iter().enumerate() {
                if reference_index > 0 {
                    out.push(',');
                }
                write_json_string(&mut out, &reference.name);
                out.push(':');
                write_json_string(&mut out, &reference.env);
            }
            out.push('}');
        }
        if let Some(env_name) = &config.bearer_token_env {
            out.push_str(",\"bearer_token_env\":");
            write_json_string(&mut out, env_name);
        }
        if let Some(auth) = &config.auth {
            render_auth(&mut out, auth);
        }
        if !config.env.is_empty() {
            out.push_str(",\"environment\":{");
            for (env_index, entry) in config.env.iter().enumerate() {
                if env_index > 0 {
                    out.push(',');
                }
                write_json_string(&mut out, &entry.key);
                out.push(':');
                write_json_string(&mut out, &entry.value);
            }
            out.push('}');
        }
        out.push('}');
    }
    out.push_str("}}");
    Ok(out)
}

fn render_auth(out: &mut String, auth: &AuthConfig) {
    out.push_str(",\"oauth\":{");
    let mut first = true;
    let fields = [
        ("resource", auth.resource.as_deref()),
        ("issuer", auth.issuer.as_deref()),
        ("client_id", auth.client_id.as_deref()),
        ("client_secret_env", auth.client_secret_env.as_deref()),
        ("client_metadata_url", auth.client_metadata_url.as_deref()),
    ];
    for (key, value) in fields {
        if let Some(value) = value {
            write_optional_json_field(out, &mut first, key, value);
        }
    }
    write_json_string_array(out, &mut first, "scopes", &auth.scopes);
    if let Some(port) = auth.callback_port {
        if !first {
            out.push(',');
        }
        first = false;
        write!(out, "\"callback_port\":{port}").expect(WRITE_CANNOT_FAIL);
    }
    write_json_string_array(out, &mut first, "workload_grant_command", &auth.workload_grant_command);
    out.push('}');
}

/// Writes `"key":[...]`, or nothing for an empty list.
fn write_json_string_array(out: &mut String, first: &mut bool, key: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    if !*first {
        out.push(',');
    }
    *first = false;
    write_json_string(out, key);
    out.push_str(":[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(out, item);
    }
    out.push(']');
}

fn write_optional_json_field(out: &mut String, first: &mut bool, key: &str, value: &str) {
    if !*first {
        out.push(',');
    }
    *first = false;
    write_json_string(out, key);
    out.push(':');
    write_json_string(out, value);
}

fn write_json_string(out: &mut String, value: &str) {
    let encoded = Value::String(value.to_owned());
    write!(out, "{encoded}").expect(WRITE_CANNOT_FAIL);
}

fn parse_remote_headers(
    object: &Map<String, Value>,
    allow_authorization: bool,
) -> Result<Vec<HttpHeader>, ConfigError> {
    let Some(value) = object.get("headers") else {
        return Ok(Vec::new());
    };
    let Value::Object(entries) = value else {
        return Err(ConfigError::InvalidHeaders);
    };
    let mut headers = Vec::with_capacity(entries.len());
    for (name, value) in entries {
        let Value::String(value) = value else {
            return Err(ConfigError::InvalidHeaders);
        };
        if !allow_authorization && name.eq_ignore_ascii_case("authorization") {
            return Err(ConfigError::InvalidHeaders);
        }
        headers.push(HttpHeader {
            name: name.clone(),
            value: value.clone(),
        });
    }
    validate_static_headers(&headers).map_err(|_| ConfigError::InvalidHeaders)?;
    Ok(headers)
}

fn parse_profile_remote_header_env(object: &Map<String, Value>) -> Result<Vec<HttpHeaderEnv>, ConfigError> {
    let Some(value) = object.get("header_env") else {
        return Ok(Vec::new());
    };
    let Value::Object(entries) = value else {
        return Err(ConfigError::InvalidHeaders);
    };
    let mut references = Vec::with_capacity(entries.len());
    for (name, value) in entries {
        let Some(env) = value.as_str() else {
            return Err(ConfigError::InvalidHeaders);
        };
        if !is_valid_env_name(env) || name.eq_ignore_ascii_case("authorization") {
            return Err(ConfigError::InvalidHeaders);
        }
        references.push(HttpHeaderEnv {
            name: name.clone(),
            env: env.to_owned(),
        });
    }
    let named: Vec<HttpHeader> = references
        .iter()
        .map(|reference| HttpHeader {
            name: reference.name.clone(),
            value: String::from("value"),
        })
        .collect();
    validate_static_headers(&named).map_err(|_| ConfigError::InvalidHeaders)?;
    Ok(references)
}

fn parse_profile_auth(object: &Map<String, Value>) -> Result<Option<AuthConfig>, ConfigError> {
    let Some(value) = object.get("oauth") else {
        return Ok(None);
    };
    let Value::Object(entries) = value else {
        return Err(ConfigError::InvalidOAuth);
    };
    let mut auth = AuthConfig {
        resource: parse_optional_owned_string(entries, "resource")?,
        issuer: parse_optional_owned_string(entries, "issuer")?,
        client_id: parse_optional_owned_string(entries, "client_id")?,
        client_secret_env: parse_optional_owned_string(entries, "client_secret_env")?,
        client_metadata_url: parse_optional_owned_string(entries, "client_metadata_url")?,
        scopes: Vec::new(),
        callback_port: parse_optional_port(entries, "callback_port")?,
        workload_grant_command: Vec::new(),
    };
    if let Some(scopes) = entries.get("scopes") {
        auth.scopes = parse_string_array(scopes).ok_or(ConfigError::InvalidOAuth)?;
    }
    if let Some(command) = entries.get("workload_grant_command") {
        auth.workload_grant_command = parse_string_array(command)
            .filter(|words| words.first().is_some_and(|program| !program.is_empty()))
            .ok_or(ConfigError::InvalidOAuth)?;
    }

    if let Some(env_name) = &auth.client_secret_env
        && (!is_valid_env_name(env_name) || auth.client_id.is_none())
    {
        return Err(ConfigError::InvalidOAuth);
    }
    if let Some(resource) = &auth.resource {
        canonical_resource(resource).map_err(|_| ConfigError::InvalidOAuth)?;
    }
    if let Some(url) = &auth.client_metadata_url {
        validate_client_metadata_url(url).map_err(|_| ConfigError::InvalidOAuth)?;
    }
    Ok(Some(auth))
}

fn parse_optional_owned_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, ConfigError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.trim_matches([' ', '\t', '\r', '\n']).is_empty() => {
            Ok(Some(value.clone()))
        }
        Some(_) => Err(ConfigError::InvalidOAuth),
    }
}

fn parse_optional_port(object: &Map<String, Value>, key: &str) -> Result<Option<u16>, ConfigError> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Number(number)) => {
            let Some(value) = number.as_u64() else {
                return Err(ConfigError::InvalidOAuth);
            };
            if !(1..=65535).contains(&value) {
                return Err(ConfigError::InvalidOAuth);
            }
            Ok(Some(value as u16))
        }
        Some(_) => Err(ConfigError::InvalidOAuth),
    }
}

/// Whether `value` is a name an environment variable may be looked up under.
#[must_use]
pub fn is_valid_env_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_') && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Whether `name` is one a server may be configured under.
#[must_use]
pub fn is_valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn parse_unsigned_policy(
    object: &Map<String, Value>,
    field_name: &str,
    default_value: u64,
    min_value: u64,
    max_value: u64,
) -> Option<u64> {
    let Some(value) = object.get(field_name) else {
        return Some(default_value);
    };
    let parsed = u64::try_from(value.as_i64()?).ok()?;
    if parsed < min_value || parsed > max_value {
        return None;
    }
    Some(parsed)
}

fn parse_selected_environment(object: &Map<String, Value>) -> Result<Vec<EnvVar>, ConfigError> {
    let selected = match object.get("environment") {
        Some(environment) => environment,
        None => match object.get("env") {
            Some(env) => env,
            None => return Ok(Vec::new()),
        },
    };
    parse_environment(selected).ok_or(ConfigError::InvalidEnvironment)
}

fn parse_environment(value: &Value) -> Option<Vec<EnvVar>> {
    let Value::Object(entries) = value else {
        return None;
    };
    entries
        .iter()
        .map(|(key, value)| {
            value.as_str().map(|value| EnvVar {
                key: key.clone(),
                value: value.to_owned(),
            })
        })
        .collect()
}

struct ParsedCommandSpec {
    command: String,
    args: Vec<String>,
}

fn parse_command_spec(object: &Map<String, Value>) -> Option<ParsedCommandSpec> {
    match object.get("command")? {
        Value::String(command) => {
            let args = match object.get("args") {
                Some(args) => parse_string_array(args)?,
                None => Vec::new(),
            };
            Some(ParsedCommandSpec {
                command: command.clone(),
                args,
            })
        }
        Value::Array(items) => {
            let (program, args) = items.split_first()?;
            let command = program.as_str()?.to_owned();
            let args = args
                .iter()
                .map(|arg| arg.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()?;
            Some(ParsedCommandSpec { command, args })
        }
        _ => None,
    }
}

fn parse_string_array(value: &Value) -> Option<Vec<String>> {
    let Value::Array(items) = value else {
        return None;
    };
    items.iter().map(|item| item.as_str().map(str::to_owned)).collect()
}

fn truncate_to_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn truncate_to_u8(value: u64) -> u8 {
    u8::try_from(value).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests;
