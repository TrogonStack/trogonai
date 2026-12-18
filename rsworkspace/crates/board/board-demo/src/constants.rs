//! The demo's fixed values.

use std::time::Duration;

/// The channel the demo's task goes to and its worker takes tasks from.
pub const CHANNEL: &str = "agents";

/// The model id the agent is configured with.
pub const MODEL: &str = "demo/scripted";
/// The workspace file the model reads when it can.
pub const NOTES_FILE: &str = "NOTES.md";
/// What prefixes a run's nonce in the task text.
pub const NONCE_PREFIX: &str = "demo-run-";
/// What prefixes the codename in the notes file.
pub const CODENAME_LABEL: &str = "codename: ";

/// How often the demo looks at the task while it runs.
pub const POLL: Duration = Duration::from_millis(500);
/// How many lines of a failed child's log the demo prints.
pub const LOG_TAIL_LINES: usize = 80;
/// How long a stopped child has to exit before it is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(5);

/// Variables that carry credentials or reach the developer's agents, beyond
/// those [`SECRET_SUFFIXES`] already catch (`GH_TOKEN`, `AWS_SESSION_TOKEN`, ...).
pub const CREDENTIAL_VARS: &[&str] = &[
    "SSH_AUTH_SOCK",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_CONFIG_GLOBAL",
    "AWS_ACCESS_KEY_ID",
    "GPG_AGENT_INFO",
];

/// Suffixes that mark a variable as a secret.
pub const SECRET_SUFFIXES: &[&str] = &["_API_KEY", "_TOKEN", "_SECRET", "_PASSWORD", "_KEY"];

/// Files and directories under the real home the agent may not read.
pub const CREDENTIAL_PATHS: &[&str] = &[
    ".ssh",
    ".config/gh",
    ".gitconfig",
    ".git-credentials",
    ".netrc",
    ".aws",
    ".docker",
    ".gnupg",
    ".trogonai-agent",
];

/// The Seatbelt profiler on macOS.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Settings only a production gateway has. When one is set, this process is
/// probably running with a deployment's environment.
pub const PRODUCTION_SETTINGS: &[&str] = &[
    "BOARD_TENANT",
    "BOARD_OIDC_ISSUER",
    "BOARD_SPICEDB_ENDPOINT",
    "BOARD_NATS_CREDS",
];

/// The shortest static token `board-dev` accepts.
pub const MIN_TOKEN_LEN: usize = 16;
