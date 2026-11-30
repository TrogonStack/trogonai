#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use agent_client_protocol::v1::schema::{EnvVariable, McpServer, McpServerStdio};
use trogon_channel::ChannelAccount;
use trogon_channel::media_tool::{ENV_CHANNEL_PREFIX, ENV_MEDIA_ACCOUNT, ENV_MEDIA_CONFIG, MEDIA_TOOL_SERVER};

use crate::constants::ENV_MEDIA_COMMAND;

/// The media tool server a bridge offers its sessions: where the agent's host
/// keeps the `channel-media-mcp` binary (`CHANNEL_MEDIA_MCP_COMMAND`) and the
/// settings file it reads NATS from (`CHANNEL_MEDIA_MCP_CONFIG`). Neither is
/// read here, and the agent launches the server from a directory of its own,
/// so a relative path is refused at boot rather than at the first session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTool {
    command: PathBuf,
    /// Text, because that is how it travels to the tool.
    config: String,
}

#[derive(Debug, thiserror::Error)]
pub enum MediaToolError {
    #[error("{ENV_MEDIA_COMMAND} must be an absolute path, got {0:?}")]
    Command(PathBuf),
    #[error("{ENV_MEDIA_CONFIG} must be an absolute path, got {0:?}")]
    Config(String),
    #[error("{ENV_MEDIA_COMMAND} is set without {ENV_MEDIA_CONFIG}, so the tool could not reach NATS")]
    MissingConfig,
}

impl MediaTool {
    pub fn new(command: impl Into<PathBuf>, config: impl Into<String>) -> Result<Self, MediaToolError> {
        let (command, config) = (command.into(), config.into());
        if !command.is_absolute() {
            return Err(MediaToolError::Command(command));
        }
        if !Path::new(&config).is_absolute() {
            return Err(MediaToolError::Config(config));
        }
        Ok(Self { command, config })
    }

    /// The server as one session's `mcpServers` names it. It is told which
    /// store, whose files and where its settings are, and nothing else: an
    /// agent need not pass its own environment on, and NATS credentials stay in
    /// the file rather than travel in a session request.
    pub fn server(&self, channel_prefix: &str, account: &ChannelAccount) -> McpServer {
        McpServer::Stdio(McpServerStdio::new(MEDIA_TOOL_SERVER, self.command.clone()).env(vec![
            EnvVariable::new(ENV_CHANNEL_PREFIX, channel_prefix),
            EnvVariable::new(ENV_MEDIA_ACCOUNT, account.to_string()),
            EnvVariable::new(ENV_MEDIA_CONFIG, self.config.as_str()),
        ]))
    }
}
