//! ACP client half bound to one native Session: collect agent text, never
//! approve tools, and never touch the filesystem.

use std::sync::{Mutex, PoisonError};
use tokio::sync::Notify;
use trogon_peer_context::MAX_MESSAGE_BYTES;

use acp_nats::ClientHandler;
use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, SessionUpdate,
};

/// Collects streamed agent text for one dedicated Session and refuses every
/// permission request. Filesystem, terminal, and elicitation methods stay on
/// the [`ClientHandler`] defaults (`method_not_found`).
pub(super) struct TurnClient {
    session_id: String,
    text: Mutex<Option<String>>,
    pub(super) ready: Notify,
}

impl TurnClient {
    pub(super) fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            text: Mutex::new(None),
            ready: Notify::new(),
        }
    }

    pub(super) fn begin_turn(&self) {
        *self.text.lock().unwrap_or_else(PoisonError::into_inner) = Some(String::new());
    }

    pub(super) fn take_text(&self) -> String {
        self.text
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default()
    }

    pub(super) fn discard(&self) {
        *self.text.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

fn deny_permission(options: &[agent_client_protocol::v1::schema::PermissionOption]) -> RequestPermissionOutcome {
    [PermissionOptionKind::RejectOnce]
        .into_iter()
        .find_map(|kind| options.iter().find(|option| option.kind == kind))
        .map_or(RequestPermissionOutcome::Cancelled, |option| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option.option_id.clone()))
        })
}

#[async_trait::async_trait]
impl ClientHandler for TurnClient {
    fn update_feed_ready(&self) {
        self.ready.notify_one();
    }

    async fn request_permission(
        &self,
        args: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        if args.session_id.to_string() != self.session_id {
            return Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
        }
        Ok(RequestPermissionResponse::new(deny_permission(&args.options)))
    }

    async fn session_notification(&self, args: SessionNotification) -> agent_client_protocol::Result<()> {
        if args.session_id.to_string() != self.session_id {
            return Ok(());
        }
        let SessionUpdate::AgentMessageChunk(chunk) = args.update else {
            return Ok(());
        };
        let ContentBlock::Text(text) = chunk.content else {
            return Ok(());
        };
        let mut buffer = self.text.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(reply) = buffer.as_mut() {
            if text.text.len() > MAX_MESSAGE_BYTES - reply.len() {
                // Never publish a valid-looking prefix of an oversized reply.
                *buffer = None;
            } else {
                reply.push_str(&text.text);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic)]
    use agent_client_protocol::v1::schema::{
        ContentChunk, PermissionOption, PermissionOptionKind, RequestPermissionRequest, SessionUpdate, TextContent,
        ToolCallUpdate, ToolCallUpdateFields,
    };

    use super::*;

    #[tokio::test]
    async fn never_auto_approves_tools() {
        let client = TurnClient::new("session-a");
        let options = vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
        ];
        let response = client
            .request_permission(RequestPermissionRequest::new(
                "session-a",
                ToolCallUpdate::new("tool-1", ToolCallUpdateFields::new()),
                options,
            ))
            .await
            .expect("permission answer");
        match response.outcome {
            RequestPermissionOutcome::Selected(selected) => {
                assert_eq!(selected.option_id.0.as_ref(), "reject");
            }
            other => panic!("expected reject, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn collects_only_the_bound_session_text() {
        let client = TurnClient::new("session-a");
        client.begin_turn();
        client
            .session_notification(SessionNotification::new(
                "session-b",
                SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new("other")))),
            ))
            .await
            .expect("other session");
        client
            .session_notification(SessionNotification::new(
                "session-a",
                SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new("hello")))),
            ))
            .await
            .expect("bound session");
        assert_eq!(client.take_text(), "hello");
    }

    #[tokio::test]
    async fn rejects_the_entire_reply_after_overflow() {
        let client = TurnClient::new("session-a");
        client.begin_turn();
        for part in ["x".repeat(MAX_MESSAGE_BYTES), "y".into(), "suffix".into()] {
            client
                .session_notification(SessionNotification::new(
                    "session-a",
                    SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(part))),
                ))
                .await
                .expect("chunk");
        }
        assert!(client.take_text().is_empty());
    }
}
