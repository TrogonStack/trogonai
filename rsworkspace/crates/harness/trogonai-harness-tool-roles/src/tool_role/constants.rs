//! The import names that identify a tool role.

pub(crate) const TOOL_TYPES_IMPORT: &str = "trogonstack:trogonai-tool/types";

pub(crate) const INVOCATION_IMPORT_PREFIX: &str = "trogonstack:trogonai-invocation/";

/// Import prefix that makes a role a `workspace-read-tool`.
pub const WORKSPACE_READ_IMPORT: &str = "trogonstack:trogonai-tool/workspace-read";

/// Import prefix that makes a role a `workspace-mutation-tool`.
pub const WORKSPACE_MUTATE_IMPORT: &str = "trogonstack:trogonai-tool/workspace-mutate";

/// Import prefix that makes a role a `search-tool`.
pub const WORKSPACE_SEARCH_IMPORT: &str = "trogonstack:trogonai-tool/workspace-search";

/// Import prefix that makes a role a `process-tool`.
pub const PROCESS_IMPORT: &str = "trogonstack:trogonai-tool/process";

/// Import prefix that makes a role a `pty-tool`.
pub const PTY_IMPORT: &str = "trogonstack:trogonai-tool/pty";

/// Import prefix that makes a role a `desktop-tool`.
pub const URL_OPENER_IMPORT: &str = "trogonstack:trogonai-tool/url-opener";

/// Import prefix that makes a role an `http-tool`.
pub const HTTP_IMPORT: &str = "wasi:http/";

pub(crate) const HTTP_SUPPORT_IMPORTS: [&str; 2] = ["wasi:clocks/", "wasi:random/"];

pub(crate) const EXECUTION_VALUES_IMPORT: &str = "trogonstack:trogonai-tool/execution-values";

/// Import prefix for `check-tool` declared checks and their receipts.
pub const CHECK_RECEIPTS_IMPORT: &str = "trogonstack:trogonai-tool/check-receipts";
