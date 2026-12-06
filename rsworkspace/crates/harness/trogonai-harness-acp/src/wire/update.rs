//! What this agent tells a client about a session, before any protocol
//! revision has shaped it.
//!
//! Session and turn code says what happened with an [`Update`]; the revision
//! the connection settled on decides the bytes. Building a revision's JSON at
//! the place the thing happened is what made every such place assume there
//! was only one revision.

use trogonai_harness_types::RouteRecoveryStatus;

use super::{NoticeSeverity, SlashCommand, ToolCallKind, ToolCallMeta, ToolCallStatus};

/// One thing a client is told about a session.
#[derive(Debug, Clone, Copy)]
pub enum Update<'a> {
    /// A piece of what the model is saying.
    AgentMessageChunk {
        /// The message the piece belongs to.
        message_id: &'a str,
        /// The piece.
        text: &'a str,
    },
    /// A piece of what the model is thinking.
    AgentThoughtChunk {
        /// The thought the piece belongs to. Version 1 does not send it.
        message_id: &'a str,
        /// The piece.
        text: &'a str,
    },
    /// A piece of what the person said, echoed back.
    UserMessageChunk {
        /// The message the piece belongs to.
        message_id: &'a str,
        /// The piece.
        text: &'a str,
    },
    /// Something shown to the person that is never part of the history.
    Notice {
        /// How much it asks of the person.
        severity: NoticeSeverity,
        /// What it says.
        title: &'a str,
    },
    /// A tool call the client has not been told about yet.
    ToolCallAnnounced {
        /// The call.
        tool_call_id: &'a str,
        /// The tool's name as the client knows it.
        name: &'a str,
        /// What the call is doing, in words.
        title: &'a str,
        /// What the call is doing, as a category.
        kind: ToolCallKind,
        /// Where the call has got to.
        status: ToolCallStatus,
        /// The arguments, when they can be shown.
        raw_input: Option<&'a serde_json::Value>,
        /// What kind of tool it is and who delegated it.
        meta: &'a ToolCallMeta,
    },
    /// Where an announced tool call has got to.
    ToolCallChanged {
        /// The call.
        tool_call_id: &'a str,
        /// Where it has got to.
        status: ToolCallStatus,
        /// What it produced so far.
        content_text: Option<&'a str>,
        /// The structured record of a command it ran, as JSON.
        command_result_json: Option<&'a str>,
    },
    /// The slash commands the session now has.
    AvailableCommands {
        /// The commands.
        commands: &'a [SlashCommand],
    },
    /// The session's title and when it last changed.
    SessionInfo {
        /// The title.
        title: &'a str,
        /// When it last changed, as an ISO 8601 instant.
        updated_at: &'a str,
    },
    /// How much of the context window the session has used.
    Usage {
        /// Tokens used.
        used: u64,
        /// Tokens the window holds.
        size: u64,
    },
    /// Where the turn stands with its provider route; `None` clears it.
    ModelRecovery {
        /// The route's state, when the turn is stuck on it.
        status: Option<&'a RouteRecoveryStatus>,
        /// Whether the session can be picked up again after a restart.
        durable: bool,
    },
}
