//! The callbacks one agent turn reports its tools, notices and progress through.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use trogonai_harness_agent::assistant_stream::TurnProgressSink;
use trogonai_harness_agent::gateway_step::NetworkJournal;
use trogonai_harness_agent::runtime_deps::{
    CommandOutputSink, DiffBlockSink, FullDetailRecordPublisher, HttpFailureSink, InteractiveNoticeSink, NoticeSink,
    PermissionFeedbackPublisher, RouteRecoverySink,
};
use trogonai_harness_agent::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use trogonai_harness_gateway::{ModelPurpose, NetworkCallKind, TracedNetworkCall};
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_text::DiffEntryPayload;
use trogonai_harness_types::{
    CredentialSource, HttpStatus, NoticeTone, RouteRecoveryStatus, SemanticNotice, ToolLifecycleEvent, ToolLifecycleId,
    TurnPhaseUpdate, TurnTokens,
};

use crate::rendering::Rendering;
use crate::rendering::feedback::{MAX_NOTICE_BYTES, MAX_STATUS_BYTES, line, now, operational};

mod constants;
use constants::{MAX_PENDING_PHASES, MAX_PENDING_RECORDS};

/// What the turn's `Send` reporters left for the terminal to draw.
#[derive(Default)]
pub(crate) struct Mailbox(Mutex<Pending>);

#[derive(Default)]
struct Pending {
    phases: Vec<TurnPhaseUpdate>,
    tokens: Option<TurnTokens>,
    records: Vec<SemanticNotice>,
}

impl Mailbox {
    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Draws what is waiting, or drops it once the turn is cancelled.
    pub(crate) fn drain(&self, rendering: &mut Rendering, cancelled: bool) {
        let pending = std::mem::take(&mut *self.pending());
        if cancelled {
            return;
        }
        for phase in pending.phases {
            rendering.advance_phase(phase);
        }
        if let Some(tokens) = pending.tokens {
            rendering.advance_tokens(tokens);
        }
        for record in pending.records {
            rendering.hold_detail(record);
        }
    }
}

#[async_trait]
impl TurnProgressSink for Mailbox {
    async fn phase(&self, update: TurnPhaseUpdate) {
        let mut pending = self.pending();
        if pending.phases.len() >= MAX_PENDING_PHASES {
            pending.phases.remove(0);
        }
        pending.phases.push(update);
    }

    async fn token_update(&self, tokens: TurnTokens) {
        self.pending().tokens = Some(tokens);
    }
}

impl NetworkJournal for Mailbox {
    fn record(&self, call: TracedNetworkCall) {
        // The agent's own requests already arrive as full-detail records.
        if call.kind() == NetworkCallKind::Gateway && call.purpose() == Some(ModelPurpose::Agent) {
            return;
        }
        let record = side_call_record(&call);
        let mut pending = self.pending();
        if pending.records.len() >= MAX_PENDING_RECORDS {
            pending.records.remove(0);
        }
        pending.records.push(record);
    }
}

fn side_call_record(call: &TracedNetworkCall) -> SemanticNotice {
    let purpose = match (call.purpose(), call.kind()) {
        (Some(purpose), _) => purpose.label(),
        (None, NetworkCallKind::Gateway) => "gateway",
        (None, NetworkCallKind::WebSearch) => "web_search",
        (None, NetworkCallKind::WebFetchTarget) => "web_fetch",
    };
    let mut body = format!("{purpose} · {}ms", call.duration().as_millis());
    let model = call.model().text();
    if !model.is_empty() {
        body.push_str(&format!(" · model: {model}"));
    }
    if let Some(status) = call.status() {
        body.push_str(&format!(" · HTTP {}", status.code()));
    }
    if call.is_retry() {
        body.push_str(&format!(" · attempt: {}", call.attempt()));
    }
    let tone = if call.is_error() {
        if let Some(failure) = call.failure() {
            body.push_str(&format!("\nfailed: {}", failure.text()));
        }
        NoticeTone::Warning
    } else {
        NoticeTone::Neutral
    };
    SemanticNotice::new("network", tone, body).only_in_full()
}

/// Where one agent turn is shown.
pub(super) struct TurnFeedback<'a> {
    rendering: &'a RefCell<Rendering>,
    clock: &'a dyn Clock,
    cancel: CancelToken,
    mailbox: Arc<Mailbox>,
    commands: RefCell<HashSet<ToolLifecycleId>>,
}

impl<'a> TurnFeedback<'a> {
    pub(super) fn new(
        rendering: &'a RefCell<Rendering>,
        clock: &'a dyn Clock,
        cancel: CancelToken,
        mailbox: Arc<Mailbox>,
    ) -> Self {
        Self {
            rendering,
            clock,
            cancel,
            mailbox,
            commands: RefCell::default(),
        }
    }

    pub(super) fn mailbox(&self) -> &Mailbox {
        &self.mailbox
    }

    fn draw(&self, effect: impl FnOnce(&mut Rendering)) {
        let mut rendering = self.rendering.borrow_mut();
        let cancelled = self.cancel.is_cancelled();
        self.mailbox.drain(&mut rendering, cancelled);
        if !cancelled {
            effect(&mut rendering);
        }
    }

    pub(super) fn drain(&self) {
        self.mailbox
            .drain(&mut self.rendering.borrow_mut(), self.cancel.is_cancelled());
    }

    /// Remembers that `id` ran a command, so its result is drawn as output.
    pub(super) fn ran_command(&self, id: ToolLifecycleId) {
        self.commands.borrow_mut().insert(id);
    }

    /// Says that the call whose row `id` opened has been allowed to run.
    pub(super) fn started(&self, id: &ToolLifecycleId, text: String) {
        if self.rendering.borrow().transcript.tool_activity_record(id).is_none() {
            return;
        }
        let _ = self.push(ToolLifecycleEvent::Progress { id: id.clone(), text });
    }

    pub(super) fn assistant(&self, text: &str) {
        self.draw(|rendering| {
            rendering.transcript.stream_assistant_chunk(text.as_bytes());
        });
    }

    pub(super) fn operational(&self, text: &str) {
        self.draw(|rendering| {
            let shown = operational(text, MAX_NOTICE_BYTES);
            rendering.transcript.write_transcript(shown.as_bytes(), true);
        });
    }
}

fn notice(topic: &str, tone: NoticeTone, text: &str) -> SemanticNotice {
    SemanticNotice::new(topic, tone, text.trim_matches('\n'))
}

#[async_trait(?Send)]
impl NoticeSink for TurnFeedback<'_> {
    async fn push_system(&self, text: &str) {
        self.draw(|rendering| rendering.show_notice(notice("system", NoticeTone::Neutral, text)));
    }

    async fn push_context(&self, text: &str) {
        self.draw(|rendering| rendering.show_notice(notice("context", NoticeTone::Neutral, text)));
    }
}

#[async_trait(?Send)]
impl HttpFailureSink for TurnFeedback<'_> {
    async fn push_http_error(&self, status: HttpStatus, detail: &str, _credential: Option<CredentialSource>) {
        let detail = line(detail, MAX_STATUS_BYTES);
        let body = if detail.is_empty() {
            format!("request failed: HTTP {}", status.code())
        } else {
            format!("request failed: HTTP {}: {detail}", status.code())
        };
        self.draw(|rendering| rendering.show_notice(SemanticNotice::new("provider", NoticeTone::Error, body)));
    }
}

#[async_trait(?Send)]
impl RouteRecoverySink for TurnFeedback<'_> {
    async fn show(&self, status: RouteRecoveryStatus) {
        let at = now(self.clock);
        self.draw(|rendering| rendering.show_recovery(status, at));
    }

    async fn clear(&self) {
        self.rendering.borrow_mut().clear_recovery();
    }
}

impl ToolLifecycleSink for TurnFeedback<'_> {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        let ran_command = match &event {
            ToolLifecycleEvent::Terminal(finished) => self.commands.borrow_mut().remove(&finished.id),
            _ => false,
        };
        let cancelled = self.cancel.is_cancelled();
        let mut rendering = self.rendering.borrow_mut();
        self.mailbox.drain(&mut rendering, cancelled);
        rendering
            .apply_tool_lifecycle(event, ran_command, cancelled)
            .map_err(|_| LifecycleDeliveryFailedError)
    }
}

#[async_trait(?Send)]
impl PermissionFeedbackPublisher for TurnFeedback<'_> {
    async fn push_user_feedback(&self, text: &str) {
        self.draw(|rendering| rendering.show_notice(notice("feedback", NoticeTone::Information, text)));
    }
}

#[async_trait(?Send)]
impl DiffBlockSink for TurnFeedback<'_> {
    async fn push_diff_block(&self, entry: &DiffEntryPayload) {
        self.draw(|rendering| rendering.show_diff(entry));
    }
}

#[async_trait(?Send)]
impl CommandOutputSink for TurnFeedback<'_> {
    async fn complete(&self, lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        self.rendering
            .borrow_mut()
            .complete_command_output(&lifecycle)
            .map_err(|_| LifecycleDeliveryFailedError)
    }
}

#[async_trait(?Send)]
impl InteractiveNoticeSink for TurnFeedback<'_> {
    async fn push_interactive(&self, notice: &SemanticNotice) {
        self.draw(|rendering| rendering.show_notice(notice.clone()));
    }
}

#[async_trait(?Send)]
impl FullDetailRecordPublisher for TurnFeedback<'_> {
    async fn push_full_detail_record(&self, notice: SemanticNotice) {
        self.draw(|rendering| rendering.hold_detail(notice));
    }
}

#[cfg(test)]
mod tests;
