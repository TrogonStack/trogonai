/// The MCP server's name in a session's `mcpServers`.
pub const MEDIA_TOOL_SERVER: &str = "channel-media";

/// The tool an agent calls with an attachment's media key.
pub const OPEN_ATTACHMENT_TOOL: &str = "open_attachment";

/// The store prefix whose `channel_media_{prefix}` the tool reads.
pub const ENV_CHANNEL_PREFIX: &str = "CHANNEL_PREFIX";

/// The bot account, as `channel.account`, whose files the tool may open: the
/// account of the bridge that opened the session. A media key naming any
/// other account is refused.
pub const ENV_MEDIA_ACCOUNT: &str = "CHANNEL_MEDIA_ACCOUNT";

/// The tool's settings file, by absolute path on the agent's host. A path and
/// not its contents: an agent passes a tool server little of its own
/// environment, and NATS credentials do not belong in a session request.
pub const ENV_MEDIA_CONFIG: &str = "CHANNEL_MEDIA_MCP_CONFIG";
