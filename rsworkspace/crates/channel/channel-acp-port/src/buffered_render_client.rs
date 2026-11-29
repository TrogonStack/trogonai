#[cfg(test)]
mod tests;

use acp_nats::ClientHandler;
use agent_client_protocol::v1::schema::{
    ContentBlock, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
    SessionUpdate, ToolCallId, ToolCallStatus,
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
    /// Tool calls started and not yet finished, in the order they started,
    /// each with its title.
    running: Vec<(ToolCallId, String)>,
    /// Whether any tool ran, so a turn that acted without writing a word still
    /// answers.
    used_tools: bool,
    /// Whether any tool failed, so that answer does not claim success.
    tool_failed: bool,
}

impl SessionTurn {
    fn progress(&self) -> Option<Progress> {
        let status = self
            .running
            .last()
            .map(|(_, title)| format!("{TOOL_RUNNING_PREFIX}{title}…"));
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
        } else if self.tool_failed {
            Some(TOOLS_FAILED_REPLY.to_string())
        } else if self.used_tools {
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
                turn.tool_failed |= call.status == ToolCallStatus::Failed;
                if !finished(call.status) {
                    turn.running.push((call.tool_call_id, one_line_title(&call.title)));
                }
            }),
            SessionUpdate::ToolCallUpdate(update) => self.existing_turn(session, |turn| {
                let id = &update.tool_call_id;
                turn.tool_failed |= update.fields.status == Some(ToolCallStatus::Failed);
                if update.fields.status.is_some_and(finished) {
                    turn.running.retain(|(running, _)| running != id);
                } else if let Some(title) = update.fields.title {
                    let title = one_line_title(&title);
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
