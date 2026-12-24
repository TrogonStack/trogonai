//! Where one step's calls are written down, and where in the session they
//! happened.
//!
//! The loop's own model calls are journaled by the gateway step. A permission
//! review goes through a reviewer shared by every turn on the connection, and
//! a tool is registered once per process and may be served from a component,
//! so neither can hold the session's journal. Each reports what it did, and
//! the step that asked writes it down through this, and reports it as a span
//! when the turn reports anything.

use trogonai_harness_contracts::provider::ProviderError;
use trogonai_harness_gateway::{CallOrigin, HttpStatus, ModelPurpose, NetworkCallKind, TracedNetworkCall};
use trogonai_harness_host::{Clock, TraceContext};
use trogonai_harness_permissions::review_calls::{ReviewCall, ReviewCallJournal, ReviewCallOutcome};
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::tokens::{TokenCount, TurnTokens};
use trogonai_harness_types::web::{ToolNetworkCall, ToolNetworkCallKind};

use crate::gateway_step::{ModelCallFacts, NetworkJournal, ReportedCall, TurnAccounting, model_call_metric};
use crate::tool_contracts::ToolExecutionResult;
use crate::turn_telemetry::{ModelCallTelemetry, TurnTelemetry};

/// A session's call journal, placed at one turn and step.
#[derive(Clone, Copy)]
pub struct StepJournal<'a> {
    journal: Option<&'a dyn NetworkJournal>,
    telemetry: Option<&'a TurnTelemetry>,
    clock: &'a dyn Clock,
    origin: CallOrigin,
}

impl<'a> StepJournal<'a> {
    /// Writes into `journal` as calls made at `origin`.
    #[must_use]
    pub const fn new(journal: &'a dyn NetworkJournal, clock: &'a dyn Clock, origin: CallOrigin) -> Self {
        Self {
            journal: Some(journal),
            telemetry: None,
            clock,
            origin,
        }
    }

    /// Also reports each model request as a span of `turn`.
    #[must_use]
    pub const fn reported_to(mut self, turn: &'a TurnTelemetry) -> Self {
        self.telemetry = Some(turn);
        self
    }

    /// Writes down every request the tool call `call` reported sending,
    /// failed ones included, and reports each as a span under that call.
    ///
    /// A request a model answered counts as a model call made for the search.
    /// A page served from the cache sent nothing, so the tool reported nothing.
    pub fn record_tool_calls(self, call: &ToolCallId, execution: &ToolExecutionResult) {
        for sent in &execution.network_calls {
            if let Some(turn) = self.telemetry {
                turn.network_call(call, sent, self.context());
            }
            if let Some(journal) = self.journal {
                journal.record(self.traced(sent));
            }
        }
    }

    /// Where a span reported from this step sits.
    fn context(self) -> TraceContext {
        let mut context = TraceContext::new();
        if let Some(turn) = self.origin.turn {
            context = context.with_turn(turn);
        }
        if let Some(step) = self.origin.step {
            context = context.with_step(step);
        }
        if let Some(subagent) = self.origin.subagent {
            context = context.with_subagent(subagent);
        }
        context
    }

    fn traced(self, sent: &ToolNetworkCall) -> TracedNetworkCall {
        let kind = match sent.kind {
            ToolNetworkCallKind::WebSearch => NetworkCallKind::WebSearch,
            ToolNetworkCallKind::WebFetch => NetworkCallKind::WebFetchTarget,
        };
        let mut call = TracedNetworkCall::new(kind, sent.started_at, sent.duration).from(self.origin);
        if let Some(status) = sent.status {
            call = call.answered(HttpStatus::new(status), sent.response_bytes);
        }
        if let Some(model) = sent.model.as_deref() {
            call = call.asking(model).serving(ModelPurpose::WebSearch);
        }
        if let Some(usage) = sent.usage {
            call = call.searching(usage.web_search_requests).spending(TurnTokens {
                input: TokenCount::Exact(usage.input_tokens),
                output: TokenCount::Exact(usage.output_tokens),
            });
        }
        if let Some(reason) = sent.stop_reason.as_deref() {
            call = call.stopping(reason);
        }
        if let Some(failure) = sent.failure.as_deref() {
            call = call.failing(failure);
        }
        call
    }
}

impl<'a> TurnAccounting<'a> {
    /// The journal this step's calls are written into and reported from,
    /// placed where the accounting stands, when anything reads them back.
    #[must_use]
    pub fn journal(&self) -> Option<StepJournal<'a>> {
        if self.network.is_none() && self.telemetry.is_none() {
            return None;
        }
        Some(StepJournal {
            journal: self.network,
            telemetry: self.telemetry,
            clock: self.clock,
            origin: self.origin,
        })
    }
}

impl ReviewCallJournal for StepJournal<'_> {
    fn record(&self, call: ReviewCall<'_>) {
        let ended = match call.outcome {
            ReviewCallOutcome::Answered(completion) => Ok(completion),
            ReviewCallOutcome::Failed(error) => Err(error),
            ReviewCallOutcome::Abandoned => Err(&ProviderError::Cancelled),
        };
        if let Some(turn) = self.telemetry {
            let unanswered = ProviderCompletion::default();
            let (completion, error) = match ended {
                Ok(completion) => (completion, None),
                Err(error) => (&unanswered, Some(error)),
            };
            ReportedCall {
                telemetry: ModelCallTelemetry {
                    turn,
                    context: self.context(),
                    provider: None,
                },
                clock: self.clock,
                purpose: ModelPurpose::PermissionReview,
                attempt: call.attempt,
                model: call.model.as_str(),
            }
            .finished(call.started_at, None, completion, error);
        }
        let Some(journal) = self.journal else {
            return;
        };
        journal.record(
            model_call_metric(
                self.clock,
                ModelCallFacts {
                    model: call.model.as_str(),
                    origin: self.origin,
                    purpose: ModelPurpose::PermissionReview,
                    started_at: call.started_at,
                },
                ended,
            )
            .nth_attempt(call.attempt),
        );
    }
}

#[cfg(test)]
mod tests;
