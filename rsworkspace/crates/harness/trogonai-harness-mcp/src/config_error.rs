//! Why a configured MCP server was not read.

use thiserror::Error;

/// Why a configured MCP server was not read.
///
/// Each answer names the field that has to change, because the person who has
/// to change it is holding a text editor and not a debugger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ConfigError {
    /// The file is not JSON.
    #[error("the MCP configuration is not JSON")]
    InvalidJson,
    /// The document is not an object.
    #[error("the MCP configuration is not an object")]
    RootMustBeObject,
    /// The `mcp` member is not an object of servers.
    #[error("the `mcp` member is not an object")]
    ServersMustBeObject,
    /// One server entry is not an object.
    #[error("the server entry is not an object")]
    ServerMustBeObject,
    /// The `type` is missing a string, or names a transport the runtime does not speak.
    #[error("the server names a transport trogonai does not speak")]
    InvalidType,
    /// A URL-only entry needs an explicit remote transport.
    #[error("a url requires an explicit type: http (streamable HTTP) or sse")]
    MissingTransport,
    /// The `enabled` member is not a boolean.
    #[error("the `enabled` member is not a boolean")]
    InvalidEnabled,
    /// The `required` member is not a boolean.
    #[error("the `required` member is not a boolean")]
    InvalidRequired,
    /// A remote server names no `url`.
    #[error("the remote server names no url")]
    MissingUrl,
    /// The `url` is not somewhere the runtime will talk to a server.
    #[error("the url is not somewhere trogonai will talk to a server")]
    InvalidUrl,
    /// The `startup_timeout_ms` is not a duration a server can start within.
    #[error("the startup timeout is not a duration")]
    InvalidStartupTimeout,
    /// The `operation_timeout_ms` is not a duration a request can finish within.
    #[error("the operation timeout is not a duration")]
    InvalidOperationTimeout,
    /// The `restart_limit` is not a count of restarts.
    #[error("the restart limit is not a count")]
    InvalidRestartLimit,
    /// The `command` and `args` do not describe a program to run.
    #[error("the command does not describe a program to run")]
    InvalidCommand,
    /// No program was named for a stdio server.
    #[error("the stdio server names no command")]
    MissingCommand,
    /// The `environment` is not an object of strings.
    #[error("the environment is not an object of strings")]
    InvalidEnvironment,
    /// A configured header may not be sent as written.
    #[error("the configured headers may not be sent as written")]
    InvalidHeaders,
    /// The `bearer_token_env` does not name an environment variable.
    #[error("the bearer token environment variable is not a name")]
    InvalidBearerEnvironment,
    /// The `oauth` member does not describe how to acquire a credential.
    #[error("the oauth member does not describe how to acquire a credential")]
    InvalidOAuth,
    /// The name is not one a server may be configured under.
    #[error("the server name carries a character a name may not carry")]
    InvalidServerName,
}
