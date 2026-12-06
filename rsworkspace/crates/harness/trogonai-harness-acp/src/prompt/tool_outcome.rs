//! What a call the turn's own loop could not finish handling is shown as.

use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use trogonai_harness_agent::runtime_deps::{DeferredCompletionPublisher, FailedCallRecorder, RejectedCallRecorder};
use trogonai_harness_agent::tool_contracts::{DeferredToolCompletion, TransportPublicationOutcome};
use trogonai_harness_types::{ToolCall, ToolCallId};

use crate::prompt::context::AcpContext;

/// Where a turn shows a result its own tool loop could not finish handling.
pub struct AcpToolOutcomes<Transport> {
    turn: Rc<RefCell<AcpContext<Transport>>>,
}

impl<Transport> AcpToolOutcomes<Transport> {
    /// Reports for `turn`'s own client.
    #[must_use]
    pub const fn new(turn: Rc<RefCell<AcpContext<Transport>>>) -> Self {
        Self { turn }
    }
}

#[async_trait(?Send)]
impl<Transport> DeferredCompletionPublisher for AcpToolOutcomes<Transport> {
    /// [`Failed`]: TransportPublicationOutcome::Failed
    /// [`Published`]: TransportPublicationOutcome::Published
    async fn publish(&self, completion: &DeferredToolCompletion) -> TransportPublicationOutcome {
        let Ok(tool_call_id) = ToolCallId::new(completion.transport_id.clone()) else {
            return TransportPublicationOutcome::Failed;
        };
        let sent = self.turn.borrow().send_tool_call_completed_with_command_result(
            &tool_call_id,
            Some(&completion.content_text),
            completion.command_result_json.as_deref(),
        );
        match sent {
            Ok(()) => TransportPublicationOutcome::Published,
            Err(_) => TransportPublicationOutcome::Failed,
        }
    }
}

#[async_trait(?Send)]
impl<Transport> RejectedCallRecorder for AcpToolOutcomes<Transport> {
    async fn record(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>) {
        self.turn
            .borrow_mut()
            .record_tool_call_rejected(call, model_output, command_result_json);
    }

    async fn record_denied(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>) {
        self.turn
            .borrow_mut()
            .record_tool_call_denied(call, model_output, command_result_json);
    }
}

#[async_trait(?Send)]
impl<Transport> FailedCallRecorder for AcpToolOutcomes<Transport> {
    async fn record(&self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>) {
        self.turn
            .borrow_mut()
            .record_tool_call_failed(call, model_output, command_result_json);
    }
}

#[cfg(test)]
mod tests;
