//! What a configured MCP server is, before anything has connected to one.

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;

mod constants;
pub use constants::{
    DEFAULT_ELICITATION_TIMEOUT_MS, DEFAULT_OPERATION_TIMEOUT_MS, DEFAULT_RESTART_LIMIT, DEFAULT_STARTUP_TIMEOUT_MS,
    MAX_PROFILE_CONFIG_WARNING_KEY_BYTES,
};

/// Why a loaded profile configuration deserves a warning rather than a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProfileConfigWarningCause {
    /// A top-level `mcpServers` alias was present and ignored.
    IgnoredMcpServersAlias,
    /// A server key looks suspicious and was kept for the person to inspect.
    SuspiciousServerKey,
    /// A suspicious-key scan could not finish, so the warning has no key.
    SuspiciousKeyScanIndeterminate,
    /// Invalid server entries were skipped while valid siblings loaded.
    SkippedInvalidEntries,
}

impl ProfileConfigWarningCause {
    /// The name this cause is written as in a diagnostic.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::IgnoredMcpServersAlias => "ignored_mcp_servers_alias",
            Self::SuspiciousServerKey => "suspicious_server_key",
            Self::SuspiciousKeyScanIndeterminate => "suspicious_key_scan_indeterminate",
            Self::SkippedInvalidEntries => "skipped_invalid_entries",
        }
    }
}

/// A bounded warning about the user-level MCP profile configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileConfigWarning {
    /// Why the warning exists.
    pub cause: ProfileConfigWarningCause,
    /// The key the warning is about, when one was available.
    key: Option<String>,
    /// How many additional matches were found beyond the retained key.
    pub additional_matches: usize,
    entries: Vec<ProfileEntryWarning>,
    omitted_entries: usize,
}

/// A bounded entry identity and a value-free reason it was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileEntryWarning {
    name: String,
    reason: crate::config_error::ConfigError,
}

impl ProfileEntryWarning {
    /// Keeps a terminal-safe bounded identity without retaining entry values.
    #[must_use]
    pub fn new(name: &str, reason: crate::config_error::ConfigError) -> Self {
        Self {
            name: trogonai_harness_text::TerminalSafe::encode(name.as_bytes(), 128).into_string(),
            reason,
        }
    }

    /// The safe identity of the skipped entry.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The typed reason, containing no user-supplied values.
    #[must_use]
    pub const fn reason(&self) -> crate::config_error::ConfigError {
        self.reason
    }
}

impl ProfileConfigWarning {
    /// Builds a warning, truncating `key` to
    /// [`MAX_PROFILE_CONFIG_WARNING_KEY_BYTES`] when present.
    #[must_use]
    pub fn new(cause: ProfileConfigWarningCause, key: Option<&str>, additional_matches: usize) -> Self {
        let key = key.map(|value| {
            let end = value.len().min(MAX_PROFILE_CONFIG_WARNING_KEY_BYTES);
            value[..end].to_owned()
        });
        Self {
            cause,
            key,
            additional_matches,
            entries: Vec::new(),
            omitted_entries: 0,
        }
    }

    /// The key this warning is about, when one was retained.
    #[must_use]
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// Bounded per-entry failures retained while loading valid siblings.
    #[must_use]
    pub fn entries(&self) -> &[ProfileEntryWarning] {
        &self.entries
    }

    /// How many additional invalid entries exceeded the diagnostic budget.
    #[must_use]
    pub const fn omitted_entries(&self) -> usize {
        self.omitted_entries
    }

    /// Attaches bounded entry failures without discarding a document warning.
    pub(crate) fn with_entries(mut self, entries: Vec<ProfileEntryWarning>, omitted: usize) -> Self {
        self.entries = entries;
        self.omitted_entries = omitted;
        self
    }
}

/// Why the user-level MCP profile configuration could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct ProfileConfigError(String);

impl ProfileConfigError {
    /// Names one failure.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// What went wrong.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0
    }
}

/// What a look at the profile configuration found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProfileConfigDiagnostic {
    /// Nothing to report.
    #[default]
    Clear,
    /// The configuration loaded, but something about it should be surfaced.
    Warning(ProfileConfigWarning),
    /// The configuration is there and could not be read.
    Failed(ProfileConfigError),
}

/// Looks at the user-level MCP profile configuration without connecting to
/// anything, so a doctor check can say whether it loads.
///
/// The look is asynchronous and takes the home it should look under, because
/// the configuration is a file and reaching a file goes through the host.
#[async_trait]
pub trait ProfileConfigInspector {
    /// Reports what one look found.
    async fn inspect(&self, home: Option<&str>) -> ProfileConfigDiagnostic;
}

/// How the runtime talks to one server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpTransport {
    /// A child process speaking JSON-RPC over its own pipes.
    #[default]
    Stdio,
    /// A remote endpoint speaking streamable HTTP.
    Http,
    /// A remote endpoint speaking the legacy server-sent-events transport.
    Sse,
}

impl McpTransport {
    /// The name this transport is written as wherever it is shown or logged.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
        }
    }
}

/// Which product surface configured a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigSource {
    /// The profile on disk.
    #[default]
    Profile,
    /// An ACP client, for the length of one session.
    Acp,
    /// The workspace's project MCP configuration.
    Workspace,
}

impl ConfigSource {
    /// The name this source is written as wherever it is shown or logged.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Acp => "acp",
            Self::Workspace => "workspace",
        }
    }
}

/// How long a configured server is meant to last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigScope {
    /// For as long as the profile says so.
    #[default]
    Profile,
    /// For one ACP session.
    AcpSession,
    /// For as long as the workspace admits it.
    Workspace,
}

impl ConfigScope {
    /// The name this scope is written as wherever it is shown or logged.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::AcpSession => "acp_session",
            Self::Workspace => "workspace",
        }
    }
}

/// Whether a workspace-scoped server has been trusted to connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceAdmission {
    /// Trust has not been decided yet.
    Pending,
    /// The person approved the workspace servers.
    Approved,
    /// The person refused the workspace servers.
    Rejected,
}

impl WorkspaceAdmission {
    /// The name this admission is written as wherever it is shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }
}

/// Reports whether a server from `source` may claim `scope`.
#[must_use]
pub const fn source_allows_scope(source: ConfigSource, scope: ConfigScope) -> bool {
    match source {
        ConfigSource::Profile => matches!(scope, ConfigScope::Profile),
        ConfigSource::Acp => matches!(scope, ConfigScope::AcpSession),
        ConfigSource::Workspace => matches!(scope, ConfigScope::Workspace),
    }
}

/// Reports whether `source` and `admission` agree about workspace trust.
///
/// A workspace source must carry an admission decision. Profile and ACP
/// sources must not, because trust is a workspace-only question.
#[must_use]
pub const fn source_allows_workspace_admission(source: ConfigSource, admission: Option<WorkspaceAdmission>) -> bool {
    match source {
        ConfigSource::Workspace => admission.is_some(),
        ConfigSource::Profile | ConfigSource::Acp => admission.is_none(),
    }
}

/// One environment variable handed to a stdio server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvVar {
    /// The variable's name.
    pub key: String,
    /// The value it is given.
    pub value: String,
}

/// One header sent with every request to a remote server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpHeader {
    /// The header's name.
    pub name: String,
    /// The value it carries.
    pub value: String,
}

/// One header whose value is read from the environment at send time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpHeaderEnv {
    /// The header's name.
    pub name: String,
    /// The environment variable the value comes from.
    pub env: String,
}

/// What a server told the runtime about acquiring credentials for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthConfig {
    /// The protected resource an access token is requested for.
    pub resource: Option<String>,
    /// The authorization server that issues tokens.
    pub issuer: Option<String>,
    /// The client identity the runtime presents.
    pub client_id: Option<String>,
    /// The environment variable holding the client secret.
    pub client_secret_env: Option<String>,
    /// Where dynamic client registration metadata is published.
    pub client_metadata_url: Option<String>,
    /// The scopes requested alongside the token.
    pub scopes: Vec<String>,
    /// A pinned local callback port for the OAuth redirect, when configured.
    pub callback_port: Option<u16>,
    /// A program, with its arguments, that prints a workload authorization
    /// grant (draft-carleton-workload-authz-grant) for the authorization
    /// server named in `WAG_AUDIENCE`. When set, the runtime answers the
    /// server's refusal by itself with the JWT-bearer grant instead of asking
    /// a person; the platform's signing key stays with the program.
    pub workload_grant_command: Vec<String>,
}

impl AuthConfig {
    /// Whether a refusal is answered with a workload authorization grant,
    /// which needs no person, rather than by someone signing in.
    #[must_use]
    pub fn uses_workload_grant(&self) -> bool {
        !self.workload_grant_command.is_empty()
    }
}

/// How far along a long-running server operation is.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// How much has been done.
    pub progress: f64,
    /// How much there is to do, when the server knows.
    pub total: Option<f64>,
    /// What the server wants to say about it.
    pub message: Option<String>,
}

/// Receives progress reports for one in-flight operation.
///
/// Implementations must return promptly: the transport is holding the reader
/// while this runs.
pub trait ProgressSink {
    /// Records one progress report.
    fn report(&self, update: &Progress);
}

/// Receives one borrowed, validated JSON-RPC notification object.
///
/// Implementations must return promptly and must not retain the value.
pub trait NotificationSink {
    /// Records one notification.
    fn notify(&self, notification: &Value);
}

/// Observes one borrowed, validated JSON-RPC response before the transport
/// publishes it to whoever asked for it.
///
/// Implementations must return promptly and must not retain the value.
pub trait ResponseObserver {
    /// What observing can fail with.
    type Error;

    /// Looks at one response on its way past.
    ///
    /// # Errors
    ///
    /// Returns whatever the observer reports; the transport treats a failure
    /// here as a failure of the response it was observing.
    fn observe(&self, response: &Value) -> Result<(), Self::Error>;
}

/// Receives one JSON-RPC server request frame.
///
/// [`ServerRequestSink::prepare`] runs on the reader before later frames are
/// dispatched, so it must return promptly. [`ServerRequestSink::dispatch`] runs
/// outside the reader and state locks, so it may wait for input and write the
/// response.
pub trait ServerRequestSink {
    /// What handling a frame can fail with.
    type Error;

    /// Readies whatever the frame will need, still on the reader.
    ///
    /// # Errors
    ///
    /// Returns whatever the sink reports when it cannot take the frame.
    fn prepare(&self, frame: &str) -> Result<(), Self::Error> {
        let _ = frame;
        Ok(())
    }

    /// Handles one frame and answers it.
    ///
    /// # Errors
    ///
    /// Returns whatever the sink reports when it cannot answer.
    fn dispatch(&self, frame: &str) -> Result<(), Self::Error>;
}

/// The authorization guard a transport holds while it commits request bytes.
#[async_trait::async_trait(?Send)]
pub trait PrecommitGuard {
    /// What acquiring the guard can fail with.
    type Error;

    /// Takes the guard, or reports why the request must not be sent.
    async fn acquire(&self) -> Result<(), Self::Error>;

    /// Gives the guard back.
    fn release(&self);
}

/// Holds a [`PrecommitGuard`] across one commitment, at most once.
///
/// Both halves are idempotent: a transport that retries its acquire, or that
/// releases on both the happy path and an error path, still takes and returns
/// the guard exactly one time.
#[derive(Debug)]
pub struct TransportPrecommit<G> {
    guard: G,
    acquired: bool,
}

impl<G: PrecommitGuard> TransportPrecommit<G> {
    /// Wraps `guard`, holding nothing yet.
    pub const fn new(guard: G) -> Self {
        Self { guard, acquired: false }
    }

    /// Reports whether the guard is currently held.
    pub const fn is_acquired(&self) -> bool {
        self.acquired
    }

    /// Takes the guard, unless it is already held.
    ///
    /// # Errors
    ///
    /// Returns whatever the guard reports when it declines to be taken.
    pub async fn acquire(&mut self) -> Result<(), G::Error> {
        if self.acquired {
            return Ok(());
        }
        self.guard.acquire().await?;
        self.acquired = true;
        Ok(())
    }

    /// Gives the guard back, unless it is not held.
    pub fn release(&mut self) {
        if !self.acquired {
            return;
        }
        self.acquired = false;
        self.guard.release();
    }
}

/// A server configuration that names no reachable target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the MCP server configuration does not name a reachable target")]
pub struct InvalidServerConfigError;

/// One configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// What the server is called.
    pub name: String,
    /// Which product surface configured it.
    pub source: ConfigSource,
    /// How long the configuration is meant to last.
    pub scope: ConfigScope,
    /// Whether a turn may proceed while this server is down.
    pub required: bool,
    /// How the runtime talks to it.
    pub transport: McpTransport,
    /// The program to run, for a stdio server.
    pub command: Option<String>,
    /// The arguments that program is given.
    pub args: Vec<String>,
    /// The endpoint to reach, for a remote server.
    pub url: Option<String>,
    /// Environment variables handed to a stdio server.
    pub env: Vec<EnvVar>,
    /// Headers sent with every remote request.
    pub headers: Vec<HttpHeader>,
    /// Headers whose values are read from the environment at send time.
    pub header_env: Vec<HttpHeaderEnv>,
    /// The environment variable holding a bearer token.
    pub bearer_token_env: Option<String>,
    /// What the server said about acquiring credentials.
    pub auth: Option<AuthConfig>,
    /// Whether credentials already on this machine may be presented.
    pub allow_stored_credentials: bool,
    /// Whether the server is configured to connect at all.
    pub enabled: bool,
    /// Whether a workspace-scoped server has been trusted to connect.
    pub workspace_admission: Option<WorkspaceAdmission>,
    /// How long the server has to finish starting up.
    pub startup_timeout_ms: u32,
    /// How long one request has to finish.
    pub operation_timeout_ms: u32,
    /// How many times a crashed server is restarted.
    pub restart_limit: u8,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            required: false,
            transport: McpTransport::Stdio,
            command: None,
            args: Vec::new(),
            url: None,
            env: Vec::new(),
            headers: Vec::new(),
            header_env: Vec::new(),
            bearer_token_env: None,
            auth: None,
            allow_stored_credentials: false,
            enabled: true,
            workspace_admission: None,
            startup_timeout_ms: DEFAULT_STARTUP_TIMEOUT_MS,
            operation_timeout_ms: DEFAULT_OPERATION_TIMEOUT_MS,
            restart_limit: DEFAULT_RESTART_LIMIT,
        }
    }
}

impl ServerConfig {
    /// Names a server that has nothing configured but its name.
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// Returns the program a stdio server runs.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidServerConfigError`] when the transport is not stdio, or
    /// when no command is configured, or when the command is empty.
    pub fn stdio_command(&self) -> Result<&str, InvalidServerConfigError> {
        if self.transport != McpTransport::Stdio {
            return Err(InvalidServerConfigError);
        }
        let command = self.command.as_deref().ok_or(InvalidServerConfigError)?;
        if command.is_empty() {
            return Err(InvalidServerConfigError);
        }
        Ok(command)
    }

    /// Whether this server's refusals are answered with a workload
    /// authorization grant instead of by someone signing in.
    #[must_use]
    pub fn uses_workload_grant(&self) -> bool {
        self.auth.as_ref().is_some_and(AuthConfig::uses_workload_grant)
    }

    /// Returns the endpoint a remote server is reached at.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidServerConfigError`] when the transport is stdio, or when no
    /// url is configured, or when the url is empty.
    pub fn remote_url(&self) -> Result<&str, InvalidServerConfigError> {
        if self.transport == McpTransport::Stdio {
            return Err(InvalidServerConfigError);
        }
        let url = self.url.as_deref().ok_or(InvalidServerConfigError)?;
        if url.is_empty() {
            return Err(InvalidServerConfigError);
        }
        Ok(url)
    }
}

pub use trogonai_harness_jsonrpc::{
    InvalidEnvelopeError, validate_response_envelope as validate_jsonrpc_response_envelope,
};

#[cfg(test)]
mod tests;
