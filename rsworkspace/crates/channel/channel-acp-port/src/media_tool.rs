#[cfg(test)]
mod tests;

use std::path::PathBuf;

use agent_client_protocol::v1::schema::{EnvVariable, McpServer, McpServerStdio};
use trogon_channel::ChannelAccount;
use trogon_channel::media_tool::{ENV_CHANNEL_PREFIX, ENV_MEDIA_ACCOUNT, MEDIA_TOOL_SERVER};

/// The media tool server a bridge offers its sessions
/// (`CHANNEL_MEDIA_MCP_COMMAND`): where the agent finds the `channel-media-mcp`
/// binary. ACP launches stdio servers by absolute path, so a relative one is
/// refused at boot rather than by the agent at the first session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTool {
    command: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("CHANNEL_MEDIA_MCP_COMMAND must be an absolute path, got {0:?}")]
pub struct MediaToolError(PathBuf);

impl MediaTool {
    pub fn new(command: impl Into<PathBuf>) -> Result<Self, MediaToolError> {
        let command = command.into();
        if command.is_absolute() {
            Ok(Self { command })
        } else {
            Err(MediaToolError(command))
        }
    }

    /// The server as one session's `mcpServers` names it. It is told which
    /// store and whose files, and nothing else: NATS and its credentials come
    /// from the agent's own environment, so none travel in a session request.
    pub fn server(&self, channel_prefix: &str, account: &ChannelAccount) -> McpServer {
        McpServer::Stdio(McpServerStdio::new(MEDIA_TOOL_SERVER, self.command.clone()).env(vec![
            EnvVariable::new(ENV_CHANNEL_PREFIX, channel_prefix),
            EnvVariable::new(ENV_MEDIA_ACCOUNT, account.to_string()),
        ]))
    }
}
