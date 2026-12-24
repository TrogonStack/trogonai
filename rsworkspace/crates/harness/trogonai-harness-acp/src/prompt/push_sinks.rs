//! Where a turn's plain text and status surfaces reach the client, over ACP.

use async_trait::async_trait;
use trogonai_harness_agent::runtime_deps::{
    CommandOutputSink, DiffBlockSink, HttpFailureSink, NoticeSink, RouteRecoverySink, TextEmission, TextEmitter,
};
use trogonai_harness_agent::tool_presentation::LifecycleDeliveryFailedError;
use trogonai_harness_auth::failure::FailureSnapshot;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_types::recovery::RouteRecoveryStatus;
use trogonai_harness_types::{CredentialSource, HttpStatus, ToolLifecycleId};

use crate::prompt::context::AcpContext;
use crate::prompt::text::strip_ansi;
use crate::wire::{NoticeSeverity, Update};

#[async_trait(?Send)]
impl<Transport> TextEmitter for AcpContext<Transport> {
    async fn observe(&self, event: trogonai_harness_output::session_event::SessionEvent) {
        match event {
            trogonai_harness_output::session_event::SessionEvent::ReasoningChunk { text } => {
                self.push_reasoning_delta(&text);
            }
            other => AcpContext::observe(self, other),
        }
    }

    /// Raw assistant source reaches the client under one assistant message id; rendered
    /// duplicates are suppressed because the client draws the source itself; operational text
    /// uses its own id.
    async fn push_text(&self, emission: TextEmission) {
        let Some(event) = trogonai_harness_agent::session_events::project_text(&emission) else {
            return;
        };
        let (message_id, text) = match emission {
            TextEmission::AssistantStarted => return,
            TextEmission::AssistantSource(text) => (self.assistant_message_id(), text),
            TextEmission::AssistantRendered(_) => return,
            TextEmission::Operational(text) => (self.operational_message_id(), text),
        };
        if text.is_empty() {
            return;
        }
        let _ = self.send_observed_update(
            event,
            super::session_event::Presentation {
                message_id: &message_id,
                ..Default::default()
            },
        );
    }
}

#[async_trait(?Send)]
impl<Transport> NoticeSink for AcpContext<Transport> {
    async fn push_system(&self, text: &str) {
        let message_id = self.operational_message_id();
        let _ = self.send_agent_text(&message_id, text);
    }

    /// A session shows a given context notice once; a repeat is absorbed rather than shown
    /// again. A client that shows ACP v1 Session Notices gets one, which stays out of the
    /// conversation; any other gets the notice as agent text.
    async fn push_context(&self, text: &str) {
        let claimed = self.handles().session.runtime.borrow_mut().claim_context_notice(text);
        if !claimed {
            return;
        }
        if self.handles().connection.borrow().client_notices {
            let _ = self.send(&Update::Notice {
                severity: NoticeSeverity::Info,
                title: &notice_title(text),
            });
        } else {
            self.push_system(text).await;
        }
    }
}

fn notice_title(text: &str) -> String {
    let plain = strip_ansi(text);
    let title = plain
        .strip_prefix(CONTEXT_TAG)
        .unwrap_or(&plain)
        .trim_start_matches(' ');
    if title.is_empty() {
        plain.into_owned()
    } else {
        title.to_owned()
    }
}

mod constants;
use constants::CONTEXT_TAG;

#[async_trait(?Send)]
impl<Transport> DiffBlockSink for AcpContext<Transport> {
    async fn push_diff_block(&self, entry: &DiffEntryPayload) {
        let preview = String::from_utf8_lossy(&entry.preview).into_owned();
        self.push_text(TextEmission::Operational(preview)).await;
    }
}

#[async_trait(?Send)]
impl<Transport> CommandOutputSink for AcpContext<Transport> {
    /// An ACP client is told a command finished through the tool call's own status update, not
    /// a second frame here.
    async fn complete(&self, _lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        Ok(())
    }
}

#[async_trait(?Send)]
impl<Transport> HttpFailureSink for AcpContext<Transport> {
    /// A refusal that reads as an expired credential is shown as one; anything else falls back
    /// to its status code and whatever detail the gateway gave.
    async fn push_http_error(&self, status: HttpStatus, detail: &str, credential: Option<CredentialSource>) {
        let message = FailureSnapshot::from_http(status, credential)
            .map(|failure| failure.render_text())
            .unwrap_or_else(|| {
                if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {detail}")
                }
            });
        let message_id = self.operational_message_id();
        self.observe(trogonai_harness_output::session_event::SessionEvent::Error {
            message: message.clone(),
        });
        let _ = self.send_agent_text(&message_id, &message);
    }
}

#[async_trait(?Send)]
impl<Transport> RouteRecoverySink for AcpContext<Transport> {
    async fn show(&self, status: RouteRecoveryStatus) {
        let _ = self.send_model_recovery_status(&status);
    }

    async fn clear(&self) {
        let _ = self.clear_model_recovery_status();
    }
}

#[cfg(test)]
mod tests;
