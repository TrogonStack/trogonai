use std::future::Future;

use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};

use crate::PeerMcpError;
use crate::team_backend::{TeamChannelBackend, TeamWorkBackend};
use crate::team_scope::TeamProjectScope;
use crate::team_tool_definitions::team_tool;
use crate::team_tool_spec::constants::{CHANNEL_TOOL_NAMES, WORK_TOOL_NAMES};
use crate::team_tools;

/// Host for opt-in Team channel and work tools. `NoTeam` keeps peer defaults unchanged.
pub trait TeamToolHost: Send + Sync + 'static {
    fn channel_enabled(&self) -> bool;
    fn work_enabled(&self) -> bool;

    fn tools(&self) -> Vec<Tool> {
        let mut tools = Vec::new();
        if self.channel_enabled() {
            tools.extend(CHANNEL_TOOL_NAMES.iter().copied().filter_map(team_tool));
        }
        if self.work_enabled() {
            tools.extend(WORK_TOOL_NAMES.iter().copied().filter_map(team_tool));
        }
        tools
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        match name {
            name if CHANNEL_TOOL_NAMES.contains(&name) && self.channel_enabled() => team_tool(name),
            name if WORK_TOOL_NAMES.contains(&name) && self.work_enabled() => team_tool(name),
            _ => None,
        }
    }

    fn invoke(
        &self,
        name: &str,
        request: CallToolRequestParams,
    ) -> impl Future<Output = Result<CallToolResult, PeerMcpError>> + Send;
}

/// Peer-only connector surface: Team tools stay unavailable.
#[derive(Debug, Default)]
pub struct NoTeam;

impl TeamToolHost for NoTeam {
    fn channel_enabled(&self) -> bool {
        false
    }

    fn work_enabled(&self) -> bool {
        false
    }

    async fn invoke(&self, _name: &str, _request: CallToolRequestParams) -> Result<CallToolResult, PeerMcpError> {
        Err(PeerMcpError::UnsupportedTool)
    }
}

/// Opt-in Team tools bound to a trusted Project and Team scope.
pub struct TeamTools<C, W> {
    scope: TeamProjectScope,
    channel: Option<C>,
    work: Option<W>,
}

impl<C, W> TeamTools<C, W> {
    pub fn new(scope: TeamProjectScope, channel: Option<C>, work: Option<W>) -> Self {
        Self { scope, channel, work }
    }
}

impl<C, W> std::fmt::Debug for TeamTools<C, W> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TeamTools")
            .field("scope", &self.scope)
            .field("channel", &self.channel.is_some())
            .field("work", &self.work.is_some())
            .finish()
    }
}

impl<C, W> TeamToolHost for TeamTools<C, W>
where
    C: TeamChannelBackend,
    W: TeamWorkBackend,
{
    fn channel_enabled(&self) -> bool {
        self.channel.is_some()
    }

    fn work_enabled(&self) -> bool {
        self.work.is_some()
    }

    async fn invoke(&self, name: &str, request: CallToolRequestParams) -> Result<CallToolResult, PeerMcpError> {
        match name {
            "team_channel_list" => {
                let backend = self.channel.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::channel_list(backend, &self.scope, request).await
            }
            "team_channel_read" => {
                let backend = self.channel.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::channel_read(backend, &self.scope, request).await
            }
            "team_channel_join" => {
                let backend = self.channel.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::channel_join(backend, &self.scope, request).await
            }
            "team_channel_leave" => {
                let backend = self.channel.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::channel_leave(backend, &self.scope, request).await
            }
            "team_channel_mark_read" => {
                let backend = self.channel.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::channel_mark_read(backend, &self.scope, request).await
            }
            "team_channel_post" => {
                let backend = self.channel.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::channel_post(backend, &self.scope, request).await
            }
            "team_work_list" => {
                let backend = self.work.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::work_list(backend, &self.scope, request).await
            }
            "team_work_get" => {
                let backend = self.work.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::work_get(backend, &self.scope, request).await
            }
            "team_work_claim" => {
                let backend = self.work.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::work_claim(backend, &self.scope, request).await
            }
            "team_work_renew" => {
                let backend = self.work.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::work_renew(backend, &self.scope, request).await
            }
            "team_work_complete" => {
                let backend = self.work.as_ref().ok_or(PeerMcpError::UnsupportedTool)?;
                team_tools::work_complete(backend, &self.scope, request).await
            }
            _ => Err(PeerMcpError::UnsupportedTool),
        }
    }
}
