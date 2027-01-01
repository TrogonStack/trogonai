//! One gateway attempt, accounted for.

use std::borrow::Cow;
use std::num::NonZeroU32;

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use trogonai_harness_contracts::provider::{
    Delivery, DynamicFunctionTool, NetworkFailure, NetworkFailureCause, ToolChoice, VisionMode,
};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_contracts::{ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_gateway::retry::{failure_after_output, names_missing_model, settle_missing_model};
use trogonai_harness_gateway::{CallOrigin, HttpStatus, TracedNetworkCall};
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_types::completion::{Disposition, ProviderCompletion, ProviderFailureCause};
use trogonai_harness_types::memory::{StoredOutput, ToolResultMemory};
use trogonai_harness_types::{FinishReason, Message, ModelFailureDiagnostic, TokenCount, ToolName, TurnTokens};

use crate::checkpoint::{
    StreamProgress, effective_recovery_tool_evidence, is_retryable_model_status, provider_failure_replay_safe,
};
use crate::failure_diagnostic::{http_failure_diagnostic, provider_completion_diagnostic};
use crate::finalization::PromptOutcome;
use crate::observation::{ModelEnd, ModelPurpose, Observation};
use crate::provider_stream_failure::is_oversized_request;
use crate::recovery::{
    AttemptState, Decision, Delivery as RecoveryDelivery, Evidence, FailureCause, OutputEvidence, Progress,
    RetryPacing, Strategy, ToolEvidence, decide,
};
use crate::route_status::default_recovery_diagnostic_text;
use crate::telemetry::{GatewayCall, GatewayFailureDiagnostics, gateway_call_metric};
use crate::tool_contracts::{SelectedDynamicTool, ToolExecutionResult};
use crate::turn_telemetry::{FinishedModelCall, ModelCallTelemetry, TurnTelemetry};
use trogonai_harness_mcp::runtime::DefinitionSnapshot;
use trogonai_harness_types::McpToolBinding;

pub use crate::constants::PAYLOAD_TOO_LARGE;
use crate::constants::{MISSING_PROVIDER_FINISH, TOOL_IMAGES_NOT_SENT_NOTICE, UNEXPECTED_TOOL_CALL};
use std::fmt::Write as _;
use trogonai_harness_telemetry::ModelCallFailure;

/// Whatever watches a stream while it is still arriving.
///
/// They are one seam here, because no caller has ever wanted a subset of them, and because the
/// agent's own watcher has to await what it does with a chunk while the image inspector does
/// not.
#[async_trait(?Send)]
pub trait StreamObserver {
    /// Takes one event that arrived before the turn settled.
    async fn observe(&mut self, event: StreamEvent);
}

/// A watcher that has nothing to await.
pub struct Watching<F>(pub F);

#[async_trait(?Send)]
impl<F: FnMut(StreamEvent)> StreamObserver for Watching<F> {
    async fn observe(&mut self, event: StreamEvent) {
        (self.0)(event);
    }
}

/// A gateway attempt that settled.
#[derive(Debug)]
pub struct SettledTurn {
    /// The status the attempt settled at.
    pub status: HttpStatus,
    /// What the provider produced.
    pub completion: ProviderCompletion,
    /// The attempt as the network trace will hold it.
    pub metric: TracedNetworkCall,
}

/// Where a settled attempt's [`TracedNetworkCall`] is written for `/trace`.
pub trait NetworkJournal: Send + Sync {
    /// Records one network call.
    fn record(&self, call: TracedNetworkCall);
}

/// A gateway attempt that did not settle into a turn.
#[derive(Debug, thiserror::Error)]
pub enum AttemptFailureError {
    /// The caller asked to stop before the request went out.
    ///
    /// Nothing is recorded, because nothing happened: no call reached the
    /// trace.
    #[error("cancelled before the request went out")]
    Cancelled,
    /// The provider refused the request or never answered it.
    #[error("{error}")]
    Provider {
        /// What the provider said.
        #[source]
        error: ProviderError,
        /// The attempt as the network trace will hold it.
        metric: Box<TracedNetworkCall>,
    },
}

/// Former name of [`AttemptFailureError`].
pub type AttemptFailure = AttemptFailureError;

/// What a failed attempt says about whether it was served.
///
/// Here every one of them is a [`ProviderError`], and this is the seam that sorts them back
/// out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settlement {
    /// The gateway answered, and its answer was no.
    Refused(HttpStatus),
    /// The request never left, so nothing was billed for it.
    Unbilled,
    /// The request may have been served under an identity the runtime will never see.
    Ambiguous,
}

impl Settlement {
    pub(crate) fn of(error: &ProviderError) -> Self {
        match error {
            ProviderError::Unauthorized(_) => Self::Refused(HttpStatus::new(401)),
            ProviderError::BadRequest(_) => Self::Refused(HttpStatus::new(400)),
            ProviderError::QuotaExhausted | ProviderError::RateLimited { .. } => Self::Refused(HttpStatus::new(429)),
            ProviderError::Upstream { status, .. } => Self::Refused(HttpStatus::new(*status)),
            ProviderError::Transport { failure, .. } => {
                if failure.is_retry_safe() {
                    Self::Unbilled
                } else {
                    Self::Ambiguous
                }
            }
            // A malformed answer is still an answer, and a stream dropped
            // partway had already been served. Both were paid for.
            ProviderError::OutcomeUnknown(_) | ProviderError::Malformed(_) | ProviderError::Cancelled => {
                Self::Ambiguous
            }
        }
    }

    pub(crate) const fn status(self) -> HttpStatus {
        match self {
            Self::Refused(status) => status,
            Self::Unbilled | Self::Ambiguous => HttpStatus::new(0),
        }
    }
}

/// Everything an attempt needs to account for itself.
///
/// Those are the ones that group.
pub struct GatewayStep<'a> {
    /// The clock the attempt is timed against.
    pub clock: &'a dyn Clock,
    /// The model the request asks for.
    pub model: &'a str,
    /// Where in the session the call happens.
    pub origin: CallOrigin,
    /// Whether the caller has asked to stop.
    pub cancel: &'a CancelToken,
    /// Whether steering has asked this one call to stop while the turn goes on.
    pub interrupt: Option<&'a CancelToken>,
    /// Where the call is reported as a span, when the turn reports anything.
    pub telemetry: Option<ModelCallTelemetry<'a>>,
    /// Why the call is made. The trace records it whether or not anyone observes.
    pub purpose: ModelPurpose,
    /// Who is told about the call, when anyone is told.
    pub observation: Option<&'a Observation>,
    /// Where the call is written down, when anything reads it back.
    pub network: Option<&'a dyn NetworkJournal>,
    /// Which request for this one call it is; a retry is a later attempt of
    /// the same call, not another call.
    pub attempt: NonZeroU32,
}

/// What an attempt is accounted against, held across more than one attempt.
///
/// A [`GatewayStep`] is spent by the one attempt it describes. A caller that may
/// ask more than once, because a batch retries or a turn continues, holds this
/// instead and mints a step per attempt.
pub struct TurnAccounting<'a> {
    /// The clock the attempts are timed against.
    pub clock: &'a dyn Clock,
    /// Where in the session the calls happen.
    pub origin: CallOrigin,
    /// Whether the caller has asked to stop.
    pub cancel: &'a CancelToken,
    /// Who is told about the calls, when anyone is told.
    pub observation: Option<&'a Observation>,
    /// Where the calls are reported as spans, when anything reports them.
    pub telemetry: Option<&'a TurnTelemetry>,
    /// Where every call is written down, failed ones included, when anything
    /// reads them back.
    pub network: Option<&'a dyn NetworkJournal>,
}

impl TurnAccounting<'_> {
    /// One attempt, asking `model`.
    pub fn step<'step>(&'step mut self, model: &'step str) -> GatewayStep<'step> {
        GatewayStep {
            clock: self.clock,
            model,
            origin: self.origin,
            cancel: self.cancel,
            interrupt: None,
            purpose: ModelPurpose::Agent,
            observation: self.observation,
            telemetry: self.telemetry.map(ModelCallTelemetry::agent),
            network: self.network,
            attempt: NonZeroU32::MIN,
        }
    }
}

/// Asks the provider for a turn and writes down what came of it.
///
/// Events are handed to `observe` as they arrive rather than collected, so a
/// surface can show the answer being written. The turn itself is the provider's
/// own settled completion.
///
/// # Errors
///
/// [`AttemptFailureError`] when the caller cancelled first, or when the provider
/// refused or never answered.
pub async fn stream_gateway_completion(
    provider: &dyn StreamProvider,
    request: ProviderRequest,
    step: GatewayStep<'_>,
    observe: &mut dyn StreamObserver,
) -> Result<SettledTurn, AttemptFailureError> {
    if step.cancel.is_cancelled() || step.interrupt.is_some_and(CancelToken::is_cancelled) {
        return Err(AttemptFailureError::Cancelled);
    }

    let started_at = step.clock.now();

    let call = step
        .observation
        .map(|observation| observation.begin_model(step.purpose, step.model));
    // Only a step that reports a span reads the clock for it, so a turn
    // without telemetry asks its clock exactly what it asked before.
    let mut timed = FirstOutput {
        inner: observe,
        clock: step.telemetry.is_some().then_some(step.clock),
        at: None,
    };
    let outcome = drive(provider, request, step.cancel, step.interrupt, &mut timed)
        .await
        .map_err(settled_refusal)
        .and_then(quota_refused_in_stream);
    let first_output_at = timed.at;
    let error = match outcome {
        Ok(completion) => {
            report_model_call(&step, started_at, first_output_at, &completion, None);
            if let Some(call) = call {
                call.end(ModelEnd::Completed {
                    finish_reason: completion.finish_reason,
                    usage: completion.usage,
                    tool_call_ids: completion
                        .tool_calls
                        .iter()
                        .map(|tool_call| tool_call.id.clone())
                        .collect(),
                });
            }
            let metric = metric_for(&step, started_at, Ok(&completion));
            journal(&step, &metric);
            return Ok(SettledTurn {
                status: HttpStatus::new(200),
                completion,
                metric,
            });
        }
        Err(error) => error,
    };
    if let Some(call) = call {
        call.end(match error {
            ProviderError::Cancelled => ModelEnd::Cancelled,
            _ => ModelEnd::Failed {
                reason: failure_label(&error),
            },
        });
    }

    let refused = ProviderCompletion::default();
    report_model_call(&step, started_at, first_output_at, &refused, Some(&error));
    let metric = metric_for(&step, started_at, Err(&error));
    journal(&step, &metric);

    Err(AttemptFailureError::Provider {
        error,
        metric: Box::new(metric),
    })
}

/// A stream the provider ended on a spend cap is the same refusal as a 429
/// quota body, so it settles as that error and the turn ends the same way
/// whichever way the refusal arrived.
pub(crate) fn quota_refused_in_stream(completion: ProviderCompletion) -> Result<ProviderCompletion, ProviderError> {
    if completion.provider_failure_cause == Some(ProviderFailureCause::QuotaExhausted) {
        Err(ProviderError::QuotaExhausted)
    } else {
        Ok(completion)
    }
}

/// Gives every provider's refusal the shape the turn's recovery reads.
fn settled_refusal(error: ProviderError) -> ProviderError {
    match settle_missing_model(error) {
        ProviderError::BadRequest(message) if is_oversized_request(&message) => ProviderError::Upstream {
            status: PAYLOAD_TOO_LARGE.code(),
            message,
        },
        error => error,
    }
}

/// Drives one provider stream to its settled completion.
///
/// A stream that ends without saying it finished is a truncated response, not an
/// empty turn, and is reported as malformed rather than settled.
async fn drive(
    provider: &dyn StreamProvider,
    request: ProviderRequest,
    cancel: &CancelToken,
    interrupt: Option<&CancelToken>,
    observe: &mut dyn StreamObserver,
) -> Result<ProviderCompletion, ProviderError> {
    let request = provider.stream(request);
    futures_util::pin_mut!(request);
    let cancelled = stopped(cancel, interrupt);
    futures_util::pin_mut!(cancelled);
    let mut stream = match select(request, cancelled).await {
        Either::Left((result, _)) => result?,
        Either::Right(((), _)) => return Err(ProviderError::Cancelled),
    };
    let mut answered = false;
    loop {
        if cancel.is_cancelled() || interrupt.is_some_and(CancelToken::is_cancelled) {
            return Err(ProviderError::Cancelled);
        }
        let next = stream.next();
        futures_util::pin_mut!(next);
        let cancelled = stopped(cancel, interrupt);
        futures_util::pin_mut!(cancelled);
        let event = match select(next, cancelled).await {
            Either::Left((event, _)) => event,
            Either::Right(((), _)) => return Err(ProviderError::Cancelled),
        };
        let Some(event) = event else {
            break;
        };
        match event {
            Ok(StreamEvent::Finished(completion)) => return Ok(*completion),
            Ok(other) => {
                answered = true;
                observe.observe(other).await;
            }
            Err(ProviderError::Transport { message, failure }) if answered => {
                return Err(ProviderError::Transport {
                    message,
                    failure: failure_after_output(failure),
                });
            }
            Err(error) => return Err(error),
        }
    }
    Err(ProviderError::Malformed(
        "stream ended before the turn completed".into(),
    ))
}

async fn stopped(cancel: &CancelToken, interrupt: Option<&CancelToken>) {
    match interrupt {
        Some(interrupt) => {
            let cancelled = cancel.cancelled();
            futures_util::pin_mut!(cancelled);
            let interrupted = interrupt.cancelled();
            futures_util::pin_mut!(interrupted);
            select(cancelled, interrupted).await;
        }
        None => cancel.cancelled().await,
    }
}

/// Watches a stream on behalf of another watcher, noting when output first arrived.
///
/// The time to first output is the latency a person feels, and only the stream
/// itself knows it; the settled completion does not say.
struct FirstOutput<'o> {
    inner: &'o mut dyn StreamObserver,
    clock: Option<&'o dyn Clock>,
    at: Option<std::time::SystemTime>,
}

#[async_trait(?Send)]
impl StreamObserver for FirstOutput<'_> {
    async fn observe(&mut self, event: StreamEvent) {
        if let Some(clock) = self.clock
            && self.at.is_none()
            && matches!(
                event,
                StreamEvent::Content(_) | StreamEvent::Reasoning(_) | StreamEvent::ToolCallStarted { .. }
            )
        {
            self.at = Some(clock.now());
        }
        self.inner.observe(event).await;
    }
}

/// Reports one finished request as a span, when the step reports anything.
fn report_model_call(
    step: &GatewayStep<'_>,
    started_at: std::time::SystemTime,
    first_output_at: Option<std::time::SystemTime>,
    completion: &ProviderCompletion,
    error: Option<&ProviderError>,
) {
    let Some(telemetry) = step.telemetry else {
        return;
    };
    ReportedCall {
        telemetry,
        clock: step.clock,
        purpose: step.purpose,
        attempt: step.attempt,
        model: step.model,
    }
    .finished(started_at, first_output_at, completion, error);
}

/// A model request made outside a gateway step, such as a permission review,
/// and where its span is reported.
pub(crate) struct ReportedCall<'a> {
    pub telemetry: ModelCallTelemetry<'a>,
    pub clock: &'a dyn Clock,
    pub purpose: ModelPurpose,
    pub attempt: NonZeroU32,
    pub model: &'a str,
}

impl ReportedCall<'_> {
    /// Reports the request as ended now, answered with `completion` or failed
    /// with `error`.
    pub(crate) fn finished(
        self,
        started_at: std::time::SystemTime,
        first_output_at: Option<std::time::SystemTime>,
        completion: &ProviderCompletion,
        error: Option<&ProviderError>,
    ) {
        let duration = self.clock.now().duration_since(started_at).unwrap_or_default();
        let served = completion.served_provider.as_ref().map(|served| served.as_str());
        self.telemetry.turn.model_call(FinishedModelCall {
            context: self.telemetry.context,
            purpose: self.purpose,
            attempt: self.attempt,
            provider: served.or(self.telemetry.provider),
            model: self.model,
            started_at,
            duration,
            first_output_at,
            response_id: completion.generation_id.as_ref().map(|id| id.as_str().to_owned()),
            usage: completion.usage.is_reported().then_some(completion.usage),
            finish_reason: error
                .is_none()
                .then(|| completion.finish_reason.map(|reason| reason.label()))
                .flatten(),
            failure: error.map(model_call_failure),
        });
    }
}

const fn model_call_failure(error: &ProviderError) -> trogonai_harness_telemetry::ModelCallFailure {
    match error {
        ProviderError::QuotaExhausted => ModelCallFailure::QuotaExhausted,
        ProviderError::Unauthorized(_) => ModelCallFailure::Unauthorized,
        ProviderError::RateLimited { .. } => ModelCallFailure::RateLimited,
        ProviderError::BadRequest(_) => ModelCallFailure::BadRequest,
        ProviderError::Upstream { .. } => ModelCallFailure::Upstream,
        ProviderError::Transport { .. } | ProviderError::OutcomeUnknown(_) => ModelCallFailure::Transport,
        ProviderError::Malformed(_) => ModelCallFailure::Malformed,
        ProviderError::Cancelled => ModelCallFailure::Cancelled,
    }
}

/// Writes down a call the provider saw or may have seen. A call stopped before
/// it went out never reaches here, so it is not counted.
fn journal(step: &GatewayStep<'_>, metric: &TracedNetworkCall) {
    if let Some(network) = step.network {
        network.record(metric.clone().nth_attempt(step.attempt));
    }
}

fn metric_for(
    step: &GatewayStep<'_>,
    started_at: std::time::SystemTime,
    ended: Result<&ProviderCompletion, &ProviderError>,
) -> TracedNetworkCall {
    model_call_metric(
        step.clock,
        ModelCallFacts {
            model: step.model,
            origin: step.origin,
            purpose: step.purpose,
            started_at,
        },
        ended,
    )
}

/// What is known about a model call before it is answered.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelCallFacts<'a> {
    pub(crate) model: &'a str,
    pub(crate) origin: CallOrigin,
    pub(crate) purpose: ModelPurpose,
    pub(crate) started_at: std::time::SystemTime,
}

/// The trace record for one model call, answered or failed.
///
/// A failure records no answer and the status its settlement implies, so every
/// caller reports the same error the same way.
pub(crate) fn model_call_metric(
    clock: &dyn Clock,
    facts: ModelCallFacts<'_>,
    ended: Result<&ProviderCompletion, &ProviderError>,
) -> TracedNetworkCall {
    let unanswered = ProviderCompletion::default();
    let (status, completion, error) = match ended {
        Ok(completion) => (HttpStatus::new(200), completion, None),
        Err(error) => (Settlement::of(error).status(), &unanswered, Some(error)),
    };
    let failure = error.map(failure_label);
    let stop_reason = status.is_ok().then(|| {
        completion
            .finish_reason
            .map_or(MISSING_PROVIDER_FINISH, |reason| reason.label())
    });
    gateway_call_metric(
        clock,
        GatewayCall {
            model: facts.model,
            started_at: facts.started_at,
            status,
            response_bytes: response_bytes(completion),
            tokens: reported_tokens(completion),
            origin: facts.origin,
            purpose: facts.purpose,
            failure,
            stop_reason,
            diagnostics: GatewayFailureDiagnostics::default(),
        },
    )
}

const fn failure_label(error: &ProviderError) -> &'static str {
    match error {
        ProviderError::QuotaExhausted => "quota_exhausted",
        ProviderError::Unauthorized(_) => "unauthorized",
        ProviderError::RateLimited { .. } => "rate_limited",
        ProviderError::BadRequest(_) => "bad_request",
        ProviderError::Upstream { .. } => "upstream",
        ProviderError::Transport { .. } => "transport",
        ProviderError::OutcomeUnknown(_) => "outcome_unknown",
        ProviderError::Malformed(_) => "malformed",
        ProviderError::Cancelled => "cancelled",
    }
}

/// How much the provider sent back, as the trace counts it.
fn response_bytes(completion: &ProviderCompletion) -> u64 {
    let content = completion.content.as_ref().map_or(0, String::len);
    let calls: usize = completion
        .tool_calls
        .iter()
        .map(|call| {
            call.id.as_str().len()
                + call.name.as_str().len()
                + call.arguments_json.len()
                + call.provider_result().map_or(0, str::len)
        })
        .sum();
    (content + calls) as u64
}

/// What the provider said the turn spent, and nothing it did not say.
fn reported_tokens(completion: &ProviderCompletion) -> TurnTokens {
    TurnTokens {
        input: completion
            .usage
            .input_tokens
            .map_or_else(|| TokenCount::Estimated(0), TokenCount::Exact),
        output: completion
            .usage
            .output_tokens
            .map_or_else(|| TokenCount::Estimated(0), TokenCount::Exact),
    }
}

/// Says what the runtime knows about a prompt the gateway refused for being too large.
///
/// A 413 tells the person nothing they can act on, so the model that was asked
/// and whatever limits are actually known for it are appended. A limit nobody
/// published is left out rather than guessed at, because a wrong ceiling is
/// worse than none.
#[must_use]
pub fn payload_refusal_detail<'a>(
    status: HttpStatus,
    detail: &'a str,
    model: &str,
    capabilities: &Capabilities,
) -> Cow<'a, str> {
    if status != PAYLOAD_TOO_LARGE {
        return Cow::Borrowed(detail);
    }

    let mut out = String::new();
    if !detail.is_empty() {
        let _ = write!(out, "{detail}\n\n");
    }
    let _ = write!(out, "prompt_too_long=true\nmodel={model}\n");
    if let Some(context_window) = capabilities.context_window() {
        let _ = writeln!(out, "context_window_tokens={context_window}");
    }
    if let Some(max_output_tokens) = capabilities.max_output_tokens() {
        let _ = writeln!(out, "max_output_tokens={max_output_tokens}");
    }
    out.push_str(
        "Provider rejected the prompt as too large. Latest local tool evidence remains in session history/result handles; no local tool actions were replayed.",
    );
    Cow::Owned(out)
}

/// Projects tool-result messages for a provider that does not take image bytes.
///
/// When the model cannot see images, inline tool images are stripped and a
/// notice is prepended so the model knows they existed. Canonical history is
/// untouched; the returned slice is what the request carries.
#[must_use]
pub fn project_tool_image_messages(
    messages: &[Message],
    supports_images: bool,
    text_limit: usize,
) -> Cow<'_, [Message]> {
    if supports_images {
        return Cow::Borrowed(messages);
    }
    let has_images = messages
        .iter()
        .any(|message| message.memory().is_some_and(ToolResultMemory::has_images));
    if !has_images {
        return Cow::Borrowed(messages);
    }

    let mut projected = messages.to_vec();
    for message in &mut projected {
        let Message::ToolResult { content, memory, .. } = message else {
            continue;
        };
        let Some(memory) = memory.as_mut() else {
            continue;
        };
        if !memory.has_images() {
            continue;
        }

        let notice_len = TOOL_IMAGES_NOT_SENT_NOTICE.len().min(text_limit);
        let notice = &TOOL_IMAGES_NOT_SENT_NOTICE[..notice_len];
        let keep = prefix_by_bytes(content, text_limit.saturating_sub(notice_len)).len();
        let content_truncated = keep < content.len();
        *memory = memory_for_text_only_gateway(memory, content_truncated);
        *content = format!("{notice}{}", &content[..keep]);
    }
    Cow::Owned(projected)
}

fn memory_for_text_only_gateway(memory: &ToolResultMemory, content_truncated: bool) -> ToolResultMemory {
    let mut rebuilt = match memory.output() {
        StoredOutput::Inline => ToolResultMemory::inline(
            memory.output_bytes(),
            memory.stored_output_bytes(),
            memory.was_truncated() || content_truncated,
        ),
        StoredOutput::OutOfLine { handle, preview } => ToolResultMemory::inline(
            memory.output_bytes(),
            memory.stored_output_bytes(),
            memory.was_truncated() || content_truncated,
        )
        .stored(handle, preview),
    };
    if let Some(coverage) = memory.coverage() {
        rebuilt = rebuilt.covering(coverage);
    }
    if let Some(committed) = memory.committed_file() {
        rebuilt = rebuilt.committing(committed.clone());
    }
    if let Some(replay) = memory.command_output_replay() {
        rebuilt = rebuilt.replayable(replay.clone());
    }
    if let Some(process) = memory.command_process() {
        rebuilt = rebuilt.ending(process);
    }
    if let Some(terminal) = memory.terminal_action() {
        rebuilt = rebuilt.terminating(terminal);
    }
    if let Some(handle) = memory.image_handle() {
        rebuilt = rebuilt.saving_images(handle);
    }
    rebuilt
}

/// A dynamic tool schema did not name what the call said it selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the selected dynamic tool schema is invalid")]
pub struct InvalidDynamicToolSchemaError;

/// The dynamic tools a turn has resolved, in the order it resolved them.
///
/// Here the pair is the element, so they cannot come apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectedDynamicTools {
    selected: Vec<SelectedDynamicTool>,
}

impl SelectedDynamicTools {
    /// A turn that has resolved nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { selected: Vec::new() }
    }

    /// Records whatever dynamic tool a finished call resolved to.
    ///
    /// A tool already recorded keeps its place and takes the newer schema and
    /// binding: the same tool resolving twice in a turn is one advertisement,
    /// not two, and the later resolution is the definition the server serves
    /// now. Schema validation is the job of [`Self::record_selected_dynamic_tools`].
    pub fn record(&mut self, execution: &ToolExecutionResult) {
        for name in &execution.retired_dynamic_tool_names {
            self.selected.retain(|tool| tool.name != *name);
        }
        let Some(selected) = &execution.selected_dynamic_tool else {
            return;
        };
        if let Some(held) = self.selected.iter_mut().find(|held| held.name == selected.name) {
            held.schema_json.clone_from(&selected.schema_json);
            held.mcp_binding = selected.mcp_binding;
            return;
        }
        self.selected.push(selected.clone());
    }

    /// Retires, replaces, and appends dynamic tools from one finished call.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidDynamicToolSchemaError`] when a selected schema does not
    /// match the tool it names.
    pub fn record_selected_dynamic_tools(
        &mut self,
        execution: &ToolExecutionResult,
    ) -> Result<(), InvalidDynamicToolSchemaError> {
        for name in &execution.retired_dynamic_tool_names {
            self.selected.retain(|tool| tool.name != *name);
        }
        if let Some(selected) = &execution.selected_dynamic_tool {
            record_selected_dynamic_tool(self, selected)?;
        }
        Ok(())
    }

    /// What has been resolved so far.
    #[must_use]
    pub fn as_slice(&self) -> &[SelectedDynamicTool] {
        &self.selected
    }

    /// Whether nothing has been resolved.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    /// How many distinct tools have been resolved.
    #[must_use]
    pub fn len(&self) -> usize {
        self.selected.len()
    }
}

/// Validates and records one selected dynamic tool.
///
/// # Errors
///
/// Returns [`InvalidDynamicToolSchemaError`] when the schema is not an object with
/// matching `name`, `description`, and object `inputSchema` fields.
pub fn record_selected_dynamic_tool(
    tools: &mut SelectedDynamicTools,
    selected: &SelectedDynamicTool,
) -> Result<(), InvalidDynamicToolSchemaError> {
    let schema: serde_json::Value =
        serde_json::from_str(&selected.schema_json).map_err(|_| InvalidDynamicToolSchemaError)?;
    let object = schema.as_object().ok_or(InvalidDynamicToolSchemaError)?;
    let schema_name = object
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or(InvalidDynamicToolSchemaError)?;
    if object.get("description").and_then(serde_json::Value::as_str).is_none() {
        return Err(InvalidDynamicToolSchemaError);
    }
    let input_schema = object.get("inputSchema").ok_or(InvalidDynamicToolSchemaError)?;
    if !input_schema.is_object() || schema_name != selected.name {
        return Err(InvalidDynamicToolSchemaError);
    }

    if let Some(existing) = tools.selected.iter_mut().find(|tool| tool.name == selected.name) {
        existing.schema_json = selected.schema_json.clone();
        existing.mcp_binding = selected.mcp_binding;
    } else {
        tools.selected.push(selected.clone());
    }
    Ok(())
}

/// One selected tool in the shape a request advertises it in.
///
/// Here the accumulator keeps the schema as the text the catalog rendered, so the parse happens
/// on the way to the wire instead. The fields read are the ones
/// [`record_selected_dynamic_tool`] validates, so a tool recorded through that path always
/// converts; anything else was never in a shape a provider could be shown.
fn advertisable(selected: &SelectedDynamicTool) -> Option<DynamicFunctionTool> {
    let schema: serde_json::Value = serde_json::from_str(&selected.schema_json).ok()?;
    let object = schema.as_object()?;
    let input_schema = object.get("inputSchema")?;
    if !input_schema.is_object() {
        return None;
    }
    Some(DynamicFunctionTool {
        name: ToolName::new(selected.name.as_str()).ok()?,
        description: object.get("description")?.as_str()?.to_owned(),
        input_schema: input_schema.clone(),
        mcp_binding: selected.mcp_binding,
    })
}

/// Refreshes MCP tool schemas before a request advertises them.
///
/// When a snapshot seam is present, each bound tool is checked against the live catalog; stale
/// definitions are replaced in place and unavailable tools are left out of what is offered.
#[async_trait::async_trait]
pub trait McpDefinitionSnapshot: Send + Sync {
    /// Whether `known` is still the definition the catalog publishes for `name`.
    async fn snapshot_mcp_definition(&self, name: &str, known: McpToolBinding) -> DefinitionSnapshot;
}

/// The dynamic tools a request may still advertise after catalog reconciliation.
///
/// Tools whose binding cannot be read right now are omitted rather than advertised stale.
///
/// # Errors
///
/// Returns [`InvalidDynamicToolSchemaError`] when a refreshed definition does not
/// name the tool it claims to update.
pub async fn snapshot_dynamic_tools(
    snapshotter: Option<&dyn McpDefinitionSnapshot>,
    selected: &mut SelectedDynamicTools,
) -> Result<Vec<SelectedDynamicTool>, InvalidDynamicToolSchemaError> {
    let mut offered = Vec::with_capacity(selected.len());
    let count = selected.len();
    for index in 0..count {
        let tool = selected.as_slice()[index].clone();
        if let Some(binding) = tool.mcp_binding
            && let Some(snapshotter) = snapshotter
        {
            match snapshotter.snapshot_mcp_definition(&tool.name, binding).await {
                DefinitionSnapshot::Current => {}
                DefinitionSnapshot::Unavailable => continue,
                DefinitionSnapshot::Updated(definition) => {
                    if definition.name != tool.name || definition.mcp_binding.is_none() {
                        return Err(InvalidDynamicToolSchemaError);
                    }
                    let updated = SelectedDynamicTool {
                        name: definition.name,
                        schema_json: definition.schema_json,
                        mcp_binding: definition.mcp_binding,
                    };
                    record_selected_dynamic_tool(selected, &updated)?;
                    offered.push(updated);
                    continue;
                }
            }
        }
        offered.push(tool);
    }
    Ok(offered)
}

/// What the trace calls an attempt that produced no turn at all.
const fn attempt_failure_label(failure: &AttemptFailureError) -> &'static str {
    match failure {
        AttemptFailureError::Cancelled => "cancelled",
        AttemptFailureError::Provider { error, .. } => failure_label(error),
    }
}

/// What one failed attempt is charged, blamed for, and leaves behind.
///
/// They are one value here, settled off the failure itself, because the failure is what knows
/// all four.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedAttemptAccount {
    consumed_attempts: usize,
    cause: FailureCause,
    diagnostic: ModelFailureDiagnostic,
    delivery: Delivery,
    network: Option<NetworkFailure>,
}

const fn network_cause(cause: NetworkFailureCause) -> FailureCause {
    match cause {
        NetworkFailureCause::TransportInterrupted => FailureCause::TransportInterrupted,
        NetworkFailureCause::SystemResumed => FailureCause::SystemResumed,
        NetworkFailureCause::ConnectivityLost => FailureCause::ConnectivityLost,
        NetworkFailureCause::StreamStalled => FailureCause::ProviderStreamTimeout,
    }
}

/// How far an attempt's request got: an answer reached the model, and of the failures only an
/// ambiguous provider failure may have.
#[must_use]
pub fn outcome_delivery<T>(outcome: &Result<T, AttemptFailureError>) -> Delivery {
    outcome
        .as_ref()
        .map_or_else(attempt_delivery, |_| Delivery::PossiblySent)
}

fn attempt_delivery(failure: &AttemptFailureError) -> Delivery {
    match failure {
        AttemptFailureError::Provider { error, .. } if Settlement::of(error) == Settlement::Ambiguous => {
            Delivery::PossiblySent
        }
        _ => Delivery::DefinitelyUnsent,
    }
}

impl FailedAttemptAccount {
    /// What the attempt following `spent` failed ones comes to.
    ///
    /// An attempt counts against the budget only when the provider was actually
    /// asked. A stop before the request left is not a try the turn used up, and
    /// charging for it would strand a person who never got a request out at
    /// all.
    ///
    /// The blame is the transport's when the transport said something, and
    /// otherwise stays whatever the turn was already recovering from.
    #[must_use]
    pub fn of(failure: &AttemptFailureError, spent: usize, carried: FailureCause) -> Self {
        let asked = matches!(failure, AttemptFailureError::Provider { .. });
        let network = match failure {
            AttemptFailureError::Provider {
                error: ProviderError::Transport { failure, .. },
                ..
            } => Some(*failure),
            _ => None,
        };
        let delivery = attempt_delivery(failure);
        Self {
            consumed_attempts: spent + usize::from(asked),
            cause: network.map_or(carried, |evidence| network_cause(evidence.cause)),
            diagnostic: ModelFailureDiagnostic::new(attempt_failure_label(failure)),
            delivery,
            network,
        }
    }

    /// The same account, corrected by what this attempt was seen to stream.
    #[must_use]
    pub fn after(mut self, progress: StreamProgress) -> Self {
        if let Some(served) = self.served(progress) {
            self.cause = network_cause(served.cause);
            self.delivery = served.delivery;
            self.network = Some(served);
        }
        self
    }

    fn served(&self, progress: StreamProgress) -> Option<NetworkFailure> {
        let streamed = !progress.is_attempt_replay_safe() || progress.saw_provider_tool_start;
        self.network.filter(|_| streamed).map(failure_after_output)
    }

    /// How many attempts the turn has now spent.
    #[must_use]
    pub const fn consumed_attempts(&self) -> usize {
        self.consumed_attempts
    }

    /// What a checkpoint written now records as the reason.
    #[must_use]
    pub const fn cause(&self) -> FailureCause {
        self.cause
    }

    /// The line a person is left with.
    #[must_use]
    pub const fn diagnostic(&self) -> &ModelFailureDiagnostic {
        &self.diagnostic
    }

    /// How far the request got, for whoever has to decide about billing it.
    #[must_use]
    pub const fn delivery(&self) -> Delivery {
        self.delivery
    }

    /// Whether the transport said what happened to the request.
    ///
    /// The recovery policy weighs a delivery certainty, and only the transport
    /// can supply one. A failure it said nothing about is not put to the policy
    /// at all.
    #[must_use]
    pub const fn transport_diagnosed(&self) -> bool {
        self.network.is_some()
    }
}

/// What one failed attempt knows about itself that its account does not.
#[derive(Debug, Clone, Copy)]
pub struct AttemptRecoveryInput {
    /// How far the answer got before the failure.
    pub progress: StreamProgress,
    /// What the turn is allowed to spend, and has.
    pub attempts: AttemptState,
    /// The backoff this failure continues.
    pub pacing: RetryPacing,
    /// What is known about a tool the failed response had asked for.
    pub tool: ToolEvidence,
    /// What this attempt was itself recovering from, when it was.
    pub recovering: Option<Strategy>,
    /// Whether the person asked the turn to stop.
    pub cancelled: bool,
    /// Whether the exchange is advancing, stalled, or unknown.
    pub exchange_progress: Progress,
    /// Total wall-clock time spent recovering this turn, when known.
    pub recovery_elapsed: Option<std::time::Duration>,
}

/// What becomes of an attempt that produced no turn.
///
/// One value answers both, and the overwrite is part of settling it rather than something done
/// to it afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptRecovery {
    decision: Decision,
    replay_safe: bool,
}

impl AttemptRecovery {
    /// Settles what the turn does about `account`.
    ///
    /// An attempt sent to find out what a tool actually did, that started
    /// another tool instead, has not answered the question and may not be
    /// allowed to answer it again on its own: the turn stops for a person to
    /// look, whatever the policy would otherwise have said.
    #[must_use]
    pub fn of(account: &FailedAttemptAccount, input: AttemptRecoveryInput) -> Self {
        if input.recovering == Some(Strategy::ReconcileTool) && input.progress.saw_tool_start {
            return Self {
                decision: Decision::inspect_uncertain_tool(),
                replay_safe: false,
            };
        }
        let Some(network) = account.network else {
            return Self {
                decision: Decision::stopping(),
                replay_safe: false,
            };
        };
        let network = account.served(input.progress).unwrap_or(network);
        // Output and tool evidence carried from an earlier attempt still
        // decide how the next request goes out when this one never left.
        let carried = !input.progress.is_replay_safe() || input.tool != ToolEvidence::None;
        let delivery = match network.delivery {
            Delivery::DefinitelyUnsent if !carried => RecoveryDelivery::DefinitelyUnsent,
            Delivery::DefinitelyUnsent | Delivery::PossiblySent => RecoveryDelivery::PossiblySent,
        };
        let mut evidence = Evidence::new(network_cause(network.cause), delivery, input.attempts)
            .with_output(if input.progress.text_bytes > 0 {
                OutputEvidence::Partial
            } else {
                OutputEvidence::None
            })
            .with_tool(input.tool)
            .with_pacing(input.pacing)
            .with_progress(input.exchange_progress);
        if let Some(elapsed) = input.recovery_elapsed {
            evidence = evidence.with_recovery_elapsed(elapsed);
        }
        if input.cancelled {
            evidence = evidence.cancelled();
        }
        let mut decision = decide(evidence);
        // Waiting for connectivity would send the next request with tools enabled.
        if input.tool == ToolEvidence::Uncertain && decision.strategy == Strategy::WaitForConnectivity {
            decision.strategy = Strategy::ReconcileTool;
        }
        Self {
            decision,
            replay_safe: input.progress.is_replay_safe(),
        }
    }

    /// The move the turn makes.
    #[must_use]
    pub const fn decision(&self) -> Decision {
        self.decision
    }

    /// Whether asking again would repeat nothing that already happened.
    ///
    /// Only a failure the transport diagnosed can be replayed: a request whose
    /// fate is unknown is not one the runtime may quietly send twice.
    #[must_use]
    pub const fn replay_safe(&self) -> bool {
        self.replay_safe
    }

    /// Whether the turn is about to ask again on its own.
    #[must_use]
    pub const fn will_auto_retry(&self) -> bool {
        self.decision.auto_recovers()
    }

    /// Whether the turn keeps working without asking anyone.
    #[must_use]
    pub const fn auto_recovers(&self) -> bool {
        self.decision.auto_recovers()
    }
}

/// The tool choice a turn's first request is configured to carry, until it does.
///
/// Here the value owns the flag and asks that question in one place, so a request cannot carry
/// the choice without spending it or spend it without carrying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstCallToolChoice {
    configured: ToolChoice,
    pending: bool,
}

impl FirstCallToolChoice {
    /// The configured choice, not yet carried by any request.
    #[must_use]
    pub const fn configured(choice: ToolChoice) -> Self {
        Self {
            configured: choice,
            pending: true,
        }
    }

    /// The choice a request showing its images this way still owes.
    ///
    /// A request the model may only answer by looking at an image is not the
    /// first call the configuration is about, so it neither carries the choice
    /// nor spends it.
    #[must_use]
    pub fn applying_to(&self, vision: VisionMode) -> Option<ToolChoice> {
        (self.pending && vision != VisionMode::Required).then(|| self.configured.clone())
    }

    /// Records that a request the choice applied to was answered.
    pub const fn spent_by(&mut self, vision: VisionMode) {
        if !matches!(vision, VisionMode::Required) {
            self.pending = false;
        }
    }
}

/// What a step knows when it decides what tools to put in front of the model.
#[derive(Debug, Clone, Copy)]
pub struct ToolExposureInput<'first> {
    /// Whether this step lets the model call no tool, because it is a last
    /// word: the one permission recovery allows, or a step-limit wrap-up.
    pub forbids_tool_calls: bool,
    /// What this attempt is recovering from, when it is recovering from
    /// anything.
    pub recovery: Option<Strategy>,
    /// The first-call choice, and whether it is still unspent.
    pub first_call: &'first FirstCallToolChoice,
    /// How this request is showing the model its images.
    pub vision: VisionMode,
}

/// What one request shows the model, and what it asks the model to do with it.
///
/// Getting any one of the three wrong lets a step call a tool it may not, or changes the tool
/// list a cached prompt began with, so all three are one answer here.
#[derive(Debug, Clone, PartialEq)]
pub struct StepToolExposure {
    tools: Vec<ToolSpec>,
    dynamic: Vec<DynamicFunctionTool>,
    choice: ToolChoice,
}

impl StepToolExposure {
    /// Settles what this request advertises and what it asks for.
    ///
    /// A step giving the turn its last word, for permission recovery or a
    /// step-limit wrap-up, asks for no call, whatever else is true of it, and
    /// so does a step re-establishing what a tool actually did, because the
    /// answer it wants is a description rather than another call. Both still
    /// advertise the same tools as the steps before them: the tool list leads
    /// the cached prompt, so dropping it would restart the cache and discard
    /// every earlier thinking block. Otherwise the turn's configured
    /// first-call choice applies while it is still unspent, and after that
    /// the model is left to choose.
    #[must_use]
    pub fn decide(offered: Vec<ToolSpec>, dynamic: &SelectedDynamicTools, input: ToolExposureInput<'_>) -> Self {
        let choice = if input.forbids_tool_calls || input.recovery == Some(Strategy::ReconcileTool) {
            ToolChoice::None
        } else {
            input.first_call.applying_to(input.vision).unwrap_or(ToolChoice::Auto)
        };
        Self {
            tools: offered,
            dynamic: dynamic.as_slice().iter().filter_map(advertisable).collect(),
            choice,
        }
    }

    pub(crate) fn presented(mut self, policy: crate::tool_schema_advertisement::ToolAdvertisementPolicy) -> Self {
        policy.apply_static_tools(&mut self.tools);
        policy.apply_dynamic_tools(&mut self.dynamic);
        self
    }

    /// The tools this request advertises.
    #[must_use]
    pub fn tools(&self) -> &[ToolSpec] {
        &self.tools
    }

    /// The schemas of the dynamic tools this request advertises alongside them.
    #[must_use]
    pub fn dynamic(&self) -> &[DynamicFunctionTool] {
        &self.dynamic
    }

    /// What this request asks the model to do about calling them.
    #[must_use]
    pub const fn choice(&self) -> &ToolChoice {
        &self.choice
    }
}

/// What one answered attempt knows about the turn it answered.
#[derive(Debug, Clone, Copy)]
pub struct AnsweredAttemptInput {
    /// How far the answer got while it was arriving.
    pub progress: StreamProgress,
    /// What this attempt was recovering from, when it was recovering.
    pub recovery: Option<Strategy>,
    /// What an earlier attempt had already established about the tool.
    pub preserved_tool_evidence: ToolEvidence,
}

/// What an attempt the provider answered comes to.
///
/// They are one answer, because the first of them decides whether the other two describe
/// anything the turn is allowed to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnsweredAttempt {
    /// A reconciliation the model answered by starting another tool.
    ///
    /// The runtime asked what a tool had actually done and was handed a fresh call
    /// instead, so the question it asked is still open. Whatever this answer
    /// claims about the tool, what gets written down is that nobody knows.
    UnexpectedToolCall,
    /// An answer the turn may act on.
    Usable {
        /// What the provider's answer came to.
        disposition: Disposition,
        /// What is now known about the tool the turn was recovering around.
        tool_evidence: ToolEvidence,
    },
}

impl AnsweredAttempt {
    /// What `answer` comes to for the turn described by `seen`.
    #[must_use]
    pub fn of(answer: &ProviderCompletion, seen: AnsweredAttemptInput) -> Self {
        if seen.recovery == Some(Strategy::ReconcileTool)
            && (!answer.tool_calls.is_empty() || seen.progress.saw_tool_start)
        {
            return Self::UnexpectedToolCall;
        }
        Self::Usable {
            disposition: answer.disposition(),
            tool_evidence: effective_recovery_tool_evidence(seen.preserved_tool_evidence, Some(answer), seen.progress),
        }
    }

    /// What a checkpoint written now records about the tool.
    #[must_use]
    pub const fn checkpoint_tool_evidence(&self) -> ToolEvidence {
        match self {
            Self::UnexpectedToolCall => ToolEvidence::Uncertain,
            Self::Usable { tool_evidence, .. } => *tool_evidence,
        }
    }

    /// The line a person is left with, when this answer is where the runtime stops.
    #[must_use]
    pub fn diagnostic(&self) -> Option<ModelFailureDiagnostic> {
        matches!(self, Self::UnexpectedToolCall).then(|| ModelFailureDiagnostic::new(UNEXPECTED_TOOL_CALL))
    }

    /// Whether the calls the provider ran itself are written down before the
    /// turn goes any further.
    ///
    /// An answer that was cut off, or that the provider itself failed, can still
    /// carry results of calls it ran before it stopped. Those happened, so a
    /// person sees them either way. An answer that finished has its calls
    /// written down by the ordinary path instead.
    #[must_use]
    pub const fn keeps_provider_tools(&self) -> bool {
        matches!(
            self,
            Self::Usable {
                disposition: Disposition::Interrupted | Disposition::ProviderFailure,
                ..
            }
        )
    }
}

/// What a refusal the gateway answered with knows about the turn it refused.
#[derive(Debug, Clone, Copy)]
pub struct RefusedAttemptInput {
    /// What the turn is allowed to spend, and has.
    pub attempts: AttemptState,
    /// The backoff this refusal continues.
    pub pacing: RetryPacing,
    /// How far the answer got before the refusal.
    pub progress: StreamProgress,
    /// What is known about a tool the turn was recovering around.
    pub tool: ToolEvidence,
    /// Whether the person asked the turn to stop.
    pub cancelled: bool,
}

/// What the turn does about a status the gateway answered with.
///
/// They are one value here: a status meaning "slow down" and a status meaning "we are down"
/// differ in exactly one of the three and agree on the other two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedAttempt {
    cause: FailureCause,
    diagnostic: ModelFailureDiagnostic,
    decision: Decision,
}

impl RefusedAttempt {
    /// What the turn does about `error`, when there is anything to be done.
    ///
    /// A refusal the runtime cannot make better by asking again is not something to
    /// recover from but something to report, and there is no answer here for
    /// one. Neither is there for a fault, which is a request that never got a
    /// status at all rather than one the gateway turned down.
    #[must_use]
    pub fn of(error: &ProviderError, input: RefusedAttemptInput) -> Option<Self> {
        let (status, detail, retry_after) = match error {
            ProviderError::RateLimited { retry_after } => (HttpStatus::new(429), "", *retry_after),
            ProviderError::Upstream { status, message } => (HttpStatus::new(*status), message.as_str(), None),
            _ => return None,
        };
        if !is_retryable_model_status(status) || names_missing_model(detail) {
            return None;
        }
        let cause = if status.code() == 429 {
            FailureCause::RateLimited
        } else {
            FailureCause::ProviderUnavailable
        };
        let mut evidence = Evidence::new(cause, RecoveryDelivery::PossiblySent, input.attempts)
            .with_output(if input.progress.text_bytes > 0 {
                OutputEvidence::Partial
            } else {
                OutputEvidence::None
            })
            .with_tool(input.tool)
            .with_pacing(input.pacing);
        if let Some(retry_after) = retry_after {
            evidence = evidence.with_retry_after(retry_after);
        }
        if input.cancelled {
            evidence = evidence.cancelled();
        }
        Some(Self {
            cause,
            diagnostic: http_failure_diagnostic(status, detail),
            decision: decide(evidence),
        })
    }

    /// What a checkpoint written now records as the reason.
    #[must_use]
    pub const fn cause(&self) -> FailureCause {
        self.cause
    }

    /// The line a person is left with.
    #[must_use]
    pub const fn diagnostic(&self) -> &ModelFailureDiagnostic {
        &self.diagnostic
    }

    /// The move the turn makes.
    #[must_use]
    pub const fn decision(&self) -> Decision {
        self.decision
    }

    /// Whether the turn is about to ask again on its own.
    #[must_use]
    pub const fn will_auto_retry(&self) -> bool {
        self.decision.auto_recovers()
    }

    /// Whether the turn keeps working without asking anyone.
    #[must_use]
    pub const fn auto_recovers(&self) -> bool {
        self.decision.auto_recovers()
    }
}

/// What an answer that arrived without finishing knows about its turn.
#[derive(Debug, Clone, Copy)]
pub struct UnfinishedAnswerInput {
    /// What the turn is allowed to spend, and has.
    pub attempts: AttemptState,
    /// The backoff this failure continues.
    pub pacing: RetryPacing,
    /// How far the answer got while it was arriving.
    pub progress: StreamProgress,
    /// What an earlier attempt had already established about the tool.
    pub preserved_tool_evidence: ToolEvidence,
    /// Whether the person asked the turn to stop.
    pub cancelled: bool,
}

/// What the turn does about an answer that arrived and did not finish.
///
/// What it does not do in one place is ask what the answer proved about the tool: that question
/// is written out four times over the branch, once for the decision, once for a checkpoint,
/// once for a second checkpoint, and once for what the next attempt inherits. It is asked once
/// here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedAnswer {
    cause: FailureCause,
    diagnostic: ModelFailureDiagnostic,
    decision: Decision,
    tool_evidence: ToolEvidence,
    replay_safe: bool,
    showed_text: bool,
}

impl UnfinishedAnswer {
    /// What the turn does about `answer`, when it did not finish.
    ///
    /// There is no answer here for a turn that ended the way it said it would,
    /// or that stopped at a ceiling a person configured, because neither is a
    /// failure to recover from.
    #[must_use]
    pub fn of(answer: &ProviderCompletion, input: UnfinishedAnswerInput) -> Option<Self> {
        let cause = match answer.disposition() {
            Disposition::Interrupted => FailureCause::ResponseInterrupted,
            Disposition::ProviderFailure => FailureCause::of_provider_failure(answer),
            Disposition::Completed | Disposition::LengthLimited | Disposition::InvalidCompletion => return None,
        };
        let showed_text = input.progress.text_bytes > 0 || answer.content.as_ref().is_some_and(|text| !text.is_empty());
        let tool_evidence =
            effective_recovery_tool_evidence(input.preserved_tool_evidence, Some(answer), input.progress);
        let mut evidence = Evidence::new(cause, RecoveryDelivery::PossiblySent, input.attempts)
            .with_output(if showed_text {
                OutputEvidence::Partial
            } else {
                OutputEvidence::None
            })
            .with_tool(tool_evidence)
            .with_pacing(input.pacing);
        if input.cancelled {
            evidence = evidence.cancelled();
        }
        Some(Self {
            cause,
            diagnostic: provider_completion_diagnostic(answer, default_recovery_diagnostic_text(cause)),
            decision: decide(evidence),
            tool_evidence,
            replay_safe: provider_failure_replay_safe(answer, input.progress),
            showed_text,
        })
    }

    /// What a checkpoint written now records as the reason.
    #[must_use]
    pub const fn cause(&self) -> FailureCause {
        self.cause
    }

    /// The line a person is left with.
    #[must_use]
    pub const fn diagnostic(&self) -> &ModelFailureDiagnostic {
        &self.diagnostic
    }

    /// The move the turn makes.
    #[must_use]
    pub const fn decision(&self) -> Decision {
        self.decision
    }

    /// What this answer leaves established about the tool.
    ///
    /// The next attempt inherits this rather than what this one was handed, so
    /// an attempt that saw nothing cannot erase what an earlier one proved.
    #[must_use]
    pub const fn tool_evidence(&self) -> ToolEvidence {
        self.tool_evidence
    }

    /// Whether asking again would repeat nothing a person already saw.
    #[must_use]
    pub const fn replay_safe(&self) -> bool {
        self.replay_safe
    }

    /// Whether any of the answer reached a person before it stopped.
    #[must_use]
    pub const fn showed_text(&self) -> bool {
        self.showed_text
    }

    /// Whether the turn is about to ask again on its own.
    #[must_use]
    pub const fn will_auto_retry(&self) -> bool {
        self.decision.auto_recovers()
    }

    /// Whether the turn keeps working without asking anyone.
    #[must_use]
    pub const fn auto_recovers(&self) -> bool {
        self.decision.auto_recovers()
    }
}

/// Why a completed answer cannot be used to take a step.
///
/// They differ only in the naming, so the naming is what this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnusableAnswer {
    /// The stream ended without the provider ever saying it had finished.
    Interrupted,
    /// The provider reported a failure of its own.
    ProviderFailed {
        /// Whether the provider stopped itself rather than breaking.
        content_filtered: bool,
    },
    /// The answer said it was calling tools and the calls do not bear that out.
    InvalidToolFinish {
        /// How many calls arrived with a finish reason that contradicts them.
        rejected_calls: usize,
    },
    /// The step required the model to look at something and it never did.
    MissingRequiredVisionCall,
}

impl UnusableAnswer {
    /// What stops this answer from being used, when something does.
    #[must_use]
    pub fn of(answer: &ProviderCompletion, vision: VisionMode) -> Option<Self> {
        match answer.disposition() {
            Disposition::Interrupted => Some(Self::Interrupted),
            Disposition::ProviderFailure => Some(Self::ProviderFailed {
                content_filtered: answer.finish_reason == Some(FinishReason::ContentFilter),
            }),
            Disposition::InvalidCompletion => Some(Self::InvalidToolFinish {
                rejected_calls: answer.tool_calls.len(),
            }),
            Disposition::Completed | Disposition::LengthLimited => (vision == VisionMode::Required
                && answer.tool_calls.is_empty())
            .then_some(Self::MissingRequiredVisionCall),
        }
    }

    /// What the terminal status names the failure, when it names one.
    ///
    /// A provider that reported its own failure has already said what went
    /// wrong, so the turn does not put the runtime's own word over the provider's.
    #[must_use]
    pub fn diagnostic(&self) -> Option<ModelFailureDiagnostic> {
        let name = match self {
            Self::Interrupted => "StreamInterrupted",
            Self::ProviderFailed { .. } => return None,
            Self::InvalidToolFinish { .. } => "InvalidProviderCompletion",
            Self::MissingRequiredVisionCall => "RequiredVisionToolCallMissing",
        };
        Some(ModelFailureDiagnostic::new(name))
    }

    /// How the turn's one finish line names this ending.
    #[must_use]
    pub const fn outcome(&self) -> PromptOutcome {
        match self {
            Self::Interrupted => PromptOutcome::StreamInterrupted,
            Self::ProviderFailed { content_filtered: true } => PromptOutcome::ContentFilter,
            Self::ProviderFailed {
                content_filtered: false,
            } => PromptOutcome::ProviderError,
            Self::InvalidToolFinish { .. } => PromptOutcome::InvalidToolFinish,
            Self::MissingRequiredVisionCall => PromptOutcome::RequiredVisionCallMissing,
        }
    }
}

#[cfg(test)]
mod tests;
