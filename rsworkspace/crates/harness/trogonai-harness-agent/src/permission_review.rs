//! The question one automatic permission review is put as, and the turn it is
//! put through.
//!
//! Only the target call is forwarded. The answer that asked for it may also
//! carry prose, and prose is the part a prompt injection would be in, so the
//! reviewer is shown the call and not the sentence around it.
//!
//! A review is an ordinary model turn: it goes out through the same
//! [`StreamProvider`] a route serves its turns with, so it reaches the model the
//! way the turn does, under the same credential, and on a host whose providers
//! are components it goes through them too. Nothing here speaks HTTP.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use trogonai_harness_auth::SelectedCredential;
use trogonai_harness_config::ReviewBackend;
use trogonai_harness_contracts::provider::{
    AttemptOwner, ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice,
    VerifiedImages,
};
use trogonai_harness_gateway::history::{UnreviewableTurn, pending_tool_review_history};
use trogonai_harness_gateway::request_body::{MalformedRequest, request_body};
use trogonai_harness_gateway::{
    CodexStreamProvider, ConfiguredStreamProvider, ConfiguredStreamTiming, GatewayProvider, GrokStreamProvider,
    UnknownOutcome,
};
use trogonai_harness_host::HttpTransport;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, trace_log};
use trogonai_harness_permissions::auto_review::{AutomaticReviewer, ReviewTiming};
use trogonai_harness_permissions::classification::{ReviewRequest, ReviewView, Verdict, select_review_view};
use trogonai_harness_permissions::prior_tool_results::select_prior_tool_results;
use trogonai_harness_permissions::review_calls::{ReviewCall, ReviewCallOutcome, ReviewCalls};
use trogonai_harness_permissions::review_evidence::serialize_evidence;
use trogonai_harness_permissions::review_prompt::{build_review_instruction, validate_review_turn};
use trogonai_harness_permissions::review_response::{InvalidReason, ParseOutcome, decision_tool, parse_completion};
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{CredentialAccountId, ModelId, ProviderId};

pub use crate::constants::PERMISSION_TRACE_SCOPE;
use crate::constants::{MAX_OUTPUT_TOKENS, MAX_REVIEW_PACKET_BYTES};

/// A review that cannot be asked for.
///
/// Every one of them is a refusal to review rather than a verdict, and a call
/// that was not reviewed is a call a person is asked about.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum UnaskableReviewError {
    /// The turn does not hold exactly one call under the reviewed identity.
    #[error("the turn under review does not name one call to review")]
    NotOneCall,
    /// Something the reviewer would need to see was masked, cut or missing.
    #[error("a reviewer that is shown part of an action cannot approve the action")]
    PartialEvidence,
    /// The conversation the review is about is one a provider would refuse.
    #[error(transparent)]
    Unreviewable(#[from] UnreviewableTurn),
    /// The question came out larger than the runtime will ask.
    #[error("a review of {bytes} bytes is larger than the {MAX_REVIEW_PACKET_BYTES} trogonai will ask")]
    TooLarge {
        /// How large the question came out.
        bytes: usize,
    },
    /// The question could not be encoded.
    #[error(transparent)]
    Malformed(#[from] MalformedRequest),
}

/// Builds the whole request for one review put to `model`, and how many bytes
/// it comes to, refusing a question larger than the runtime will ask.
fn review_request(
    request: &ReviewRequest<'_>,
    model: ModelId,
) -> Result<(ProviderRequest, usize), UnaskableReviewError> {
    let turn = &request.review_turn;
    let view = select_review_view(request);
    let contextual_root = match view {
        ReviewView::Contextual => RootUserContext::request_context(turn.trusted_root_context),
        ReviewView::Normal => None,
    };
    if !validate_review_turn(turn, view, contextual_root) {
        return Err(UnaskableReviewError::NotOneCall);
    }
    let request = ReviewRequest {
        prior_tool_results: select_prior_tool_results(turn.current_turn_untrusted_messages, turn.target_call_id),
        ..request.clone()
    };
    let evidence = serialize_evidence(&request);
    if !evidence.action_complete {
        return Err(UnaskableReviewError::PartialEvidence);
    }
    let instruction = build_review_instruction(&request.review_turn, view, &evidence.text);

    let context_message = match view {
        ReviewView::Normal => "review_context_kind: normal\n".to_owned(),
        ReviewView::Contextual => format!(
            "review_context_kind: contextual\ntrusted_root_context:\n{}",
            contextual_root.unwrap_or_default()
        ),
    };
    let asked = Message::User {
        content: context_message,
        images: Vec::new(),
    };
    let reviewed = under_review(turn.pending_assistant, turn.target_call_id).ok_or(UnaskableReviewError::NotOneCall)?;
    let policy = Message::System { content: instruction };

    let messages = pending_tool_review_history(&[asked, reviewed, policy], turn.target_call_id)?;
    let asked = ProviderRequest {
        model,
        messages,
        tools: vec![decision_tool()],
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Required,
        options: RequestOptions {
            max_output_tokens: Some(MAX_OUTPUT_TOKENS),
            ..RequestOptions::default()
        },
        images: VerifiedImages::none(),
    };
    // Measured in the canonical encoding: each provider writes its own body,
    // but the cap is on what trogonai is willing to ask, not on one wire format.
    let bytes = request_body(&asked)?.len();
    if bytes > MAX_REVIEW_PACKET_BYTES {
        return Err(UnaskableReviewError::TooLarge { bytes });
    }
    Ok((asked, bytes))
}

/// The answer under review, carrying the one call being reviewed and nothing
/// else that answer said.
fn under_review(pending: &Message, target: &trogonai_harness_types::ToolCallId) -> Option<Message> {
    let Message::Assistant { tool_calls, .. } = pending else {
        return None;
    };
    let call = tool_calls.iter().find(|call| &call.id == target)?;
    Some(Message::assistant(None, vec![call.clone()]))
}

pub use trogonai_harness_permissions::auto_review::REVIEW_TIMEOUT;

/// A send that brought back no answer.
///
/// The three are told apart for the trace, not because any of them changes
/// what the runtime does: no answer is no answer, and a person is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewFailure {
    /// The send failed in a way another attempt might survive.
    Transient,
    /// The send failed in a way another attempt would fail the same.
    Permanent,
    /// No answer arrived inside the attempt's window.
    TimedOut,
}

/// Which model a review is put to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewerModel {
    /// Always this model.
    Named(ModelId),
    /// The model the turn under review is running on.
    TurnModel,
}

impl ReviewerModel {
    fn for_turn(&self, request: &ReviewRequest<'_>) -> ModelId {
        match self {
            Self::Named(model) => model.clone(),
            Self::TurnModel => request.review_turn.model.clone(),
        }
    }
}

/// Reviews a call by composing the question here and putting it as a turn
/// through a route's provider.
pub struct ProviderReviewer {
    serving: Arc<dyn StreamProvider>,
    tracer: Arc<Tracer>,
    timing: ReviewTiming,
    model: ReviewerModel,
    unknown_outcome: UnknownOutcome,
}

impl ProviderReviewer {
    /// Puts reviews to `model` as turns through `serving`.
    #[must_use]
    pub fn new(
        serving: Arc<dyn StreamProvider>,
        model: ReviewerModel,
        tracer: Arc<Tracer>,
        timing: ReviewTiming,
    ) -> Self {
        Self {
            serving,
            tracer,
            timing,
            model,
            unknown_outcome: UnknownOutcome::Retry,
        }
    }

    /// Follows what the provider's definition says about a request it may
    /// already have served.
    #[must_use]
    pub fn following(mut self, unknown_outcome: UnknownOutcome) -> Self {
        self.unknown_outcome = unknown_outcome;
        self
    }

    /// Whether a send that ended in `failure` may be made again.
    fn may_resend(&self, failure: ReviewFailure) -> bool {
        match failure {
            ReviewFailure::Transient => true,
            // A send nobody waited for may have been served all the same.
            ReviewFailure::TimedOut => self.unknown_outcome == UnknownOutcome::Retry,
            ReviewFailure::Permanent => false,
        }
    }

    /// How long the review has taken so far, in milliseconds.
    fn elapsed_ms(&self, started: Duration) -> u128 {
        self.timing.clock.elapsed().saturating_sub(started).as_millis()
    }

    /// Sends once, giving up when `window` closes.
    async fn send_within(
        &self,
        window: AttemptWindow,
        request: &ProviderRequest,
        sent: SentReview<'_>,
    ) -> Result<ProviderCompletion, ReviewFailure> {
        let Some(remaining) = window.remaining(&*self.timing.clock) else {
            return Err(ReviewFailure::TimedOut);
        };
        let mut request = request.clone();
        // The provider gives up when this attempt would, and leaves retrying
        // to the review, which has its own budget for it.
        request.options.deadline = Some(remaining);
        request.options.retries = AttemptOwner::Agent;
        // Written down however the send ends, including by the window closing
        // or the review being dropped mid-flight: the request went out either way.
        let mut pending = PendingReviewCall {
            sent,
            started_at: self.timing.clock.now(),
            recorded: false,
        };
        let outcome = self.send(request, &mut pending);
        let expired = self.timing.timer.sleep(remaining);
        futures_util::pin_mut!(outcome, expired);
        match futures_util::future::select(outcome, expired).await {
            futures_util::future::Either::Left((outcome, _)) => outcome,
            futures_util::future::Either::Right(_) => Err(ReviewFailure::TimedOut),
        }
    }

    /// Streams one review turn to its end, writing down how it ended.
    async fn send(
        &self,
        request: ProviderRequest,
        pending: &mut PendingReviewCall<'_>,
    ) -> Result<ProviderCompletion, ReviewFailure> {
        let failed = |pending: &mut PendingReviewCall<'_>, error: ProviderError| {
            pending.record(ReviewCallOutcome::Failed(&error));
            review_provider_failure(error)
        };
        let mut stream = match self.serving.stream(request).await {
            Ok(stream) => stream,
            Err(error) => return Err(failed(pending, error)),
        };
        while let Some(event) = stream.next().await {
            match event {
                Ok(StreamEvent::Finished(completion)) => {
                    pending.record(ReviewCallOutcome::Answered(&completion));
                    return Ok(*completion);
                }
                Ok(_) => {}
                Err(error) => return Err(failed(pending, error)),
            }
        }
        // A stream that ends without finishing is a turn cut short in transit:
        // worth another attempt, though what came back is unusable.
        pending.record(ReviewCallOutcome::Failed(&ProviderError::Malformed(
            "stream ended before the turn completed".into(),
        )));
        Err(ReviewFailure::Transient)
    }
}

/// Which request of a review one send is, and where it is written down.
#[derive(Clone, Copy)]
struct SentReview<'a> {
    calls: ReviewCalls<'a>,
    model: &'a ModelId,
    attempt: NonZeroU32,
}

/// A review request that has gone out and is not yet written down.
struct PendingReviewCall<'a> {
    sent: SentReview<'a>,
    started_at: std::time::SystemTime,
    recorded: bool,
}

impl PendingReviewCall<'_> {
    fn record(&mut self, outcome: ReviewCallOutcome<'_>) {
        if std::mem::replace(&mut self.recorded, true) {
            return;
        }
        self.sent.calls.record(ReviewCall {
            model: self.sent.model,
            attempt: self.sent.attempt,
            started_at: self.started_at,
            outcome,
        });
    }
}

impl Drop for PendingReviewCall<'_> {
    // A window that closed, or a review dropped mid-send, still sent the request.
    fn drop(&mut self) {
        self.record(ReviewCallOutcome::Abandoned);
    }
}

/// One send's share of the review budget.
///
/// A transport retry opens a new window; a malformed-answer retry stays inside
/// the window of the send that produced the malformed answer, so a review never
/// waits longer than two windows.
#[derive(Debug, Clone, Copy)]
struct AttemptWindow {
    opened: Duration,
}

impl AttemptWindow {
    fn open(clock: &dyn Clock) -> Self {
        Self {
            opened: clock.elapsed(),
        }
    }

    fn remaining(self, clock: &dyn Clock) -> Option<Duration> {
        let spent = clock.elapsed().saturating_sub(self.opened);
        REVIEW_TIMEOUT
            .checked_sub(spent)
            .filter(|remaining| !remaining.is_zero())
    }
}

#[async_trait]
impl AutomaticReviewer for ProviderReviewer {
    async fn review<'a>(&self, request: &ReviewRequest<'a>) -> Option<Verdict> {
        let turn = &request.review_turn;
        let view = select_review_view(request);
        let trusted_root_bytes = match view {
            ReviewView::Contextual => RootUserContext::request_context(turn.trusted_root_context).map_or(0, str::len),
            ReviewView::Normal => 0,
        };
        let target = turn.target_call_id.as_str();
        let model = self.model.for_turn(request);
        let started = self.timing.clock.elapsed();
        trace_log!(
            *self.tracer,
            PERMISSION_TRACE_SCOPE,
            "event=auto_review_compose_start origin={} view={} source_model={} \
             reviewer_model={} pending_calls={} trusted_root_bytes={trusted_root_bytes} \
             target_call_id={target}",
            turn.origin.as_str(),
            view.as_str(),
            turn.model.as_str(),
            model.as_str(),
            pending_calls(turn.pending_assistant),
        );

        let (asked, bytes) = match review_request(request, model) {
            Ok(composed) => composed,
            Err(UnaskableReviewError::TooLarge { bytes }) => {
                trace_log!(
                    *self.tracer,
                    PERMISSION_TRACE_SCOPE,
                    "event=auto_review_compose_result result=required_packet_too_large \
                     payload_bytes={bytes} max_payload_bytes={MAX_REVIEW_PACKET_BYTES} \
                     elapsed_ms={} target_call_id={target}",
                    self.elapsed_ms(started)
                );
                return None;
            }
            Err(_) => {
                trace_log!(
                    *self.tracer,
                    PERMISSION_TRACE_SCOPE,
                    "event=auto_review_compose_result result=invalid_context elapsed_ms={} \
                     target_call_id={target}",
                    self.elapsed_ms(started)
                );
                return None;
            }
        };
        trace_log!(
            *self.tracer,
            PERMISSION_TRACE_SCOPE,
            "event=auto_review_compose_result result=ready payload_bytes={bytes} elapsed_ms={} \
             target_call_id={target}",
            self.elapsed_ms(started)
        );

        let mut recovery_available = true;
        let mut transport_retry_available = true;
        let mut attempt = 1;
        let mut window = AttemptWindow::open(&*self.timing.clock);
        loop {
            trace_log!(
                *self.tracer,
                PERMISSION_TRACE_SCOPE,
                "event=auto_review_send attempt={attempt} max_attempts=3 target_call_id={target}"
            );
            let sent = SentReview {
                calls: turn.calls,
                model: &asked.model,
                attempt: NonZeroU32::new(attempt).unwrap_or(NonZeroU32::MIN),
            };
            let completion = match self.send_within(window, &asked, sent).await {
                Ok(completion) => completion,
                Err(failure) if transport_retry_available && self.may_resend(failure) => {
                    transport_retry_available = false;
                    attempt += 1;
                    window = AttemptWindow::open(&*self.timing.clock);
                    trace_log!(
                        *self.tracer,
                        PERMISSION_TRACE_SCOPE,
                        "event=auto_review_transport_retry reason={} target_call_id={target}",
                        review_failure_label(failure)
                    );
                    continue;
                }
                Err(_) => return None,
            };
            let parsed = parse_completion(&completion);
            if !recovery_available
                || !matches!(parsed, ParseOutcome::Invalid(reason) if reason.is_malformed_completion())
            {
                return parsed.verdict().cloned();
            }
            trace_log!(
                *self.tracer,
                PERMISSION_TRACE_SCOPE,
                "event=auto_review_format_retry reason={} tool_calls={} content_bytes={} target_call_id={target}",
                review_invalid_reason_label(parsed),
                completion.tool_calls.len(),
                completion.content.as_ref().map_or(0, String::len),
            );
            recovery_available = false;
            attempt += 1;
        }
    }
}

/// The model a route's reviews are put to, or `None` when the route has no
/// review a provider turn can carry.
///
/// A Jev backend is an evaluation endpoint rather than a model turn, so it has
/// no provider to go through and its calls reach a person.
#[must_use]
pub fn reviewer_model(provider: &AutomaticReviewProvider, backend: &ReviewBackend) -> Option<ReviewerModel> {
    let provider = match provider {
        AutomaticReviewProvider::Configured(bundle) => {
            return Some(
                bundle
                    .spec()
                    .reviewer_model
                    .as_deref()
                    .and_then(|model| ModelId::new(model).ok())
                    .map_or(ReviewerModel::TurnModel, ReviewerModel::Named),
            );
        }
        AutomaticReviewProvider::Builtin(provider) => *provider,
    };
    let named = |model: &str| ModelId::new(model).ok().map(ReviewerModel::Named);
    match provider {
        ProviderId::Gateway => match backend {
            ReviewBackend::GatewayChat(model) => Some(ReviewerModel::Named(model.clone())),
            ReviewBackend::GatewayEvaluationJev | ReviewBackend::DirectTypeSafeJev(_) => None,
        },
        ProviderId::Codex => named(trogonai_harness_gateway::REVIEWER_MODEL),
        ProviderId::Grok => named(trogonai_harness_gateway::xai_grok::REVIEWER_MODEL),
        ProviderId::Configured(_) => None,
    }
}

/// Builds the automatic permission reviewer a provider route supports.
///
/// The reviewer sends through the provider the route serves its turns with. A
/// route with no credential reviews nothing: there is no authority to ask the
/// reviewer model with.
#[must_use]
pub fn automatic_reviewer_for<T: HttpTransport + Clone + 'static>(
    provider: impl Into<AutomaticReviewProvider>,
    credential: Option<&SelectedCredential>,
    transport: T,
    endpoint: &trogonai_harness_gateway::GatewayEndpoint,
    backend: &ReviewBackend,
    tracer: Arc<Tracer>,
    timing: ReviewTiming,
) -> Option<Box<dyn AutomaticReviewer>> {
    let provider = provider.into();
    let serving = review_stream_provider(&provider, credential?, transport, endpoint, &timing)?;
    let reviewer = reviewer_through(provider, serving, backend, tracer, timing)?;
    Some(Box::new(reviewer))
}

/// The reviewer for a route whose turns a host serves through `serving`.
///
/// For a host that owns its provider, such as an embedder or a component's
/// host: the review goes wherever its turns go, on the route's reviewer model.
#[must_use]
pub fn reviewer_through(
    provider: impl Into<AutomaticReviewProvider>,
    serving: Arc<dyn StreamProvider>,
    backend: &ReviewBackend,
    tracer: Arc<Tracer>,
    timing: ReviewTiming,
) -> Option<ProviderReviewer> {
    let provider = provider.into();
    let model = reviewer_model(&provider, backend)?;
    Some(ProviderReviewer::new(serving, model, tracer, timing).following(provider.unknown_outcome()))
}

/// The provider a route serves its turns with, under `credential`.
fn review_stream_provider<T: HttpTransport + Clone + 'static>(
    provider: &AutomaticReviewProvider,
    credential: &SelectedCredential,
    transport: T,
    endpoint: &trogonai_harness_gateway::GatewayEndpoint,
    timing: &ReviewTiming,
) -> Option<Arc<dyn StreamProvider>> {
    let account = || {
        credential
            .account_id
            .as_deref()
            .and_then(|account| CredentialAccountId::parse(account).ok())
    };
    let provider = match provider {
        AutomaticReviewProvider::Configured(bundle) => {
            let token = credential.token.clone();
            return Some(Arc::new(ConfiguredStreamProvider::new(
                bundle.clone(),
                transport,
                (!token.expose().is_empty()).then_some(token),
                ConfiguredStreamTiming::new(Arc::clone(&timing.clock), Arc::clone(&timing.timer)),
            )));
        }
        AutomaticReviewProvider::Builtin(provider) => *provider,
    };
    match provider {
        ProviderId::Gateway => {
            let mut gateway = GatewayProvider::new(transport, credential.token.clone()).at(endpoint.clone());
            if let Some(team) = credential.gateway_team() {
                gateway = gateway.billed_to(team);
            }
            Some(Arc::new(gateway))
        }
        ProviderId::Codex => {
            let mut codex = CodexStreamProvider::new(transport, credential.token.clone(), credential.source);
            if let Some(account) = account() {
                codex = codex.with_account_id(account);
            }
            Some(Arc::new(codex))
        }
        ProviderId::Grok => {
            let mut grok = GrokStreamProvider::new(transport, credential.token.clone(), credential.source);
            if let Some(account) = account() {
                grok = grok.with_account_id(account);
            }
            Some(Arc::new(grok))
        }
        ProviderId::Configured(_) => None,
    }
}

/// Review authority is selected by a built-in route or an actual configured binding.
pub enum AutomaticReviewProvider {
    /// A built-in route, or an unbound configured identity that cannot send.
    Builtin(ProviderId),
    /// A validated profile definition owns this endpoint and reviewer model.
    Configured(trogonai_harness_gateway::ConfiguredProviderBundle),
}

impl From<ProviderId> for AutomaticReviewProvider {
    fn from(provider: ProviderId) -> Self {
        Self::Builtin(provider)
    }
}

impl AutomaticReviewProvider {
    /// Resolves configured authority from the same registry used for its stream.
    #[must_use]
    pub fn bound(provider: ProviderId, registry: &trogonai_harness_config::Registry) -> Self {
        crate::configured_route::bundle(provider, registry).map_or(Self::Builtin(provider), Self::Configured)
    }

    fn unknown_outcome(&self) -> UnknownOutcome {
        match self {
            Self::Builtin(_) => UnknownOutcome::Retry,
            Self::Configured(bundle) => bundle.spec().unknown_outcome,
        }
    }
}

fn review_provider_failure(error: ProviderError) -> ReviewFailure {
    match error {
        ProviderError::RateLimited { .. } | ProviderError::Transport { .. } | ProviderError::Upstream { .. } => {
            ReviewFailure::Transient
        }
        ProviderError::QuotaExhausted
        | ProviderError::Cancelled
        | ProviderError::Unauthorized(_)
        | ProviderError::BadRequest(_)
        | ProviderError::OutcomeUnknown(_)
        | ProviderError::Malformed(_) => ReviewFailure::Permanent,
    }
}

const fn review_failure_label(failure: ReviewFailure) -> &'static str {
    match failure {
        ReviewFailure::Transient => "transport_transient",
        ReviewFailure::Permanent => "transport_permanent",
        ReviewFailure::TimedOut => "transport_timed_out",
    }
}

fn review_invalid_reason_label(outcome: ParseOutcome) -> &'static str {
    match outcome {
        ParseOutcome::Invalid(reason) => match reason {
            InvalidReason::ReviewerUnconfigured => "reviewer_unconfigured",
            InvalidReason::OverrideContextMissing => "override_context_missing",
            InvalidReason::OverrideFailed => "override_failed",
            InvalidReason::TransportUnconfigured => "transport_unconfigured",
            InvalidReason::InvalidContext => "invalid_context",
            InvalidReason::ConstructionTimedOut => "construction_timed_out",
            InvalidReason::ConstructionFailed => "construction_failed",
            InvalidReason::TransportCallFailed => "transport_call_failed",
            InvalidReason::TransportTransient => "transport_transient",
            InvalidReason::TransportPermanent => "transport_permanent",
            InvalidReason::TransportTimedOut => "transport_timed_out",
            InvalidReason::TurnReviewBudgetExhausted => "turn_review_budget_exhausted",
            InvalidReason::ProviderContextMissing => "provider_context_missing",
            InvalidReason::ProviderFailed => "provider_failed",
            InvalidReason::CompletionText => "completion_text",
            InvalidReason::CompletionToolCallCount => "completion_tool_call_count",
            InvalidReason::CompletionToolName => "completion_tool_name",
            InvalidReason::CompletionArgumentIntegrity => "completion_argument_integrity",
            InvalidReason::ArgumentsJson => "arguments_json",
            InvalidReason::ArgumentsShape => "arguments_shape",
            InvalidReason::ArgumentsDecision => "arguments_decision",
        },
        ParseOutcome::Valid(_) => "valid",
        ParseOutcome::EvidenceIncomplete => "evidence_incomplete",
    }
}

/// How many calls the answer under review asked for.
fn pending_calls(pending: &Message) -> usize {
    match pending {
        Message::Assistant { tool_calls, .. } => tool_calls.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests;
