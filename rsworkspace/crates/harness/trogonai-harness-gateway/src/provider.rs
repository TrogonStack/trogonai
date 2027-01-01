//! The AI Gateway as a [`StreamProvider`].
//!
//! Everything protocol-shaped already lives in its own module: the request body
//! in [`crate::request_body`], the event decoding in [`crate::stream`], the
//! origin in [`crate::endpoint`]. What is left here is the part that has to
//! touch a socket, so this is the only file in the crate that a test cannot
//! exercise without an [`HttpTransport`], and the transport is a parameter for
//! exactly that reason.

use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use futures_util::pin_mut;
use serde_json::Value;
use trogonai_harness_auth::{ApiKeyValidator, ApiKeyVerdict};
use trogonai_harness_contracts::provider::{
    Delivery, EventStream, NetworkFailure, NetworkFailureCause, ProviderAdmission, ProviderError, ProviderRequest,
    StreamEvent, StreamProvider, refuses_for_quota,
};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::http::{
    HttpError, HttpRequest, HttpResponse, HttpTransport, ResponseBody, ResponseCompletion,
};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{Credential, CredentialSource, ModelId, TeamId};

use crate::catalog_json::parse_catalog;
use crate::chat_completions_protocol::redact_error_detail;
use crate::credits::{CreditsReport, CreditsRequest, CreditsSource};
use crate::endpoint::GatewayEndpoint;
use crate::model_catalog::{
    CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource, CatalogView, FailureCategory,
    failure_for_http_status,
};
use crate::retry::{
    GatewayRetryPolicy, SetupAction, SetupEpoch, SetupOutcome, SetupSnapshot, SetupTiming, decide_setup,
    is_retryable_status, retry_after_seconds,
};
use crate::stall::{StallWindow, StreamStallWatch};
use crate::stream::StreamDecoder;
use trogonai_harness_types::HttpStatus;
use trogonai_harness_types::service_tier::{PremiumLatencyCapability, ServiceTierPreference};

mod constants;
use constants::{
    CREDITS_PATH, CREDITS_UNEXPECTED, CREDITS_UNREACHABLE, CREDITS_UNREADABLE, KEY_CHECK_PATH, MAX_CATALOG_BYTES,
    MAX_CREDITS_BYTES, MAX_ERROR_BODY_BYTES, PROTOCOL_VERSION, REFERER, SPECIFICATION_VERSION,
};
pub use constants::{DEFAULT_MODEL, TITLE_MODEL};
pub(crate) use constants::{TEAM_HEADER, USER_AGENT};

/// What one turn may spend on getting its request out.
#[derive(Clone)]
pub struct Attempts {
    policy: GatewayRetryPolicy,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
}

impl fmt::Debug for Attempts {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Attempts")
            .field("policy", &self.policy)
            .field("cancel", &self.cancel)
            .finish_non_exhaustive()
    }
}

impl Attempts {
    /// Up to `limit` tries, timed against `clock` and waited out on `timer`.
    #[must_use]
    pub fn new(limit: NonZeroUsize, clock: Arc<dyn Clock>, timer: Arc<dyn Timer>) -> Self {
        Self {
            policy: GatewayRetryPolicy::DEFAULT.with_attempt_limit(limit),
            clock,
            timer,
            cancel: CancelToken::new(),
        }
    }

    /// Gives every attempt together `timeout` rather than the usual budget.
    #[must_use]
    pub fn within(mut self, timeout: Duration) -> Self {
        self.policy = self.policy.with_setup_timeout(timeout);
        self
    }

    /// Runs under `policy`, which keeps its own attempt ceiling and deadlines.
    #[must_use]
    pub fn under(mut self, policy: GatewayRetryPolicy) -> Self {
        let current = self.policy;
        self.policy = current.retain_stricter_bounds(policy);
        self
    }

    /// Stops the ladder as soon as `cancel` is cancelled.
    #[must_use]
    pub fn stopped_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }
}

/// Where a request's credential comes from, asked fresh on every request.
///
/// This is that seam. A credential resolved after the provider was built, by `initialize` or by
/// a later OAuth refresh, reaches the very next request without reconstructing the provider
/// around it.
///
/// [`StreamProvider`] requires `Send + Sync`, so this does too: the seam is
/// shared through an [`Arc`], not an `Rc`, even though nothing here spawns an
/// OS thread.
pub trait CredentialSeam: fmt::Debug + Send + Sync {
    /// The credential to authenticate with, or `None` while nothing has
    /// resolved one yet.
    fn credential(&self) -> Option<Credential>;

    /// The authorization mode for the next gateway request.
    ///
    /// Existing native callers lend a credential directly. An embedded caller
    /// may instead bind the request to host authority without making secret
    /// bytes available to this crate.
    fn authorization(&self) -> Option<GatewayAuthorization> {
        self.credential().map(GatewayAuthorization::Direct)
    }

    /// The team this credential's requests are billed to, when the credential
    /// cannot name one itself.
    ///
    /// An `trogonai-agent login` token is scoped to an account rather than to a team, and
    /// the gateway answers a turn that does not name a team with HTTP 401. An
    /// API key carries its team already and answers `None` here.
    fn gateway_team(&self) -> Option<String> {
        None
    }
}

/// Authority available for one gateway request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayAuthorization {
    /// The runtime writes this credential into the request itself.
    Direct(Credential),
    /// The embedding host authorizes the request after validating its destination.
    HostManaged,
}

impl GatewayAuthorization {
    fn redact_error(&self, mut error: ProviderError) -> ProviderError {
        let Self::Direct(credential) = self else {
            return error;
        };
        let detail = match &mut error {
            ProviderError::Unauthorized(detail)
            | ProviderError::BadRequest(detail)
            | ProviderError::OutcomeUnknown(detail)
            | ProviderError::Malformed(detail) => Some(detail),
            ProviderError::Upstream { message, .. } | ProviderError::Transport { message, .. } => Some(message),
            ProviderError::QuotaExhausted | ProviderError::RateLimited { .. } | ProviderError::Cancelled => None,
        };
        if let Some(detail) = detail {
            *detail = redact_error_detail(detail, credential.expose());
        }
        error
    }
}

impl CredentialSeam for Credential {
    fn credential(&self) -> Option<Credential> {
        Some(self.clone())
    }
}

/// A [`StreamProvider`] that speaks to the Vercel AI Gateway over `transport`.
#[derive(Debug, Clone)]
pub struct GatewayProvider<T> {
    transport: T,
    endpoint: GatewayEndpoint,
    credential: Arc<dyn CredentialSeam>,
    team: Option<String>,
    session: Option<String>,
    attempts: Option<Attempts>,
    capture: Option<usize>,
}

impl<T> GatewayProvider<T> {
    /// Builds a provider against the hosted gateway.
    #[must_use]
    pub fn new(transport: T, credential: impl CredentialSeam + 'static) -> Self {
        Self {
            transport,
            endpoint: GatewayEndpoint::production(),
            credential: Arc::new(credential),
            team: None,
            session: None,
            attempts: None,
            capture: None,
        }
    }

    /// Sends requests to `endpoint` instead of the hosted gateway.
    #[must_use]
    pub fn at(mut self, endpoint: GatewayEndpoint) -> Self {
        self.endpoint = endpoint;
        self
    }

    /// Bills requests to a named team.
    #[must_use]
    pub fn billed_to(mut self, team: impl Into<String>) -> Self {
        let team = team.into();
        self.team = (!team.is_empty()).then_some(team);
        self
    }

    /// Remembers at most `bytes` of what a turn said.
    ///
    /// The events still carry every delta whole.
    #[must_use]
    pub const fn capturing_at_most(mut self, bytes: usize) -> Self {
        self.capture = Some(bytes);
        self
    }

    /// Asks again when a turn's request never left, and when it may still help.
    ///
    /// Only a turn is retried. Asking which models exist, what a catalog holds
    /// or what an account has left is a question the runtime can ask again itself, and a
    /// question that costs nothing is not worth a ladder.
    #[must_use]
    pub fn retrying(mut self, attempts: Attempts) -> Self {
        self.attempts = Some(attempts);
        self
    }

    /// Retries a turn that never left, and ends one whose stream goes silent.
    ///
    /// The ten-minute stall watch lives on the same attempts as the retry
    /// ladder, because that is where the clock, the timer, and cancellation
    /// are. A `limit` of zero still watches: there is nothing to send again,
    /// and the stream is still not allowed to wait forever.
    #[must_use]
    pub fn for_agent_stream(
        self,
        limit: usize,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
    ) -> Self {
        self.retrying(
            Attempts::new(NonZeroUsize::new(limit).unwrap_or(NonZeroUsize::MIN), clock, timer).stopped_by(cancel),
        )
    }

    /// Tags requests so the gateway can keep one conversation on one route.
    #[must_use]
    pub fn with_session_affinity(mut self, session: impl Into<String>) -> Self {
        let session = session.into();
        self.session = (!session.is_empty()).then_some(session);
        self
    }

    /// Where this provider sends its requests.
    #[must_use]
    pub const fn endpoint(&self) -> &GatewayEndpoint {
        &self.endpoint
    }

    /// The HTTP transport this provider sends through.
    #[must_use]
    pub fn transport(&self) -> &T {
        &self.transport
    }

    fn authorize(&self) -> Result<GatewayAuthorization, ProviderError> {
        self.credential
            .authorization()
            .ok_or_else(|| ProviderError::Unauthorized("no credential resolved for the gateway yet".to_owned()))
    }

    fn identify_as(&self, request: HttpRequest, authorization: &GatewayAuthorization) -> HttpRequest {
        let mut request = request.unredirected().header("user-agent", USER_AGENT);
        if let GatewayAuthorization::Direct(credential) = authorization {
            request = request.header("authorization", format!("Bearer {}", credential.expose()));
        }
        if let Some(team) = &self.team {
            request = request.header(TEAM_HEADER, team);
        }
        request
    }

    /// Says which application the request is on behalf of.
    ///
    /// The gateway's referrer analytics read these, and only a request that
    /// asks a model to do something is worth attributing that way.
    fn attribute(&self, request: HttpRequest) -> HttpRequest {
        request
            .header("HTTP-Referer", REFERER)
            .header("X-Title", "trogonai")
            .header("ai-gateway-protocol-version", PROTOCOL_VERSION)
    }

    /// Adds the per-turn headers the language model endpoint reads.
    fn describe_turn(&self, request: HttpRequest, model: &ModelId) -> HttpRequest {
        let mut request = request
            .header("ai-language-model-specification-version", SPECIFICATION_VERSION)
            .header("ai-language-model-id", model.as_str())
            .header("ai-language-model-streaming", "true");
        if let Some(session) = &self.session {
            request = request
                .header("x-session-id", session)
                .header("x-session-affinity", session);
        }
        request
    }
}

impl<T: HttpTransport> GatewayProvider<T> {
    /// Starts a turn through a host-owned delivery authority.
    ///
    /// The authority is consumed only after serialization succeeds and before
    /// the transport can observe the request.
    pub async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        self.stream_with_admission(request, Some(admission)).await
    }

    async fn stream_with_admission(
        &self,
        request: ProviderRequest,
        admission: Option<&dyn ProviderAdmission>,
    ) -> Result<EventStream, ProviderError> {
        if request.options.provider.service_tier.enabled() {
            crate::premium_latency::admit(
                request.options.provider.service_tier,
                trogonai_harness_types::ProviderId::Gateway,
                request.model.as_str(),
                trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast,
                &request.options.provider.routing,
            )
            .map_err(|error| ProviderError::BadRequest(error.to_string()))?;
            let catalog = self.model_catalog().await?;
            let capability = catalog.iter().find(|entry| entry.id == request.model).map_or(
                trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
                |entry| entry.premium_latency,
            );
            crate::premium_latency::admit(
                request.options.provider.service_tier,
                trogonai_harness_types::ProviderId::Gateway,
                request.model.as_str(),
                capability,
                &request.options.provider.routing,
            )
            .map_err(|error| ProviderError::BadRequest(error.to_string()))?;
        }
        let body = crate::request_body(&request).map_err(|error| ProviderError::BadRequest(error.to_string()))?;
        if let Some(admission) = admission {
            admission
                .admit()
                .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        }
        let provider_tool = crate::expected_provider_tool(&body);
        let authorization = self.authorize()?;
        let identified = self.identify_as(
            HttpRequest::post_json(self.endpoint.language_model_url(), Bytes::from(body)),
            &authorization,
        );
        let http = self.describe_turn(self.attribute(identified), &request.model);

        let completion = ResponseCompletion::default();
        let response = self
            .deliver(&http, &completion)
            .await
            .map_err(|error| authorization.redact_error(transport_error(error)))?;
        if !response.is_success() {
            return Err(refusal(response, &authorization).await);
        }
        let stall_watch = self.attempts.as_ref().map(|attempts| {
            StallWindow::for_agent_stream_with_policy(
                attempts.policy,
                Arc::clone(&attempts.clock),
                Arc::clone(&attempts.timer),
            )
            .watch(attempts.cancel.clone())
        });
        Ok(decode(
            response.body,
            provider_tool,
            self.capture,
            stall_watch,
            completion,
            authorization,
        ))
    }
}

async fn wait_for_retry(attempts: &Attempts, deadline: Duration, delay: Duration) -> Result<(), HttpError> {
    if attempts.cancel.is_cancelled() {
        return Err(HttpError::Cancelled);
    }
    let now = attempts.clock.elapsed();
    let remaining = deadline.saturating_sub(now);
    let wait = delay.min(remaining);
    if wait.is_zero() {
        return Ok(());
    }
    let sleep = attempts.timer.sleep(wait);
    let cancelled = attempts.cancel.cancelled();
    pin_mut!(sleep, cancelled);
    match select(cancelled, sleep).await {
        Either::Left(_) => Err(HttpError::Cancelled),
        Either::Right(_) => Ok(()),
    }
}

impl<T: HttpTransport> GatewayProvider<T> {
    /// Sends `request`, opening the connection again while that can still help.
    ///
    /// Two different things are asked again and they are decided apart: a connection that never
    /// carried the request is opened again while the setup budget lasts, and a gateway that
    /// answered with a status worth waiting on is asked again after the wait it named. A
    /// request that may already have been served is never sent twice, because the second send
    /// is billed as well as the first.
    ///
    /// Withdrawal and the budget are read before the attempt's outcome is, so a response that
    /// arrived after the window closed is a timeout rather than an answer.
    async fn deliver(&self, request: &HttpRequest, completion: &ResponseCompletion) -> Result<HttpResponse, HttpError> {
        let Some(attempts) = &self.attempts else {
            return self
                .transport
                .send_with_completion(request.clone(), completion.clone())
                .await;
        };

        let epoch = SetupEpoch::starting_at(
            attempts.clock.elapsed(),
            SetupTiming {
                timeout: attempts.policy.setup_timeout(),
            },
        );
        let limit = attempts.policy.attempt_limit();
        let mut attempt = 0;
        loop {
            if attempts.cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            if attempt > 0 && attempts.clock.elapsed() >= epoch.deadline {
                return Err(HttpError::Timeout);
            }
            attempt += 1;
            let sent = self
                .transport
                .send_with_completion(request.clone(), completion.clone())
                .await;
            let delivery = match &sent {
                Err(error) if error.is_retry_safe() => Delivery::DefinitelyUnsent,
                Ok(_) | Err(_) => Delivery::PossiblySent,
            };
            let (answered, outcome) = match sent {
                Ok(response) => (Some(response), SetupOutcome::Succeeded),
                Err(error) => (None, SetupOutcome::Failed(error)),
            };

            match decide_setup(SetupSnapshot {
                attempt,
                attempt_limit: limit,
                now: attempts.clock.elapsed(),
                deadline: epoch.deadline,
                cancelled: attempts.cancel.is_cancelled(),
                delivery,
                outcome,
            }) {
                SetupAction::Succeed => {
                    #[expect(
                        clippy::expect_used,
                        reason = "`decide_setup` answers `Succeed` only for `SetupOutcome::Succeeded`, which is built only beside a response"
                    )]
                    let response = answered.expect("a setup that succeeded is holding its response");
                    if attempt < limit
                        && !response.is_success()
                        && is_retryable_status(HttpStatus::new(response.status))
                    {
                        let wait = attempts.policy.delay_for_response(&response.headers, attempt - 1);
                        wait_for_retry(attempts, epoch.deadline, wait).await?;
                        continue;
                    }
                    return Ok(response);
                }
                SetupAction::Retry => {
                    let delay = attempts.policy.backoff_delay(attempt - 1);
                    wait_for_retry(attempts, epoch.deadline, delay).await?;
                }
                SetupAction::Fail(error) => return Err(error),
                SetupAction::Cancelled => return Err(HttpError::Cancelled),
            }
        }
    }
}

#[async_trait]
impl<T: HttpTransport> StreamProvider for GatewayProvider<T> {
    async fn premium_latency_capability(
        &self,
        model: &ModelId,
        routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<trogonai_harness_types::service_tier::PremiumLatencyCapability, ProviderError> {
        if crate::premium_latency::admit(
            ServiceTierPreference::Ultrafast,
            trogonai_harness_types::ProviderId::Gateway,
            model.as_str(),
            PremiumLatencyCapability::Ultrafast,
            routing,
        )
        .is_err()
        {
            return Ok(PremiumLatencyCapability::Unsupported);
        }
        let catalog = self.model_catalog().await?;
        Ok(catalog
            .iter()
            .find(|entry| entry.id == *model)
            .map_or(PremiumLatencyCapability::Unknown, |entry| entry.premium_latency))
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.stream_with_admission(request, None).await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        let catalog = self.catalog_body().await?;
        let entries = serde_json::from_str::<Value>(&catalog)
            .ok()
            .and_then(|catalog| catalog.get("data").cloned())
            .and_then(|data| match data {
                Value::Array(entries) => Some(entries),
                _ => None,
            })
            .ok_or_else(|| ProviderError::Malformed("the model catalog had no `data` array".to_owned()))?;

        Ok(entries.iter().filter_map(language_model).collect())
    }
}

impl<T: HttpTransport> GatewayProvider<T> {
    /// What every model this credential can reach is able to do.
    ///
    /// # Errors
    /// The same refusals and transport failures as [`StreamProvider::models`],
    /// and [`ProviderError::Malformed`] for a body that is not a catalog.
    pub async fn model_catalog(&self) -> Result<Vec<CatalogEntry>, ProviderError> {
        let body = self.catalog_body().await?;
        parse_catalog(&body, CatalogView::Full).map_err(|error| ProviderError::Malformed(error.to_string()))
    }

    async fn catalog_body(&self) -> Result<String, ProviderError> {
        let authorization = self.authorize()?;
        let http = self.identify_as(HttpRequest::get(self.endpoint.models_url()), &authorization);
        let response = self.transport.send(http).await.map_err(transport_error)?;
        if !response.is_success() {
            return Err(refusal(response, &authorization).await);
        }
        collect_whole_body(response.body, MAX_CATALOG_BYTES)
            .await
            .map_err(transport_error)?
            .map_err(|BodyTooLarge| {
                ProviderError::Malformed("the model catalog is larger than trogonai will read".to_owned())
            })
    }
}

/// The decoded answer to an already-encoded turn, whatever the gateway said.
///
/// Only a request that could not be delivered at all, or a stream that broke before it
/// finished, answers with a [`ProviderError`].
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedCompletion {
    /// The HTTP status the gateway answered with.
    pub status: HttpStatus,
    /// The decoded turn, or the default when the status refused it.
    pub completion: ProviderCompletion,
}

impl<T: HttpTransport> GatewayProvider<T> {
    /// Sends `payload`, already encoded as a request body, to `url`.
    ///
    /// `url` is taken as given rather than read off [`Self::endpoint`],
    /// because the callers this exists for each resolve their own
    /// destination before a turn is built: a permission review always talks
    /// to the hosted gateway, and a search worker's chat URL can be a test
    /// override that does not share the turn endpoint's shape.
    pub async fn send_prepared(
        &self,
        url: impl Into<String>,
        model: &ModelId,
        payload: &str,
    ) -> Result<PreparedCompletion, ProviderError> {
        let provider_tool = crate::expected_provider_tool(payload);
        let authorization = self.authorize()?;
        let identified = self.identify_as(
            HttpRequest::post_json(url, Bytes::copy_from_slice(payload.as_bytes())),
            &authorization,
        );
        let http = self.describe_turn(self.attribute(identified), model);

        let completion = ResponseCompletion::default();
        let response = self
            .deliver(&http, &completion)
            .await
            .map_err(|error| authorization.redact_error(transport_error(error)))?;
        let status = HttpStatus::new(response.status);
        if !response.is_success() {
            return Ok(PreparedCompletion {
                status,
                completion: ProviderCompletion::default(),
            });
        }

        let mut events = decode(
            response.body,
            provider_tool,
            self.capture,
            None,
            completion,
            authorization,
        );
        while let Some(event) = events.next().await {
            if let StreamEvent::Finished(completion) = event? {
                return Ok(PreparedCompletion {
                    status,
                    completion: *completion,
                });
            }
        }
        Err(ProviderError::Malformed(
            "stream ended before the turn completed".to_owned(),
        ))
    }
}

#[async_trait]
impl<T: HttpTransport> CatalogSource for GatewayProvider<T> {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let response = self
            .transport
            .send(self.ask_for_catalog(request))
            .await
            .map_err(|error| catalog_request_failure(&error))?;

        let status = HttpStatus::new(response.status);
        if !status.is_ok() {
            return Err(failure_for_http_status(status));
        }

        let body = collect_whole_body(response.body, MAX_CATALOG_BYTES)
            .await
            .map_err(|error| catalog_request_failure(&error))?
            .map_err(|BodyTooLarge| CatalogFailureError::new(FailureCategory::MalformedResponse))?;

        parse_catalog(&body, request.view).map_err(|_| CatalogFailureError::new(FailureCategory::MalformedResponse))
    }
}

#[async_trait]
impl<T: HttpTransport> CreditsSource for GatewayProvider<T> {
    async fn look_up(&self, request: &CreditsRequest<'_>) -> CreditsReport {
        let Ok(response) = self.transport.send(self.ask_for_credits(request)).await else {
            return CreditsReport::failed(CREDITS_UNREACHABLE);
        };
        let status = HttpStatus::new(response.status);
        let Ok(body) = collect_body(response.body, MAX_CREDITS_BYTES).await else {
            return CreditsReport::failed(CREDITS_UNREACHABLE);
        };
        if !status.is_ok() {
            return CreditsReport::failed(crate::error_message(status, &body));
        }
        credits_report(&body)
    }
}

/// Reads whichever of the three fields the gateway named.
///
/// A body with none of them is kept whole rather than reported as nothing: the
/// gateway answered, and what it said is the only thing a person can act on
/// when the runtime has stopped recognising it.
fn credits_report(body: &str) -> CreditsReport {
    let Ok(document) = serde_json::from_str::<Value>(body) else {
        return CreditsReport::failed(CREDITS_UNREADABLE);
    };
    let Some(fields) = document.as_object() else {
        return CreditsReport::failed(CREDITS_UNEXPECTED);
    };
    let named = |name: &str| fields.get(name).and_then(Value::as_str).map(str::to_owned);
    let (balance, used, plan) = (named("balance"), named("used"), named("plan"));
    let recognised_nothing = balance.is_none() && used.is_none() && plan.is_none();
    CreditsReport::Reported {
        balance,
        used,
        plan,
        raw_json: recognised_nothing.then(|| body.to_owned()),
    }
}

impl<T> GatewayProvider<T> {
    /// Builds the credits request for whoever is asking.
    ///
    /// The team goes in the query and never in the header, which is the reverse
    /// of every other endpoint: this one reads `teamId` and ignores the header,
    /// because an trogonai-agent login reaches several teams and the endpoint refuses a
    /// request that does not say which. A key carries its own team and names
    /// none here.
    fn ask_for_credits(&self, request: &CreditsRequest<'_>) -> HttpRequest {
        let mut url = format!("{}{}", self.endpoint.origin(), CREDITS_PATH);
        if let Some(tenant) = request.tenant {
            url.push_str("?teamId=");
            url.push_str(tenant.as_str());
        }
        let http = HttpRequest::get(url).header("user-agent", USER_AGENT);
        match request.credential {
            Some(credential) => http.header("authorization", format!("Bearer {}", credential.expose())),
            None => http,
        }
    }
}

/// Checks a pasted key by asking the gateway for something only a key can read.
///
/// This is not [`GatewayProvider`]: that one is built around the credential the runtime
/// is already using, and the whole point of a check is that the key under test
/// is not that one yet.
#[derive(Debug, Clone)]
pub struct GatewayKeyCheck<T> {
    /// Where to ask.
    endpoint: GatewayEndpoint,
    /// What to ask over.
    transport: T,
}

impl<T> GatewayKeyCheck<T> {
    /// A check against the hosted gateway.
    pub const fn new(transport: T, endpoint: GatewayEndpoint) -> Self {
        Self { endpoint, transport }
    }
}

#[async_trait]
impl<T: HttpTransport> ApiKeyValidator for GatewayKeyCheck<T> {
    async fn validate(&self, api_key: &Credential) -> ApiKeyVerdict {
        let http = HttpRequest::get(format!("{}{}", self.endpoint.origin(), KEY_CHECK_PATH))
            .header("user-agent", USER_AGENT)
            .header("authorization", format!("Bearer {}", api_key.expose()));
        match self.transport.send(http).await {
            Ok(response) => verdict_for(HttpStatus::new(response.status)),
            Err(_) => ApiKeyVerdict::Unavailable,
        }
    }
}

/// What a status says about the key that produced it.
///
/// Only a refusal is the key's fault. Anything else is the gateway having a bad
/// day, and refusing to store a key over that would make an outage look like a
/// typo.
const fn verdict_for(status: HttpStatus) -> ApiKeyVerdict {
    if status.is_ok() {
        ApiKeyVerdict::Accepted
    } else if status.denies_access() {
        ApiKeyVerdict::Refused
    } else {
        ApiKeyVerdict::Unavailable
    }
}

/// What a request that never came back says about whether to ask again.
///
/// A host here reports a transport failure without saying which, so both answer retryable: the
/// catalog is a GET that changes nothing, and the cost of asking again is one request.
fn catalog_request_failure(error: &HttpError) -> CatalogFailureError {
    let category = match error {
        HttpError::Cancelled => FailureCategory::Cancellation,
        HttpError::Timeout | HttpError::StreamStalled | HttpError::Transport { .. } | HttpError::InvalidRequest(_) => {
            FailureCategory::Transport
        }
    };
    CatalogFailureError {
        category,
        http_status: None,
        retryable: matches!(
            error,
            HttpError::Timeout | HttpError::StreamStalled | HttpError::Transport { .. }
        ),
    }
}

impl<T> GatewayProvider<T> {
    /// Builds the catalog request `access` is authorized to make.
    ///
    /// The team reaches the gateway one way or the other, never both: a login
    /// names it in the query, because the token is scoped to the person rather
    /// than the team, and every other credential names it in the header, where
    /// the gateway reads it as the account the key belongs to. A team that
    /// would need escaping to sit in a URL is dropped instead of sent, since a
    /// catalog for the wrong team is worse than a catalog for none.
    fn ask_for_catalog(&self, request: &CatalogRequest<'_>) -> HttpRequest {
        let mut url = format!("{}{}", self.endpoint.origin(), request.endpoint);
        if request.access.credential_source() == Some(CredentialSource::TrogonaiLogin)
            && let Some(team) = request.access.team_context()
            && let Ok(team) = TeamId::parse(team)
        {
            url.push_str("?teamId=");
            url.push_str(team.as_str());
        }

        let mut http = HttpRequest::get(url).header("user-agent", USER_AGENT);
        if let Some(credential) = request.access.authorization_credential() {
            http = http.header("authorization", format!("Bearer {}", credential.expose()));
        }
        if request.access.credential_source() != Some(CredentialSource::TrogonaiLogin)
            && let Some(team) = request.access.team_context()
        {
            http = http.header(TEAM_HEADER, team);
        }
        http
    }
}

/// Reads one catalog entry, skipping anything that is not a language model.
fn language_model(entry: &Value) -> Option<ModelId> {
    let entry = entry.as_object()?;
    if let Some(kind) = entry.get("type").and_then(Value::as_str)
        && !kind.eq_ignore_ascii_case("language")
    {
        return None;
    }
    ModelId::new(entry.get("id").and_then(Value::as_str)?).ok()
}

/// Turns a response body into the turn's events.
fn decode(
    body: ResponseBody,
    provider_tool: Option<trogonai_harness_types::ToolName>,
    capture: Option<usize>,
    stall_watch: Option<StreamStallWatch>,
    completion: ResponseCompletion,
    authorization: GatewayAuthorization,
) -> EventStream {
    struct State {
        body: Option<ResponseBody>,
        completion: ResponseCompletion,
        decoder: StreamDecoder,
        queue: VecDeque<StreamEvent>,
        exhausted: bool,
        stall_watch: Option<StreamStallWatch>,
        authorization: GatewayAuthorization,
    }

    let state = State {
        body: Some(body),
        completion,
        stall_watch,
        decoder: {
            let decoder = match provider_tool {
                Some(tool) => StreamDecoder::new().expecting_provider_tool(tool),
                None => StreamDecoder::new(),
            };
            let decoder = match &authorization {
                GatewayAuthorization::Direct(credential) => decoder.redacting_diagnostics(credential.clone()),
                GatewayAuthorization::HostManaged => decoder,
            };
            match capture {
                Some(bytes) => decoder.capturing_at_most(bytes),
                None => decoder,
            }
        },
        queue: VecDeque::new(),
        exhausted: false,
        authorization,
    };

    Box::pin(futures_util::stream::unfold(state, |mut state| async move {
        loop {
            if state.body.is_some()
                && state
                    .stall_watch
                    .as_ref()
                    .is_some_and(|watch| watch.cancel.is_cancelled())
            {
                state.exhausted = true;
                state.queue.clear();
                state.body.take();
                return Some((Err(ProviderError::Cancelled), state));
            }
            if let Some(event) = state.queue.pop_front() {
                if let StreamEvent::Finished(completion) = &event {
                    if completion
                        .finish_reason
                        .is_some_and(|reason| reason != trogonai_harness_types::FinishReason::ProviderError)
                    {
                        state.completion.succeed();
                    }
                    state.exhausted = true;
                    state.body.take();
                }
                return Some((Ok(event), state));
            }
            if state.exhausted {
                return None;
            }
            // Every path that drops the body also marks the stream exhausted.
            let body = state.body.as_mut()?;
            let chunk_result = if let Some(watch) = state.stall_watch.as_mut() {
                match watch.next_chunk(body).await {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        state.exhausted = true;
                        state.body.take();
                        return Some((Err(state.authorization.redact_error(transport_error(error))), state));
                    }
                }
            } else {
                body.next().await
            };
            let pushed = match chunk_result {
                Some(Ok(chunk)) => {
                    if let Some(watch) = state.stall_watch.as_mut() {
                        watch.mark_progress();
                    }
                    state.decoder.push(&chunk)
                }
                Some(Err(error)) => {
                    state.exhausted = true;
                    state.body.take();
                    return Some((Err(state.authorization.redact_error(transport_error(error))), state));
                }
                None => {
                    state.exhausted = true;
                    state.decoder.end()
                }
            };
            match pushed {
                Ok(events) => state.queue.extend(events),
                Err(error) => {
                    state.exhausted = true;
                    state.body.take();
                    return Some((Err(state.authorization.redact_error(error)), state));
                }
            }
            if state.decoder.is_settled() {
                state.exhausted = true;
            }
        }
    }))
}

/// Turns a non-success response into the error a retry policy can read.
///
/// The body is read first and only then classified, because a gateway that
/// refuses a request explains why in the body and a status alone is not enough
/// for a person to act on. A server that quotes the request's own key back
/// does not get to put it in the message.
async fn refusal(response: HttpResponse, authorization: &GatewayAuthorization) -> ProviderError {
    let status = response.status;
    let retry_after = response
        .headers
        .get("retry-after")
        .and_then(|value| retry_after_seconds(value))
        .map(Duration::from_secs);
    let detail = read_body(response.body, MAX_ERROR_BODY_BYTES).await.unwrap_or_default();
    let detail = match authorization {
        GatewayAuthorization::Direct(credential) => redact_error_detail(&detail, credential.expose()),
        GatewayAuthorization::HostManaged => detail,
    };
    let message = crate::error_message(status.into(), &detail);

    match status {
        401 | 403 => ProviderError::Unauthorized(message),
        429 if refuses_for_quota(status, &detail) => ProviderError::QuotaExhausted,
        429 => ProviderError::RateLimited { retry_after },
        400 if crate::failure::provider_rejected_request_size(&detail) => {
            ProviderError::Upstream { status: 413, message }
        }
        400 | 404 | 422 => ProviderError::BadRequest(message),
        _ => ProviderError::Upstream { status, message },
    }
}

/// Collects a body into text, stopping once it is longer than the runtime will read.
async fn read_body(body: ResponseBody, limit: usize) -> Result<String, ProviderError> {
    collect_body(body, limit).await.map_err(transport_error)
}

/// Reads at most `limit` bytes of a body, reporting the host's own failure.
async fn collect_body(body: ResponseBody, limit: usize) -> Result<String, HttpError> {
    let (collected, _) = collect_bytes(body, limit).await?;
    Ok(String::from_utf8_lossy(&collected).into_owned())
}

/// Reads a body that is only useful whole, so one longer than `limit` is an
/// error rather than a silently cut document.
pub(super) async fn collect_whole_body(
    body: ResponseBody,
    limit: usize,
) -> Result<Result<String, BodyTooLarge>, HttpError> {
    let (collected, truncated) = collect_bytes(body, limit).await?;
    if truncated {
        return Ok(Err(BodyTooLarge));
    }
    Ok(Ok(String::from_utf8_lossy(&collected).into_owned()))
}

pub(super) struct BodyTooLarge;

async fn collect_bytes(mut body: ResponseBody, limit: usize) -> Result<(Vec<u8>, bool), HttpError> {
    let mut collected = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        let room = limit.saturating_sub(collected.len());
        if chunk.len() > room {
            collected.extend_from_slice(&chunk[..room]);
            return Ok((collected, true));
        }
        collected.extend_from_slice(&chunk);
    }
    Ok((collected, false))
}

/// Carries what a transport failure proved about how far the request got.
fn transport_error(error: HttpError) -> ProviderError {
    match error {
        HttpError::Cancelled => ProviderError::Cancelled,
        HttpError::InvalidRequest(message) => ProviderError::BadRequest(message),
        HttpError::Timeout => ProviderError::Transport {
            message: "the gateway did not answer in time".to_owned(),
            failure: NetworkFailure {
                cause: NetworkFailureCause::TransportInterrupted,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
        },
        HttpError::StreamStalled => ProviderError::Transport {
            message: "the gateway stream stalled".to_owned(),
            failure: NetworkFailure {
                cause: NetworkFailureCause::StreamStalled,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
        },
        HttpError::Transport {
            message,
            possibly_delivered,
        } => {
            let delivery = if possibly_delivered {
                trogonai_harness_contracts::provider::Delivery::PossiblySent
            } else {
                trogonai_harness_contracts::provider::Delivery::DefinitelyUnsent
            };
            let cause = if crate::retry::is_connectivity_failure(&HttpError::Transport {
                message: message.clone(),
                possibly_delivered,
            }) {
                NetworkFailureCause::ConnectivityLost
            } else {
                NetworkFailureCause::TransportInterrupted
            };
            ProviderError::Transport {
                message,
                failure: NetworkFailure { cause, delivery },
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod retry_after_tests;
