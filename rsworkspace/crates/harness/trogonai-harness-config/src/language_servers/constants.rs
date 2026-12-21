use super::Preset;

/// The settings key for configured servers.
pub const LANGUAGE_SERVERS_KEY: &str = "language_servers";

/// The key, in a workspace block of the person's own settings, holding the
/// workspace servers they approved: each name mapped to the fingerprint of the
/// command they approved.
pub const APPROVED_LANGUAGE_SERVERS_KEY: &str = "approved_language_servers";

/// The key, in a workspace block of the person's own settings, listing the
/// workspace servers they declined.
pub const REJECTED_LANGUAGE_SERVERS_KEY: &str = "rejected_language_servers";

/// The settings key for how diagnostics are waited for.
pub const LANGUAGE_SERVER_DIAGNOSTICS_KEY: &str = "language_server_diagnostics";

/// The most servers one file may configure.
pub(crate) const MAX_SERVERS: usize = 32;

pub(crate) const PRESETS: &[Preset] = &[
    Preset {
        name: "rust-analyzer",
        command: "rust-analyzer",
        args: &[],
        extensions: &["rs"],
        root_markers: &["Cargo.toml"],
    },
    Preset {
        name: "typescript-language-server",
        command: "typescript-language-server",
        args: &["--stdio"],
        extensions: &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"],
        root_markers: &["tsconfig.json", "package.json"],
    },
    Preset {
        name: "gopls",
        command: "gopls",
        args: &[],
        extensions: &["go"],
        root_markers: &["go.mod"],
    },
    Preset {
        name: "pyright",
        command: "pyright-langserver",
        args: &["--stdio"],
        extensions: &["py", "pyi"],
        root_markers: &["pyproject.toml", "setup.py", "setup.cfg"],
    },
];

pub(crate) const FIELDS: &[&str] = &[
    "command",
    "args",
    "env",
    "extensions",
    "root_markers",
    "initialization_options",
    "settings",
    "severity",
];
