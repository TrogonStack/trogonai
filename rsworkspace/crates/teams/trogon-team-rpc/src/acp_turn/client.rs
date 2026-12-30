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
/// permission request. Only a turn with an open review or post window can
/// answer that window's fixed form. The two windows never share a slot.
/// Filesystem and terminal methods remain disabled.
pub(super) struct TurnClient {
    session_id: String,
    text: Mutex<Option<String>>,
    pub(super) ready: Notify,
    pub(super) review: super::form_slot::ReviewSlot,
    pub(super) post: super::form_slot::PostSlot,
}

impl TurnClient {
    pub(super) fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            text: Mutex::new(None),
            ready: Notify::new(),
            review: super::form_slot::ReviewSlot::default(),
            post: super::form_slot::PostSlot::default(),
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
    options
        .iter()
        .find(|option| option.kind == PermissionOptionKind::RejectOnce)
        // A reply carries only the ID. Any duplicate could select another action.
        .filter(|reject| {
            !reject.option_id.0.trim().is_empty()
                && options
                    .iter()
                    .filter(|candidate| candidate.option_id == reject.option_id)
                    .count()
                    == 1
        })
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

    async fn elicitation_create(
        &self,
        args: agent_client_protocol::v1::schema::CreateElicitationRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::CreateElicitationResponse> {
        if args
            .meta
            .as_ref()
            .is_some_and(|meta| meta.contains_key(super::constants::META_POST_NONCE))
        {
            self.post.answer(&args, &self.session_id).await
        } else {
            self.review.answer(&args, &self.session_id).await
        }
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
mod tests;
