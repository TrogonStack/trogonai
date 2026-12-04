//! What a turn can say about itself while it is still running.
//!
//! The estimate is never passed off as a count. [`trogonai_harness_types::TokenCount`] carries
//! whether the provider vouched for a number, and every arithmetic path here
//! degrades to an estimate the moment an estimate is involved.

use std::time::{Duration, SystemTime};

use trogonai_harness_gateway::{
    CallOrigin, HttpStatus, ModelPurpose, NetworkCallKind, ProviderOptions, TracedNetworkCall,
};
use trogonai_harness_host::trace::keyless_json_preview;
use trogonai_harness_host::{Clock, TraceContext, Tracer, trace_event};
use trogonai_harness_text::StreamingEstimator;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{
    Attempt, Message, ModelFailureDiagnostic, ProviderCompletion, ProviderUsage, TokenCount, ToolCall, ToolName,
    TurnSummary, TurnTokens, UnixMillis,
};

use crate::checkpoint::{RecoveryRoute, StreamProgress, completion_content_bytes, route_failure_detail};
use crate::recovery::Strategy;
use crate::runtime_deps::RouteRecoveryDecision;
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};

/// What reporting text to the accumulator did to the live count.
///
/// A surface redraws on `Changed` and leaves the display alone otherwise, so
/// text that does not move the estimate does not cost a repaint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenProgressUpdate {
    /// The estimate is where it was.
    Unchanged,
    /// The estimate moved.
    Changed,
    /// There was no request in flight to report against.
    Invalid,
}

/// The three streams of output tokens one gateway call produces.
///
/// They are estimated apart because they arrive apart, and summed because the
/// provider bills them together.
#[derive(Debug, Clone, Copy, Default)]
struct ActiveTokenRequest {
    content: StreamingEstimator,
    reasoning: StreamingEstimator,
    tool_input: StreamingEstimator,
}

impl ActiveTokenRequest {
    fn output_estimate(&self) -> u64 {
        self.content
            .estimate()
            .value()
            .saturating_add(self.reasoning.estimate().value())
            .saturating_add(self.tool_input.estimate().value())
    }
}

/// The running account of one turn.
///
/// A turn can make several gateway calls, and the accumulator lives across all
/// of them: each call opens a request, streams into it, and settles it, while
/// the turn's totals only ever grow.
#[derive(Debug, Clone)]
pub struct TurnSummaryAccumulator {
    turn_started_at: SystemTime,
    thinking: Duration,
    settled: TurnTokens,
    input_reported: bool,
    input_unreported: bool,
    active: Option<ActiveTokenRequest>,
}

impl TurnSummaryAccumulator {
    /// Opens the account for a turn that began then, carrying this prompt.
    ///
    /// A turn submitting no prompt has an input count of exactly zero, which is
    /// the one input count the runtime can state rather than estimate.
    #[must_use]
    pub fn new(turn_started_at: SystemTime, submitted_prompt: &str) -> Self {
        let mut estimator = StreamingEstimator::new();
        estimator.consume(submitted_prompt);
        Self {
            turn_started_at,
            thinking: Duration::ZERO,
            settled: TurnTokens {
                input: if submitted_prompt.is_empty() {
                    TokenCount::Exact(0)
                } else {
                    estimator.estimate()
                },
                output: TokenCount::Exact(0),
            },
            input_reported: false,
            input_unreported: false,
            active: None,
        }
    }

    /// Records a stretch the turn spent waiting for the model to start.
    ///
    /// A stretch that did not happen, or that ended before it began, adds
    /// nothing rather than reading as a negative wait.
    pub fn add_thinking_wait(&mut self, started_at: SystemTime, ended_at: SystemTime) {
        let Ok(waited) = ended_at.duration_since(started_at) else {
            return;
        };
        self.thinking = self.thinking.saturating_add(waited);
    }

    /// Opens a request to stream output into.
    ///
    /// Every request the turn opens is settled before the next one opens, so a
    /// second open with one still in flight is a caller bug rather than a state
    /// this has to represent.
    pub fn prepare_token_request(&mut self) {
        debug_assert!(
            self.active.is_none(),
            "a token request was opened while another was still in flight",
        );
        self.active = Some(ActiveTokenRequest::default());
    }

    /// Folds reasoning text into the live estimate.
    pub fn consume_reasoning(&mut self, text: &str) -> TokenProgressUpdate {
        Self::consume(self.active.as_mut(), text, |active| &mut active.reasoning)
    }

    /// Folds response text into the live estimate.
    pub fn consume_content(&mut self, text: &str) -> TokenProgressUpdate {
        Self::consume(self.active.as_mut(), text, |active| &mut active.content)
    }

    /// Folds streamed tool arguments into the live estimate.
    ///
    /// Tool arguments are output tokens the model is producing right now, so
    /// they count the same way response text does. Without this, a turn that
    /// spends its whole output budget composing one large tool call shows a
    /// frozen count until the provider settles usage.
    pub fn consume_tool_input(&mut self, text: &str) -> TokenProgressUpdate {
        Self::consume(self.active.as_mut(), text, |active| &mut active.tool_input)
    }

    fn consume(
        active: Option<&mut ActiveTokenRequest>,
        text: &str,
        pick: impl FnOnce(&mut ActiveTokenRequest) -> &mut StreamingEstimator,
    ) -> TokenProgressUpdate {
        let Some(active) = active else {
            return TokenProgressUpdate::Invalid;
        };
        let estimator = pick(active);
        let before = estimator.estimate();
        estimator.consume(text);
        if estimator.estimate() == before {
            TokenProgressUpdate::Unchanged
        } else {
            TokenProgressUpdate::Changed
        }
    }

    /// Settles the request in flight against what the provider said it spent.
    ///
    /// A provider that reported nothing leaves the estimate standing, and a
    /// delivery the runtime is not sure completed leaves the count estimated even when
    /// the provider gave a number, because the number may be about a response
    /// the turn never received.
    pub fn reconcile_token_request(&mut self, usage: ProviderUsage, delivery_ambiguous: bool) -> TokenProgressUpdate {
        let before = self.token_progress();
        let Some(active) = self.active.take() else {
            return TokenProgressUpdate::Invalid;
        };
        self.settle_input(usage.input_tokens, delivery_ambiguous);
        let reported = usage.output_tokens;
        self.settle_output(
            reported.unwrap_or_else(|| active.output_estimate()),
            !delivery_ambiguous && reported.is_some(),
        );
        Self::verdict(before, self.token_progress())
    }

    /// Closes the request in flight with nothing from the provider.
    ///
    /// `possibly_sent` is what separates a request that produced nothing from a
    /// request that never left: a call that may have reached the provider is
    /// billed for what it estimated, even when that estimate is zero.
    pub fn finish_token_request_without_usage(&mut self, possibly_sent: bool) -> TokenProgressUpdate {
        let before = self.token_progress();
        let Some(active) = self.active.take() else {
            return TokenProgressUpdate::Unchanged;
        };
        let estimated = active.output_estimate();
        if possibly_sent {
            self.settle_input(None, true);
        }
        if possibly_sent || estimated > 0 {
            self.settle_output(estimated, false);
        }
        Self::verdict(before, self.token_progress())
    }

    /// The turn's totals, including whatever is streaming right now.
    ///
    /// A request in flight makes the output count an estimate no matter what
    /// the settled half knew, because it is not finished being counted.
    #[must_use]
    pub fn token_progress(&self) -> TurnTokens {
        let Some(active) = self.active.as_ref() else {
            return self.settled;
        };
        TurnTokens {
            input: self.settled.input,
            output: self
                .settled
                .output
                .saturating_add(TokenCount::Estimated(active.output_estimate())),
        }
    }

    fn settle_input(&mut self, input: Option<u64>, ambiguous: bool) {
        let Some(input) = input else {
            self.input_unreported = true;
            self.settled.input = TokenCount::Estimated(self.settled.input.value());
            return;
        };
        let reported = if ambiguous {
            TokenCount::Estimated(input)
        } else {
            TokenCount::Exact(input)
        };
        self.settled.input = if self.input_reported || self.input_unreported {
            self.settled.input.saturating_add(reported)
        } else {
            reported
        };
        self.input_reported = true;
    }

    fn settle_output(&mut self, output_tokens: u64, exact: bool) {
        let settled = if exact {
            TokenCount::Exact(output_tokens)
        } else {
            TokenCount::Estimated(output_tokens)
        };
        self.settled.output = self.settled.output.saturating_add(settled);
    }

    fn verdict(before: TurnTokens, after: TurnTokens) -> TokenProgressUpdate {
        if before == after {
            TokenProgressUpdate::Unchanged
        } else {
            TokenProgressUpdate::Changed
        }
    }

    /// Closes the account, as of now.
    #[must_use]
    pub fn finish(&self, clock: &dyn Clock) -> TurnSummary {
        let completed_at = clock.now();
        TurnSummary {
            started_at: UnixMillis::from_system_time(self.turn_started_at),
            completed_at: UnixMillis::from_system_time(completed_at),
            duration: completed_at.duration_since(self.turn_started_at).unwrap_or_default(),
            thinking: self.thinking,
            tokens: self.token_progress(),
        }
    }
}

/// What a gateway said about a request it would not accept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GatewayFailureDiagnostics<'a> {
    /// The schema complaint, when the refusal named a field.
    pub schema: Option<&'a str>,
    /// The shape of the request the runtime sent.
    pub request_shape: Option<&'a str>,
}

impl GatewayFailureDiagnostics<'_> {
    /// Whether the gateway said anything worth keeping.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.schema.is_none() && self.request_shape.is_none()
    }
}

/// One finished gateway call, as the caller knows it.
#[derive(Debug, Clone, Copy)]
pub struct GatewayCall<'a> {
    /// The model the request asked for.
    pub model: &'a str,
    /// When the request went out.
    pub started_at: SystemTime,
    /// The status the host answered.
    pub status: HttpStatus,
    /// How large the response body was.
    pub response_bytes: u64,
    /// What the call spent.
    pub tokens: TurnTokens,
    /// Where in the session it happened.
    pub origin: CallOrigin,
    /// Why the model was asked.
    pub purpose: ModelPurpose,
    /// Why it failed, when it did.
    pub failure: Option<&'a str>,
    /// Why the model stopped generating, when it said.
    pub stop_reason: Option<&'a str>,
    /// What the gateway said about the request it refused.
    pub diagnostics: GatewayFailureDiagnostics<'a>,
}

/// Writes one gateway call down, timing it against the host clock.
///
/// Here the record is returned instead, because the trace it belongs in is owned by a session
/// rather than by the process.
#[must_use]
pub fn gateway_call_metric(clock: &dyn Clock, call: GatewayCall<'_>) -> TracedNetworkCall {
    let duration = clock.now().duration_since(call.started_at).unwrap_or_default();
    let mut traced = TracedNetworkCall::new(NetworkCallKind::Gateway, call.started_at, duration)
        .answered(call.status, call.response_bytes)
        .asking(call.model)
        .spending(call.tokens)
        .from(call.origin)
        .serving(call.purpose);
    if let Some(failure) = call.failure {
        traced = traced.failing(failure);
    }
    if let Some(stop_reason) = call.stop_reason {
        traced = traced.stopping(stop_reason);
    }
    if !call.diagnostics.is_empty() {
        traced = traced.diagnosed(
            call.diagnostics.schema,
            call.diagnostics.request_shape.unwrap_or_default(),
        );
    }
    traced
}

/// The names of the tools a step finished, for a trace line.
#[must_use]
pub fn completed_tool_names_compact(names: &[ToolName]) -> String {
    join_or_none(names.iter().map(ToolName::as_str))
}

/// The kinds of the turns in a history, for a trace line.
#[must_use]
pub fn history_turn_kinds(history: &[HistoryTurn]) -> String {
    join_or_none(history.iter().map(history_turn_kind_name))
}

/// What a history turn is, in one word.
#[must_use]
pub const fn history_turn_kind_name(turn: &HistoryTurn) -> &'static str {
    match turn {
        HistoryTurn::CompactedSummary(_) => "compacted_summary",
        HistoryTurn::Assistant(_) => "assistant",
        HistoryTurn::Interrupted(_) => "interrupted",
    }
}

/// The roles of the messages the runtime is about to send, for a trace line.
#[must_use]
pub fn message_roles(messages: &[Message]) -> String {
    join_or_none(messages.iter().map(|message| message.role().label()))
}

/// Joins with commas, or says so when there is nothing to join.
///
/// An empty list reads as `none` rather than as an empty field, so a trace line
/// never leaves the reader wondering whether the value was missing or empty.
fn join_or_none<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let joined = parts.collect::<Vec<_>>().join(",");
    if joined.is_empty() { "none".to_owned() } else { joined }
}

/// Everything the trace says about a turn that ran out of steps.
///
/// One optional call says that once, and leaves no way for the pair to disagree.
#[derive(Debug, Clone, Copy)]
pub struct StepLimitTrace<'a> {
    /// Which turn and step ran out.
    pub context: TraceContext,
    /// The step it stopped on.
    pub step_index: usize,
    /// The most steps it was allowed.
    pub step_limit: usize,
    /// How many messages the last request carried.
    pub gateway_message_count: usize,
    /// The tools the turn finished before it stopped.
    pub completed_tool_names: &'a [ToolName],
    /// The last call the turn dispatched, when it dispatched one.
    pub last_tool_call: Option<&'a ToolCall>,
}

/// Records a step opening, with how much it is about to send.
pub fn trace_step_begin(
    tracer: &Tracer,
    context: TraceContext,
    step_index: usize,
    step_limit: usize,
    gateway_message_count: usize,
) {
    trace_event!(
        tracer,
        "agent",
        "step_begin",
        context,
        "step_index={step_index} step_limit={step_limit} gateway_messages={gateway_message_count}"
    );
}

/// Records a turn stopping because it had taken every step it was allowed.
pub fn trace_step_limit_reached(tracer: &Tracer, trace: StepLimitTrace<'_>) {
    if !tracer.scope_enabled("agent") {
        return;
    }
    let (name, id) = trace
        .last_tool_call
        .map_or(("none", "none"), |call| (call.name.as_str(), call.id.as_str()));
    trace_event!(
        tracer,
        "agent",
        "step_limit_reached",
        trace.context,
        "step_index={} step_limit={} gateway_messages={} completed_tool_count={} completed_tool_names={} last_tool_call_name={name} last_tool_call_id={id} outcome_kind=step_limit",
        trace.step_index,
        trace.step_limit,
        trace.gateway_message_count,
        trace.completed_tool_names.len(),
        completed_tool_names_compact(trace.completed_tool_names),
    );
}

/// Whether the runtime is going to ask again after a route failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteFailureNext {
    /// The runtime is asking again.
    Retrying,
    /// This attempt was the last one the runtime is making.
    GivingUp,
}

impl RouteFailureNext {
    const fn label(self) -> bool {
        matches!(self, Self::Retrying)
    }
}

/// A request that arrived and came back a failure.
pub struct RouteFailureTrace<'a> {
    /// Which turn and step failed.
    pub context: TraceContext,
    /// The model the person is on.
    pub selected_model: &'a str,
    /// The route the failed request actually went out on.
    pub route: &'a RecoveryRoute,
    /// Which attempt this was, and how many the turn is allowed.
    pub attempt: Attempt,
    /// What came back.
    pub completion: &'a ProviderCompletion,
    /// How far the stream got before it failed.
    pub progress: StreamProgress,
    /// Whether the runtime is asking again.
    pub next: RouteFailureNext,
}

/// Records a route that answered and answered badly.
///
/// The status is 200 because the request itself succeeded: a failure that never
/// reached the provider is a transport failure and is traced as one. A
/// completion that never said why it stopped is not a route failure at all, so
/// there is nothing here to record.
pub fn trace_route_failure(tracer: &Tracer, trace: RouteFailureTrace<'_>) {
    let Some(reason) = trace.completion.finish_reason else {
        return;
    };
    if !tracer.scope_enabled("agent") {
        return;
    }
    let saw_content = trace.progress.text_bytes > 0
        || trace
            .completion
            .content
            .as_ref()
            .is_some_and(|content| !content.is_empty());
    let detail = route_failure_detail(trace.completion);
    let detail = detail.as_ref().map_or("", ModelFailureDiagnostic::as_str);
    trace_event!(
        tracer,
        "agent",
        "route_failure",
        trace.context,
        "selected_model={} route={} fast_mode={} semantic_attempt={}/{} http_status=200 finish_reason={} saw_content={saw_content} saw_tool_start={} retry={} detail={detail}",
        trace.selected_model,
        trace.route.model,
        trace.route.fast_mode,
        trace.attempt.number(),
        trace.attempt.limit(),
        reason.label(),
        trace.progress.saw_tool_start,
        trace.next.label(),
    );
}

/// An attempt that never came back with a turn at all.
pub struct StreamErrorTrace<'a> {
    /// Which turn and step failed.
    pub context: TraceContext,
    /// What went wrong, in the words a person is left with.
    pub diagnostic: &'a ModelFailureDiagnostic,
    /// Whether the person had asked the turn to stop.
    pub cancelled: bool,
    /// Which attempt this was, and how many the turn is allowed.
    pub attempt: Attempt,
    /// How far the answer got before the failure.
    pub progress: StreamProgress,
    /// What the turn is going to do about it.
    pub recovery: Strategy,
    /// Whether asking again would repeat nothing that already happened.
    pub replay_safe: bool,
    /// Whether the turn is about to ask again on its own.
    pub retrying: bool,
}

/// Records a request that failed before any turn came of it.
pub fn trace_stream_error(tracer: &Tracer, trace: StreamErrorTrace<'_>) {
    trace_event!(
        tracer,
        "gateway",
        "stream_error",
        trace.context,
        "err={} cancel_requested={} provider_attempts={}/{} saw_content={} saw_tool_start={} saw_provider_tool_start={} recovery={} replay_safe={} retry={}",
        trace.diagnostic.as_str(),
        trace.cancelled,
        trace.attempt.number(),
        trace.attempt.limit(),
        trace.progress.text_bytes > 0,
        trace.progress.saw_tool_start,
        trace.progress.saw_provider_tool_start,
        trace.recovery.label(),
        trace.replay_safe,
        trace.retrying,
    );
}

/// Records each call the model asked for, with a preview of its arguments.
///
/// The preview drops the keys, because the arguments are text somebody else
/// wrote and the trace is read in a terminal.
pub fn trace_returned_tool_calls(tracer: &Tracer, context: TraceContext, calls: &[ToolCall]) {
    if !tracer.scope_enabled("tool") {
        return;
    }
    for call in calls {
        trace_event!(
            tracer,
            "tool",
            "returned_tool_call",
            context,
            "call_id={} tool_name={} args_bytes={} args_preview={}",
            call.id,
            call.name,
            call.arguments_json.len(),
            keyless_json_preview(&call.arguments_json),
        );
    }
}

/// Records the provider having failed the answer it was in the middle of.
///
/// What the line is read for is whether anything was already committed when the
/// failure landed, which is why it carries the text and the calls rather than
/// only the reason.
pub fn trace_provider_completion_failed(tracer: &Tracer, context: TraceContext, completion: &ProviderCompletion) {
    let Some(finish_reason) = completion.finish_reason else {
        return;
    };
    trace_event!(
        tracer,
        "agent",
        "provider_completion_failed",
        context,
        "finish_reason={} content_bytes={} tool_call_count={}",
        finish_reason.label(),
        completion_content_bytes(completion),
        completion.tool_calls.len(),
    );
}

/// Records what whoever decides routes said about a failure.
pub fn trace_route_recovery_decision(
    tracer: &Tracer,
    context: TraceContext,
    decision: RouteRecoveryDecision,
    replay_safe: bool,
) {
    trace_event!(
        tracer,
        "agent",
        "route_recovery_decision",
        context,
        "decision={} replay_safe={replay_safe}",
        decision.label(),
    );
}

/// Records the turn noticing it was cancelled.
pub fn trace_cancel_observed(tracer: &Tracer, context: TraceContext, active_tool_known: bool) {
    trace_event!(
        tracer,
        "interrupt",
        "cancel_observed",
        context,
        "active_tool_known={active_tool_known}"
    );
}

/// Records what the runtime asked the provider for against what the model supports.
///
/// Each of the two options is reported as selected, as nobody having asked, or
/// as asked for and not available, because a request that quietly drops an
/// option a person configured is the thing this line exists to catch.
pub fn trace_gateway_provider_options(
    tracer: &Tracer,
    context: TraceContext,
    model: &str,
    fast_mode: bool,
    effort: &ReasoningEffort,
    options: &ProviderOptions,
) {
    let reasoning = option_outcome(options.reasoning.is_some(), effort.is_default());
    let fast = option_outcome(options.fast, !fast_mode);
    trace_event!(
        tracer,
        "gateway",
        "provider_options",
        context,
        "model={model} fast_mode={fast_mode} effort={} reasoning={reasoning} fast={fast}",
        effort.label(),
    );
}

/// How an option the runtime could have asked for turned out.
const fn option_outcome(selected: bool, unasked: bool) -> &'static str {
    if selected {
        "selected"
    } else if unasked {
        "default"
    } else {
        "unsupported_or_missing"
    }
}

/// What a tool result is, for the trace line that reports it.
///
/// A failure is a failure whatever else it carried, and past that the kind
/// names the richest thing the result produced.
#[must_use]
pub fn tool_execution_result_kind(result: &ToolExecutionResult) -> &'static str {
    if result.status == ToolExecutionStatus::Failure {
        return "error";
    }
    if result.diff_entry.is_some() {
        return "diff";
    }
    "model_output"
}

#[cfg(test)]
mod tests;
