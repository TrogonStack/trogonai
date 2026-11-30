//! The contract between a bridge, which offers the media tool to every
//! session it opens, and the tool server the agent runs for it: what the
//! server and its tool are called, and which variables tell it whose files it
//! may open. Here because both sides depend on this crate and must agree.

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
