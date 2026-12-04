//! The words this agent uses for a turn, its tool calls and its notices, and
//! what it knows about who a tool call belongs to, before any protocol
//! revision has spelled them.
//!
//! Each revision's module owns the strings these go by on its wire. They live
//! here, outside any one revision, because session and turn code decides them
//! without knowing which revision the connection settled on.

use trogonai_harness_types::ToolCallId;

/// Why a turn stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished what it was saying.
    EndTurn,
    /// The model filled the output allowance.
    MaxOutputTokens,
    /// The turn used up the steps it was allowed.
    MaxModelTurns,
    /// The model declined.
    Refused,
    /// Somebody stopped it.
    Cancelled,
}

/// What a tool call is doing, in the vocabulary the client draws icons from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallKind {
    /// Looking at something.
    Read,
    /// Changing something.
    Edit,
    /// Removing something.
    Delete,
    /// Putting something somewhere else.
    Move,
    /// Looking for something.
    Search,
    /// Running something.
    Execute,
    /// Working something out.
    Think,
    /// Getting something from elsewhere.
    Fetch,
    /// None of the above.
    Other,
}

/// Where a tool call has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallStatus {
    /// Announced, not started.
    Pending,
    /// Running.
    InProgress,
    /// Finished, and it worked.
    Completed,
    /// Finished, and it did not.
    Failed,
}

/// How much a session notice asks of the person reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeSeverity {
    /// Worth knowing; nothing to act on.
    Info,
}

/// The MCP server and the tool's own name on that server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolIdentity {
    /// The MCP server that publishes the tool.
    pub server: String,
    /// The tool's name on its server, before the runtime exposes it to the model.
    pub tool: String,
}

/// Host-facing identity of a tool call, sent as `_meta.trogonai.toolCall` so a
/// client never has to match on tool names to tell native, internal, and MCP
/// calls apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCallMeta {
    /// The runtime's own discovery or bookkeeping step, which a host may hide.
    pub internal: bool,
    /// The MCP server and tool, for a call this agent dispatched to one.
    pub mcp: Option<McpToolIdentity>,
    /// The delegating call, for a call a child session made on its behalf.
    pub parent_tool_call_id: Option<ToolCallId>,
}

impl ToolCallMeta {
    /// A call to one of the runtime's own tools, flagged internal when `internal` is
    /// one of its own discovery or bookkeeping steps.
    #[must_use]
    pub fn native(internal: bool) -> Self {
        Self {
            internal,
            mcp: None,
            parent_tool_call_id: None,
        }
    }

    /// A call this agent dispatched to an MCP server's own tool.
    #[must_use]
    pub fn mcp(server: String, tool: String) -> Self {
        Self {
            internal: false,
            mcp: Some(McpToolIdentity { server, tool }),
            parent_tool_call_id: None,
        }
    }

    /// The same call, made by a child session that `parent` delegated to.
    ///
    /// A child's call is announced in its root's session, where nothing else
    /// separates it from the root's own calls.
    #[must_use]
    pub fn delegated_by(mut self, parent: ToolCallId) -> Self {
        self.parent_tool_call_id = Some(parent);
        self
    }
}
