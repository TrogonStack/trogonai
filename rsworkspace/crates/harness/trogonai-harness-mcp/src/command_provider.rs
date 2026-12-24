//! The seam between the `/mcp` command and whatever is holding the connections.
//!
//! A capability nobody wired up is [`None`] rather than a stub that fails,
//! because "this session cannot do that" and "that failed" are answers a person
//! reads differently.

use async_trait::async_trait;

use crate::config_file::is_valid_server_name;
use crate::contract::ProfileConfigWarning;
use crate::endpoint::{EndpointError, validate_endpoint};

mod constants;
pub use constants::ADD_USAGE;

/// Why a delegated request could not be answered.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// Whoever holds the connections does not offer this.
    #[error("this session cannot do that")]
    Unsupported,
    /// It was tried and it failed.
    #[error("{message}")]
    Failed {
        /// What went wrong, as the person reads it.
        message: String,
    },
}

impl ProviderError {
    /// Records a failure with the message a person should read.
    #[must_use]
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
        }
    }
}

/// Why an `/mcp add` invocation could not be parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddIntentError {
    /// The argv did not name a server and a command, HTTP endpoint, or valid Slack preset.
    #[error("usage")]
    Usage,
    /// The server name is not one the runtime accepts.
    #[error("invalid server name")]
    InvalidServerName,
    /// The HTTP endpoint is not one the runtime accepts.
    #[error("invalid url")]
    InvalidUrl,
    /// The Slack OAuth client identity is incomplete or malformed.
    #[error("invalid Slack OAuth client configuration")]
    InvalidSlackOAuth,
}

/// What `/mcp add` is trying to register.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AddIntent {
    /// A command this machine runs.
    Local {
        /// The name the server is registered under.
        name: String,
        /// The executable to run.
        command: String,
        /// Everything after the executable on the command line.
        args: Vec<String>,
    },
    /// An HTTP endpoint elsewhere.
    Http {
        /// The name the server is registered under.
        name: String,
        /// Where requests are sent.
        url: String,
    },
    /// Slack's hosted MCP service, configured with a user's registered app.
    Slack {
        /// The registered Slack app's OAuth client ID.
        client_id: String,
        /// The environment variable holding its client secret.
        client_secret_env: String,
        /// Optional fixed loopback OAuth callback port registered with Slack.
        callback_port: Option<u16>,
    },
}

/// The newly saved profile endpoint that may request an authentication flow.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AddedHttpServer {
    /// Validated registration name.
    pub name: String,
    /// Validated HTTP endpoint.
    pub url: String,
}

impl AddedHttpServer {
    /// The exact profile configuration written by this registration.
    #[must_use]
    pub fn configuration(&self) -> crate::contract::ServerConfig {
        crate::contract::ServerConfig {
            name: self.name.clone(),
            url: Some(self.url.clone()),
            transport: crate::contract::McpTransport::Http,
            allow_stored_credentials: true,
            ..crate::contract::ServerConfig::default()
        }
    }
}

/// Whether automatic sign-in can launch a browser in this process environment.
#[must_use]
pub fn automatic_browser_available(environment: &dyn trogonai_harness_host::Environment) -> bool {
    if [
        "TROGONAI_AGENT_NO_OPEN_BROWSER",
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
    ]
    .iter()
    .any(|name| environment.var(name).is_some())
    {
        return false;
    }
    cfg!(target_os = "macos") || environment.var("DISPLAY").is_some() || environment.var("WAYLAND_DISPLAY").is_some()
}

/// A registration and whether its trusted HTTP endpoint may request sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddRequest {
    /// The durable server configuration.
    pub intent: AddIntent,
    /// Opt-out suppresses even the authentication probe.
    pub login_after: bool,
}

/// Parses add policy without forwarding command flags into stored server arguments.
///
/// # Errors
/// Returns the same configuration errors as [`parse_add_intent`].
pub fn parse_add_request(tokens: &[&str]) -> Result<AddRequest, AddIntentError> {
    let mut normalized = Vec::new();
    let mut login_after = true;
    let mut command = false;
    let mut option_value = false;
    for token in tokens {
        if command || option_value {
            option_value = false;
            normalized.push(*token);
            continue;
        }
        match *token {
            "--" if normalized.len() == 1 => command = true,
            "--" => return Err(AddIntentError::Usage),
            "--no-login" => login_after = false,
            "--global" | "--profile" => {}
            "--project" | "--workspace" => return Err(AddIntentError::Usage),
            other => {
                normalized.push(other);
                option_value = matches!(
                    other,
                    "--transport" | "--preset" | "--client-id" | "--client-secret-env" | "--callback-port"
                );
                command = normalized.len() == 2
                    && !normalized[0].starts_with("--")
                    && !normalized[1].starts_with("http://")
                    && !normalized[1].starts_with("https://");
            }
        }
    }
    if normalized
        .first()
        .is_some_and(|token| token.starts_with("--") && !matches!(*token, "--transport" | "--preset"))
    {
        return Err(AddIntentError::Usage);
    }
    let intent = if !command
        && normalized.len() == 2
        && (normalized[1].starts_with("http://") || normalized[1].starts_with("https://"))
    {
        parse_add_intent(&["--transport", "http", normalized[0], normalized[1]])?
    } else {
        parse_add_intent(&normalized)?
    };
    Ok(AddRequest { intent, login_after })
}

/// What adding one server to the profile did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileAddResult {
    /// Which profile file was written.
    pub profile_path: String,
    /// Something about the write was worth saying separately.
    pub warning: Option<ProfileConfigWarning>,
}

/// What removing one server from the profile did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRemoveResult {
    /// Which profile file was written.
    pub profile_path: String,
    /// Whether a server entry was actually removed.
    pub removed: bool,
    /// Something about the write was worth saying separately.
    pub warning: Option<ProfileConfigWarning>,
}

/// Whether authentication started or the server was already busy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthenticationStart {
    /// A new authentication flow started.
    Started,
    /// One is already in flight for this server.
    Busy,
}

/// Parses `/mcp add` argv into what should be registered.
///
/// # Errors
///
/// [`AddIntentError`] when the tokens do not name a valid local or HTTP server.
pub fn parse_add_intent(tokens: &[&str]) -> Result<AddIntent, AddIntentError> {
    if tokens.is_empty() {
        return Err(AddIntentError::Usage);
    }
    if tokens[0] == "--preset" {
        if !matches!(tokens.len(), 6 | 8) || tokens[1] != "slack" {
            return Err(AddIntentError::Usage);
        }
        let mut client_id = None;
        let mut client_secret_env = None;
        let mut callback_port = None;
        for pair in tokens[2..].as_chunks::<2>().0 {
            match pair[0] {
                "--client-id" if client_id.is_none() => client_id = Some(pair[1]),
                "--client-secret-env" if client_secret_env.is_none() => {
                    client_secret_env = Some(pair[1]);
                }
                "--callback-port" if callback_port.is_none() => {
                    callback_port = Some(
                        pair[1]
                            .parse::<u16>()
                            .ok()
                            .filter(|port| *port != 0)
                            .ok_or(AddIntentError::InvalidSlackOAuth)?,
                    );
                }
                _ => return Err(AddIntentError::Usage),
            }
        }
        let (Some(client_id), Some(client_secret_env)) = (client_id, client_secret_env) else {
            return Err(AddIntentError::Usage);
        };
        if client_id.is_empty()
            || client_id.len() > 1024
            || client_id.chars().any(char::is_control)
            || !crate::config_file::is_valid_env_name(client_secret_env)
        {
            return Err(AddIntentError::InvalidSlackOAuth);
        }
        return Ok(AddIntent::Slack {
            client_id: client_id.to_owned(),
            client_secret_env: client_secret_env.to_owned(),
            callback_port,
        });
    }
    if tokens[0] == "--transport" {
        if tokens.len() != 4 || tokens[1] != "http" {
            return Err(AddIntentError::Usage);
        }
        if !is_valid_server_name(tokens[2]) {
            return Err(AddIntentError::InvalidServerName);
        }
        validate_endpoint(tokens[3]).map_err(|error| match error {
            EndpointError::Invalid | EndpointError::Insecure => AddIntentError::InvalidUrl,
        })?;
        return Ok(AddIntent::Http {
            name: tokens[2].to_owned(),
            url: tokens[3].to_owned(),
        });
    }
    if tokens.len() < 2 {
        return Err(AddIntentError::Usage);
    }
    if !is_valid_server_name(tokens[0]) {
        return Err(AddIntentError::InvalidServerName);
    }
    Ok(AddIntent::Local {
        name: tokens[0].to_owned(),
        command: tokens[1].to_owned(),
        args: tokens[2..].iter().map(|token| (*token).to_owned()).collect(),
    })
}

/// What logging out of one server did.
///
/// Removal and revocation are reported separately because they fail
/// separately: credentials this machine has forgotten may still be live at the
/// server, and a person who is told only "logged out" would not know to go and
/// revoke them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LogoutResult {
    /// The stored credentials were removed from this machine.
    pub removed: bool,
    /// The server was asked to revoke them and would not.
    pub revocation_failed: bool,
}

/// The servers this session can see.
///
/// `Send + Sync` because answering a command is asynchronous and the request
/// carrying this borrow is held across the awaits that reach the profile.
pub trait ServerCatalog: Send + Sync {
    /// Every configured server and the tools it offers.
    fn list_servers_and_tools(&self) -> Result<String, ProviderError>;

    /// A shorter account of the same thing.
    ///
    /// `Ok(None)` means no summary is offered and the caller should fall back
    /// to the full listing.
    fn summarize_servers(&self) -> Result<Option<String>, ProviderError> {
        Ok(None)
    }
}

/// Authenticating against one server.
///
/// Unlike [`ServerCatalog`] and [`ServerFeatures`], this does not require
/// `Send + Sync`: it runs on the single thread that owns the session, via
/// `#[async_trait(?Send)]`, and the actual browser wait a background
/// implementor hands off runs against its own owned state, not against this
/// borrow.
#[async_trait(?Send)]
pub trait ServerAuthentication {
    /// Checks that the named server can be authenticated against at all.
    fn validate_authentication_server(&self, name: &str) -> Result<(), ProviderError> {
        let _ = name;
        Err(ProviderError::Unsupported)
    }

    /// Starts authenticating against the named server.
    ///
    /// Returns immediately with [`AuthenticationStart::Started`] once the
    /// actual OAuth exchange has been handed off to run in the background, or
    /// [`AuthenticationStart::Busy`] if one is already in flight. The call
    /// never waits for the browser flow or the token exchange to finish; the
    /// caller learns the real outcome later, out of band, once the
    /// background work completes.
    async fn authenticate_server(&self, name: &str) -> Result<AuthenticationStart, ProviderError> {
        let _ = name;
        Err(ProviderError::Unsupported)
    }

    /// Forgets the credentials for the named server, revoking them if it can.
    fn logout_server(&self, name: &str) -> Result<LogoutResult, ProviderError> {
        let _ = name;
        Err(ProviderError::Unsupported)
    }
}

/// Reading what a server offers besides tools.
///
/// Every method defaults to [`ProviderError::Unsupported`] for the same reason
/// as [`ServerAuthentication`]: a server speaking an older protocol has some of
/// these and not others.
pub trait ServerFeatures: Send + Sync {
    /// The resources the named server offers, optionally including templates.
    fn list_resources(&self, server_name: &str, include_templates: bool) -> Result<String, ProviderError> {
        let _ = (server_name, include_templates);
        Err(ProviderError::Unsupported)
    }

    /// Reads one resource.
    fn read_resource(&self, server_name: &str, uri: &str) -> Result<String, ProviderError> {
        let _ = (server_name, uri);
        Err(ProviderError::Unsupported)
    }

    /// The prompts the named server offers.
    fn list_prompts(&self, server_name: &str) -> Result<String, ProviderError> {
        let _ = server_name;
        Err(ProviderError::Unsupported)
    }

    /// Renders one prompt with the given arguments, as a JSON object.
    fn get_prompt(&self, server_name: &str, prompt_name: &str, arguments_json: &str) -> Result<String, ProviderError> {
        let _ = (server_name, prompt_name, arguments_json);
        Err(ProviderError::Unsupported)
    }

    /// Completes one argument of one prompt.
    fn complete_prompt(
        &self,
        server_name: &str,
        prompt_name: &str,
        argument_name: &str,
        value: &str,
    ) -> Result<String, ProviderError> {
        let _ = (server_name, prompt_name, argument_name, value);
        Err(ProviderError::Unsupported)
    }

    /// Completes one variable of one resource template.
    fn complete_resource(
        &self,
        server_name: &str,
        uri_template: &str,
        variable_name: &str,
        value: &str,
    ) -> Result<String, ProviderError> {
        let _ = (server_name, uri_template, variable_name, value);
        Err(ProviderError::Unsupported)
    }
}

/// Everything one `/mcp` invocation is allowed to reach.
pub struct Request<'session> {
    /// The home directory, when the session has one to resolve paths against.
    pub home: Option<&'session str>,
    /// The servers this session can see.
    pub catalog: &'session dyn ServerCatalog,
    /// Authenticating, when this session can.
    pub authentication: Option<&'session dyn ServerAuthentication>,
    /// Resources and prompts, when this session can reach them.
    pub features: Option<&'session dyn ServerFeatures>,
}

impl<'session> Request<'session> {
    /// A request that can only list.
    #[must_use]
    pub const fn new(catalog: &'session dyn ServerCatalog) -> Self {
        Self {
            home: None,
            catalog,
            authentication: None,
            features: None,
        }
    }
}

/// How the answer should be shown.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Display {
    /// A block of text, shown on its own.
    Block(String),
    /// A single line, shown inline.
    Line(String),
}

impl Display {
    /// The text, however it is to be shown.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Block(text) | Self::Line(text) => text,
        }
    }
}

/// What one `/mcp` invocation produced.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Outcome {
    /// What to show.
    pub display: Display,
    /// The session should reload its MCP configuration.
    pub reload: bool,
    /// Only this newly saved endpoint may request sign-in after reload.
    pub authenticate_added: Option<AddedHttpServer>,
    /// The reload should be mentioned to the person, not done quietly.
    pub report_reload: bool,
}

impl Outcome {
    /// An answer that changes nothing.
    #[must_use]
    pub const fn shown(display: Display) -> Self {
        Self {
            display,
            reload: false,
            report_reload: false,
            authenticate_added: None,
        }
    }
}

/// Whatever answers `/mcp`.
///
/// Answering is async because some subcommands write the profile's MCP
/// configuration, and reaching a file goes through the host's filesystem seam.
#[async_trait(?Send)]
pub trait Provider {
    /// Answers one invocation. `rest` is the command line after `/mcp`.
    async fn handle(&self, rest: &str, request: &Request<'_>) -> Result<Outcome, ProviderError>;
}

#[cfg(test)]
mod tests;
