#[cfg(test)]
mod tests;

use acp_nats::ClientHandler;
use agent_client_protocol::v1::schema::{
    ContentBlock, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
    SessionUpdate, ToolCallStatus,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::constants::{TOOL_RUNNING_PREFIX, TOOLS_ONLY_REPLY};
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
    buffers: Mutex<HashMap<String, Turn>>,
}

/// What one session's turn has produced so far.
#[derive(Default)]
struct Turn {
    text: String,
    /// Tool calls started and not yet finished, in the order they started,
    /// each with its title.
    running: Vec<(Arc<str>, String)>,
    /// Whether any tool ran, so a turn that acted without writing a word still
    /// answers.
    used_tools: bool,
}

impl Turn {
    /// The turn as the user should see it while it runs: the text so far, and
    /// below it what the agent is doing right now.
    fn view(&self) -> Option<String> {
        let status = self
            .running
            .last()
            .map(|(_, title)| format!("{TOOL_RUNNING_PREFIX}{title}…"));
        match (has_text(&self.text), status) {
            (true, Some(status)) => Some(format!("{}\n\n{status}", self.text.trim_end())),
            (true, None) => Some(self.text.clone()),
            (false, status) => status,
        }
    }

    /// The finished reply: the text alone, or, for a turn that only used
    /// tools, a word that it is done.
    fn reply(self) -> Option<String> {
        if has_text(&self.text) {
            Some(self.text)
        } else if self.used_tools {
            Some(TOOLS_ONLY_REPLY.to_string())
        } else {
            None
        }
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
    fn buffers(&self) -> std::sync::MutexGuard<'_, HashMap<String, Turn>> {
        self.buffers.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Take a session's finished reply, if it has one. A turn that only used
    /// tools answers [`TOOLS_ONLY_REPLY`].
    pub fn take_buffer(&self, session_id: &str) -> Option<String> {
        self.buffers().remove(session_id).and_then(Turn::reply)
    }

    /// What a session's turn shows so far, left in place: its text, and the
    /// tool it is running, if any.
    pub fn snapshot(&self, session_id: &str) -> Option<String> {
        self.buffers().get(session_id).and_then(Turn::view)
    }

    /// Drop whatever a session accumulated without sending it. A released
    /// session can still have text in flight, and none of it belongs to the
    /// conversation that moved on.
    pub fn discard(&self, session_id: &str) {
        self.buffers().remove(session_id);
    }

    fn turn(&self, session_id: &str, update: impl FnOnce(&mut Turn)) {
        update(self.buffers().entry(session_id.to_string()).or_default());
    }
}

/// Whitespace alone is nothing to show or send.
fn has_text(text: &str) -> bool {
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
            SessionUpdate::ToolCall(call) => self.turn(session, |turn| {
                turn.used_tools = true;
                if !finished(call.status) {
                    turn.running.push((call.tool_call_id.0, call.title));
                }
            }),
            SessionUpdate::ToolCallUpdate(update) => self.turn(session, |turn| {
                turn.used_tools = true;
                let id = &update.tool_call_id.0;
                if update.fields.status.is_some_and(finished) {
                    turn.running.retain(|(running, _)| running != id);
                } else if let Some(title) = update.fields.title {
                    match turn.running.iter_mut().find(|(running, _)| running == id) {
                        Some((_, current)) => *current = title,
                        None => turn.running.push((id.clone(), title)),
                    }
                }
            }),
            other => {
                debug!(session_id = %args.session_id, update = ?std::mem::discriminant(&other), "Ignoring a session update the chat does not show");
            }
        }
        Ok(())
    }
}
