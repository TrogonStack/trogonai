#[cfg(test)]
mod tests;

use acp_nats::ClientHandler;
use agent_client_protocol::v1::schema::{
    ContentBlock, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
    SessionUpdate, ToolCall, ToolCallId, ToolCallStatus, ToolCallUpdate,
};
use std::collections::HashMap;
use std::sync::Mutex;

use crate::constants::{TOOL_RUNNING_PREFIX, TOOL_TITLE_MAX_CHARS, TOOLS_FAILED_REPLY, TOOLS_ONLY_REPLY};
use tracing::{debug, warn};

/// A chat bridge's ACP client half: receives agent session notifications and
/// keeps, per session, the text streamed so far and the tool calls still
/// running. The bridge shows it while the turn runs ([`snapshot`]) and sends
/// the finished reply when it ends ([`take_buffer`]). `ClientHandler` requires
/// `Sync`, so the sessions sit behind a `Mutex` (no lock is held across an
/// await).
///
/// [`snapshot`]: BufferedRenderClient::snapshot
/// [`take_buffer`]: BufferedRenderClient::take_buffer
pub struct BufferedRenderClient {
    buffers: Mutex<HashMap<String, SessionTurn>>,
}

/// A turn as it stands while it runs: the text written so far, and what the
/// agent is doing right now, kept apart so the text can be shown and closed
/// without the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub text: String,
    /// `Working: {title}…` for the latest tool still running.
    pub status: Option<String>,
}

/// What one session's turn has produced so far.
#[derive(Default)]
struct SessionTurn {
    text: String,
    /// Every tool call this turn announced, in the order they started. Finished
    /// ones stay, so the turn knows it acted, and a later update about one is
    /// not taken for a new call.
    tools: Vec<Tool>,
}

/// One tool call as the agent last described it.
struct Tool {
    id: ToolCallId,
    title: String,
    status: ToolCallStatus,
}

impl Tool {
    /// A finished call stays finished: only another finished status replaces
    /// one, and the agent's last word on whether it failed stands.
    fn update(&mut self, title: Option<&str>, status: Option<ToolCallStatus>) {
        if let Some(title) = title {
            self.title = one_line_title(title);
        }
        if let Some(status) = status
            && (finished(status) || !finished(self.status))
        {
            self.status = status;
        }
    }
}

impl SessionTurn {
    fn tool_mut(&mut self, id: &ToolCallId) -> Option<&mut Tool> {
        self.tools.iter_mut().find(|tool| tool.id == *id)
    }

    fn announce_tool(&mut self, call: ToolCall) {
        match self.tool_mut(&call.tool_call_id) {
            Some(tool) => tool.update(Some(&call.title), Some(call.status)),
            None => self.tools.push(Tool {
                title: one_line_title(&call.title),
                id: call.tool_call_id,
                status: call.status,
            }),
        }
    }

    /// Only a call this turn announced: an agent announces a call before it
    /// updates it, so any other id is an earlier turn's, arriving late.
    fn update_tool(&mut self, update: &ToolCallUpdate) {
        if let Some(tool) = self.tool_mut(&update.tool_call_id) {
            tool.update(update.fields.title.as_deref(), update.fields.status);
        }
    }

    fn progress(&self) -> Option<Progress> {
        let status = self
            .tools
            .iter()
            .rfind(|tool| !finished(tool.status))
            .map(|tool| format!("{TOOL_RUNNING_PREFIX}{}…", tool.title));
        (has_text(&self.text) || status.is_some()).then(|| Progress {
            text: self.text.clone(),
            status,
        })
    }

    /// The finished reply: the text alone, or, for a turn that only used
    /// tools, a word that it finished, and whether a tool failed on the way.
    fn reply(self) -> Option<String> {
        if has_text(&self.text) {
            Some(self.text)
        } else if self.tools.iter().any(|tool| tool.status == ToolCallStatus::Failed) {
            Some(TOOLS_FAILED_REPLY.to_string())
        } else if !self.tools.is_empty() {
            Some(TOOLS_ONLY_REPLY.to_string())
        } else {
            None
        }
    }
}

/// A tool title as one short line: titles come from the agent and can be a
/// whole shell command, which would crowd out the reply it sits under.
fn one_line_title(title: &str) -> String {
    let line = title.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(TOOL_TITLE_MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

impl BufferedRenderClient {
    pub fn new() -> Self {
        Self {
            buffers: Mutex::new(HashMap::new()),
        }
    }

    /// The sessions, recovered if a holder panicked: a turn is only text and
    /// tool titles, and no write to it is left half done.
    fn buffers(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionTurn>> {
        self.buffers.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A prompt is about to run: tool calls reported since the last turn was
    /// taken belong to that one, arriving late, so the new turn starts without
    /// them.
    pub(crate) fn begin_turn(&self, session_id: &str) {
        self.existing_turn(session_id, |turn| turn.tools.clear());
    }

    /// Take a session's finished reply, if it has one. A turn that only used
    /// tools answers [`TOOLS_ONLY_REPLY`].
    pub fn take_buffer(&self, session_id: &str) -> Option<String> {
        self.buffers().remove(session_id).and_then(SessionTurn::reply)
    }

    /// What a session's turn has so far, left in place: its text, and the
    /// tool it is running, if any.
    pub fn snapshot(&self, session_id: &str) -> Option<Progress> {
        self.buffers().get(session_id).and_then(SessionTurn::progress)
    }

    /// Drop whatever a session accumulated without sending it. A released
    /// session can still have text in flight, and none of it belongs to the
    /// conversation that moved on.
    pub fn discard(&self, session_id: &str) {
        self.buffers().remove(session_id);
    }

    fn turn(&self, session_id: &str, update: impl FnOnce(&mut SessionTurn)) {
        update(self.buffers().entry(session_id.to_string()).or_default());
    }

    /// Like [`turn`](Self::turn), for a session already under way only: an
    /// update about a tool that arrives after its turn was taken (a late
    /// "completed") must not leave state behind for the next turn.
    fn existing_turn(&self, session_id: &str, update: impl FnOnce(&mut SessionTurn)) {
        if let Some(turn) = self.buffers().get_mut(session_id) {
            update(turn);
        }
    }
}

/// Whitespace alone is nothing to show or send.
pub(crate) fn has_text(text: &str) -> bool {
    !text.trim().is_empty()
}

fn finished(status: ToolCallStatus) -> bool {
    matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
}

impl Default for BufferedRenderClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl ClientHandler for BufferedRenderClient {
    async fn request_permission(
        &self,
        args: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        // A chat channel has no interactive permission surface yet; refuse
        // rather than silently grant.
        warn!(session_id = %args.session_id, "Agent requested permission; cancelling (no permission UI on this channel)");
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }

    async fn session_notification(&self, args: SessionNotification) -> agent_client_protocol::Result<()> {
        let session = &*args.session_id.0;
        match args.update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = chunk.content {
                    self.turn(session, |turn| turn.text.push_str(&text.text));
                }
            }
            SessionUpdate::ToolCall(call) => self.turn(session, |turn| turn.announce_tool(call)),
            SessionUpdate::ToolCallUpdate(update) => self.existing_turn(session, |turn| turn.update_tool(&update)),
            other => {
                debug!(session_id = %args.session_id, update = ?std::mem::discriminant(&other), "Ignoring a session update the chat does not show");
            }
        }
        Ok(())
    }
}
