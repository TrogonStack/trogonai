/// The settings key that lists approved workspace servers.
pub const ENABLED_SERVERS_KEY: &str = "enabledMcpjsonServers";

/// The settings key that lists rejected workspace servers.
pub const DISABLED_SERVERS_KEY: &str = "disabledMcpjsonServers";

/// The settings key that approves every workspace server at once.
pub const ENABLE_ALL_KEY: &str = "enableAllProjectMcpServers";

pub(super) const MAX_EXPANDED_WORKSPACE_VALUE_BYTES: usize = 1024 * 1024;

pub(super) const MAX_EXPANDED_WORKSPACE_TOTAL_BYTES: usize = 1024 * 1024;

pub(super) const MAX_RENDERED_ENVIRONMENT_NAME_BYTES: usize = 128;

pub(super) const MAX_RENDERED_SERVER_NAME_BYTES: usize = 160;
