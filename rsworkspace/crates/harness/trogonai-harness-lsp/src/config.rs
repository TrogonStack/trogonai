//! Which language servers to run, and how patiently to wait for them.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use trogonai_harness_host::Severity;

/// One configured language server.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerSpec {
    /// The name it is configured and reported under.
    pub name: String,
    /// The program to run.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Environment entries it is started with.
    pub env: Vec<(String, String)>,
    /// The file extensions it handles, without the dot.
    pub extensions: Vec<String>,
    /// Files whose presence marks a project root, such as `Cargo.toml`. The
    /// nearest ancestor holding one is the server's root; without one, the
    /// workspace root is.
    pub root_markers: Vec<String>,
    /// Passed as `initializationOptions`.
    pub initialization_options: Option<Value>,
    /// Answers the server's `workspace/configuration` requests.
    pub settings: Option<Value>,
    /// The least serious diagnostic reported.
    pub min_severity: Severity,
}

impl ServerSpec {
    /// Whether this server handles files with `extension`.
    #[must_use]
    pub fn handles(&self, extension: &str) -> bool {
        self.extensions
            .iter()
            .any(|handled| handled.eq_ignore_ascii_case(extension))
    }
}

/// Everything the client is configured with.
#[derive(Clone, Debug, PartialEq)]
pub struct LspConfig {
    /// The servers, in priority order: a file goes to the first that handles it.
    pub servers: Vec<ServerSpec>,
    /// The workspace roots. A file outside every root is never sent to a server,
    /// and a location a server reports outside every root is dropped.
    pub roots: Vec<PathBuf>,
    /// How long published diagnostics must stop changing before they are taken
    /// as the server's answer.
    pub quiet: Duration,
    /// How long a file's first change may wait for diagnostics on its previous
    /// contents, which is what lets a report say what the change introduced.
    pub baseline_budget: Duration,
    /// How long telling a server about a change may wait for it to start.
    pub change_budget: Duration,
    /// The largest frame read from a server.
    pub max_frame_bytes: usize,
}

impl LspConfig {
    /// A configuration for `servers` under `roots`, with the default waits.
    #[must_use]
    pub fn new(servers: Vec<ServerSpec>, roots: Vec<PathBuf>) -> Self {
        Self {
            servers,
            roots,
            quiet: Duration::from_millis(200),
            baseline_budget: Duration::from_millis(1_500),
            change_budget: Duration::from_millis(500),
            max_frame_bytes: 16 * 1024 * 1024,
        }
    }
}
