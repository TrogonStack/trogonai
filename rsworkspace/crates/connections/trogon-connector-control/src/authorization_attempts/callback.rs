//! Interactive OAuth callback orchestration (ADR#0094 Decisions 2, 4 and 7).
//!
//! The gateway verifies the platform session and forwards the provider form
//! response with the verified session context. This module verifies the signed
//! state, the browser binding cookie and the session initiator, wins the
//! single-use callback claim, commits the write-ahead exchange intent, and
//! sends the code to custody exactly once. The code, the signed state and the
//! provider error text never enter an attempt event.

use attempts_v1::ProviderOauthError as Error;
use exchange_v1::__buffa::oneof::exchange_authorization_code_response::Result as ExchangeResult;
use trogonai_proto::secrets::credentials::v1alpha1::TokenEndpointError as TokenError;

use std::sync::Arc;

use trogon_decider::DecisionError;
use trogon_decider_runtime::CommandId;
use trogonai_proto::connections::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_proto::connections::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::secrets::exchange::v1alpha1 as exchange_v1;
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

use super::decider::{AttemptTransition, AuthorizationAttemptCommandError};
use super::store::{AttemptStore, AuthorizationAttemptStoreError};

use super::constants::CALLBACK_COMMAND_NAMESPACE;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallbackError {
    #[error("invalid callback request: {0}")]
    InvalidRequest(String),
    #[error("callback boundary is unavailable: {0}")]
    Unavailable(String),
    #[error("internal callback failure: {0}")]
    Internal(String),
}

/// Verified authentication context for the browser that started the consent.
///
/// The gateway establishes this from the platform session. It is never taken
/// from callback query parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackSession {
    pub tenant_account_id: String,
    pub principal_id: String,
}

/// One provider callback delivery.
///
/// `delivery_id` identifies this HTTP delivery. It must be fresh for every
/// callback request, including a browser retry, so exactly one delivery can win
/// the single-use claim. It is not an authentication input.
#[derive(Clone, PartialEq, Eq)]
pub struct CallbackRequest {
    pub delivery_id: String,
    pub state: String,
    pub code: Option<String>,
    pub provider_error: Option<String>,
    pub response_issuer: Option<String>,
    pub response_client_id: Option<String>,
    pub browser_cookie: Option<String>,
    pub session: CallbackSession,
}

impl std::fmt::Debug for CallbackRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackRequest")
            .field("delivery_id", &self.delivery_id)
            .field("state", &"<redacted>")
            .field("code", &self.code.as_ref().map(|_| "<redacted>"))
            .field("provider_error", &self.provider_error.as_ref().map(|_| "<redacted>"))
            .field("response_issuer", &self.response_issuer.as_ref().map(|_| "<redacted>"))
            .field(
                "response_client_id",
                &self.response_client_id.as_ref().map(|_| "<redacted>"),
            )
            .field("browser_cookie", &self.browser_cookie.as_ref().map(|_| "<redacted>"))
            .field("session", &self.session)
            .finish()
    }
}

/// Claims recovered from a state token whose signature, audience and expiry
/// were verified by the platform state-signing authority.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedCallbackState {
    pub attempt_id: types::AuthorizationAttemptId,
    pub state_nonce_id: attempts_v1::StateNonceId,
    pub state_signing_version: attempts_v1::StateSigningKeyVersion,
}

/// Server-side verification of the signed state (ADR#0094 Decision 2).
///
/// `Ok(None)` means the state is unknown, malformed, expired, for another
/// audience, or signed by a revoked key. The caller answers it exactly like an
/// unknown state.
pub trait CallbackStateVerifier {
    type Error: std::error::Error + Send + Sync + 'static;

    fn verify(&self, state: &str) -> impl Future<Output = Result<Option<VerifiedCallbackState>, Self::Error>> + Send;
}

/// Server-side derivation of the browser and session bindings (ADR#0094
/// Decision 7). Neither digest is accepted from callback input.
pub trait CallbackBindings {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Keyed digest of the presented `__Host-` browser binding cookie.
    fn browser_digest(
        &self,
        cookie_value: &str,
    ) -> impl Future<Output = Result<Option<attempts_v1::BrowserBindingDigest>, Self::Error>> + Send;

    /// Recomputes the initiator binding with the key version pinned by the
    /// attempt. `Ok(None)` means the version is unknown or revoked.
    fn initiator_binding(
        &self,
        key_version: u32,
        session: &CallbackSession,
        attempt_id: &types::AuthorizationAttemptId,
    ) -> impl Future<Output = Result<Option<attempts_v1::SessionInitiatorBinding>, Self::Error>> + Send;
}

/// Resolves the token endpoint origin from the attempt's pinned release or
/// discovery snapshot. It never performs a fresh discovery fetch. A response
/// client ID must exactly match the client pinned by the attempt.
pub trait CallbackExchangeRoutes {
    type Error: std::error::Error + Send + Sync + 'static;

    fn exchange_origin(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        response_client_id: Option<&str>,
    ) -> impl Future<Output = Result<Option<attempts_v1::ExchangeOrigin>, Self::Error>> + Send;
}

/// The callback code and signed state sealed to the secrets service xkey.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedCallbackMaterial {
    pub xkey_sealed_code: Vec<u8>,
    pub xkey_sealed_state: Vec<u8>,
}

impl std::fmt::Debug for SealedCallbackMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedCallbackMaterial")
            .field("xkey_sealed_code", &"<redacted>")
            .field("xkey_sealed_state", &"<redacted>")
            .finish()
    }
}

/// Seals callback material to the custody receiver (ADR#0094 Decision 7).
pub trait CallbackSealer {
    type Error: std::error::Error + Send + Sync + 'static;

    fn seal(&self, code: &str, state: &str)
    -> impl Future<Output = Result<SealedCallbackMaterial, Self::Error>> + Send;
}

/// Typed port to the custody broker's `ExchangeAuthorizationCode` operation.
/// The broker consumes the capsule, performs the token request and stages the
/// bundle; this crate never calls a provider token endpoint itself.
pub trait AuthorizationCodeExchanger {
    type Error: std::error::Error + Send + Sync + 'static;

    fn exchange(
        &self,
        request: exchange_v1::ExchangeAuthorizationCodeRequest,
    ) -> impl Future<Output = Result<exchange_v1::ExchangeAuthorizationCodeResponse, Self::Error>> + Send;
}

/// Classifies attempt-store failures at the callback boundary.
pub trait CallbackStoreError: std::error::Error {
    /// True when the failure is a property of this callback (unknown attempt,
    /// lost claim, binding rejection) rather than an unavailable store.
    fn is_callback_rejection(&self) -> bool;
}

impl CallbackStoreError for AuthorizationAttemptStoreError {
    fn is_callback_rejection(&self) -> bool {
        matches!(
            self,
            Self::Conflict
                | Self::IdentityMismatch
                | Self::InvalidStreamId(_)
                | Self::Command(
                    AuthorizationAttemptCommandError::CallbackRejected
                        | AuthorizationAttemptCommandError::LifecycleConflict
                        | AuthorizationAttemptCommandError::NotFound
                        | AuthorizationAttemptCommandError::IdentityMismatch
                )
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallbackReply {
    /// Unknown, malformed, expired, mis-bound or replayed callback. The HTTP
    /// edge must emit one neutral response for every such case.
    Neutral,
    Claimed(ClaimedCallback),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClaimedCallback {
    pub attempt_id: types::AuthorizationAttemptId,
    pub connection_id: types::ConnectionId,
    pub stream_revision: u64,
    pub outcome: CallbackOutcome,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallbackOutcome {
    /// Custody staged the bundle. Identity probing, account claim, activation
    /// and completion continue from the attempt's durable state.
    ExchangeStaged { staged_bundle_ref: SecretVersionRef },
    /// The attempt reached a terminal failure without a provider exchange
    /// being replayed.
    Failed {
        reason: attempts_v1::AuthorizationFailureReason,
        provider_error: Option<attempts_v1::ProviderOauthError>,
    },
    /// The exchange outcome is unknown. `RecordExchangeUnknown` is durable and
    /// reconciliation asks custody whether a staged bundle exists.
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// The attempt is still AwaitingConsent; no callback claimed it.
    NotClaimed,
    /// A claimed attempt had no exchange intent; it failed without a send.
    Failed,
    /// An exchange intent exists and its outcome was marked unknown.
    OutcomeUnknown,
    /// The attempt was already terminal or OutcomeUnknown.
    Unchanged,
}

pub struct CallbackService<S, V, B, R, Se, X> {
    parent: types::ProjectResourceParent,
    store: S,
    state: V,
    bindings: B,
    routes: R,
    sealer: Se,
    exchanger: X,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl<S, V, B, R, Se, X> CallbackService<S, V, B, R, Se, X>
where
    S: AttemptStore,
    S::Error: CallbackStoreError,
    V: CallbackStateVerifier,
    B: CallbackBindings,
    R: CallbackExchangeRoutes,
    Se: CallbackSealer,
    X: AuthorizationCodeExchanger,
{
    pub fn new(
        parent: types::ProjectResourceParent,
        store: S,
        state: V,
        bindings: B,
        routes: R,
        sealer: Se,
        exchanger: X,
    ) -> Self {
        Self {
            parent,
            store,
            state,
            bindings,
            routes,
            sealer,
            exchanger,
            clock: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs() as i64)
                    .unwrap_or_default()
            }),
        }
    }

    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// The custody project this service is bound to.
    pub const fn parent(&self) -> &types::ProjectResourceParent {
        &self.parent
    }

    /// Handles one callback delivery.
    ///
    /// A delivery that does not win the claim returns [`CallbackReply::Neutral`]
    /// and has no effect. The winning delivery commits `ClaimOAuthCallback`,
    /// then `StartCodeExchange`, before invoking the broker once.
    pub async fn handle(&self, request: CallbackRequest) -> Result<CallbackReply, CallbackError> {
        if request.delivery_id.is_empty()
            || request.state.is_empty()
            || request.session.tenant_account_id.is_empty()
            || request.session.principal_id.is_empty()
            || request.browser_cookie.as_deref().is_none_or(str::is_empty)
        {
            return Ok(CallbackReply::Neutral);
        }
        let Some(verified) = self
            .state
            .verify(&request.state)
            .await
            .map_err(|error| CallbackError::Unavailable(error.to_string()))?
        else {
            return Ok(CallbackReply::Neutral);
        };
        self.handle_verified(verified, request).await
    }

    /// Continues a callback whose signed state the gateway already verified.
    ///
    /// The caller must pass the exact result of [`CallbackStateVerifier`] for
    /// `request.state`; the raw state is still required because it is sealed to
    /// custody with the code. Keeping verification in the gateway lets it route
    /// the attempt to its custody project without verifying twice.
    pub(crate) async fn handle_verified(
        &self,
        verified: VerifiedCallbackState,
        request: CallbackRequest,
    ) -> Result<CallbackReply, CallbackError> {
        if request.delivery_id.is_empty()
            || request.state.is_empty()
            || request.session.tenant_account_id.is_empty()
            || request.session.principal_id.is_empty()
            || request.browser_cookie.as_deref().is_none_or(str::is_empty)
        {
            return Ok(CallbackReply::Neutral);
        }
        if verified.attempt_id.value.is_empty()
            || verified.state_nonce_id.value.is_empty()
            || verified.state_signing_version.value == 0
        {
            return Ok(CallbackReply::Neutral);
        }

        let attempt_id = verified.attempt_id.value.clone();
        let (attempt_state, revision) = match self.store.load_attempt(&self.parent, &attempt_id).await {
            Ok(loaded) => loaded,
            Err(error) if error.is_callback_rejection() => return Ok(CallbackReply::Neutral),
            Err(error) => return Err(CallbackError::Unavailable(error.to_string())),
        };
        let Some(attempt) = attempt_state.present() else {
            return Ok(CallbackReply::Neutral);
        };
        let Some(revision) = revision else {
            return Ok(CallbackReply::Neutral);
        };
        if attempt.phase.as_known() != Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent) {
            return Ok(CallbackReply::Neutral);
        }
        if self.is_expired(attempt) {
            return Ok(CallbackReply::Neutral);
        }
        let Some(target) = attempt.target.as_option() else {
            return Ok(CallbackReply::Neutral);
        };
        let Some(connection_id) = target.connection_id.as_option().cloned() else {
            return Ok(CallbackReply::Neutral);
        };
        let Some(recorded_callback) = attempt.callback.as_option() else {
            return Ok(CallbackReply::Neutral);
        };
        let Some(pinned_initiator) = recorded_callback.initiator_binding.as_option() else {
            return Ok(CallbackReply::Neutral);
        };
        let Some(browser_digest) = self
            .bindings
            .browser_digest(request.browser_cookie.as_deref().unwrap_or_default())
            .await
            .map_err(|error| CallbackError::Unavailable(error.to_string()))?
        else {
            return Ok(CallbackReply::Neutral);
        };
        let Some(initiator_binding) = self
            .bindings
            .initiator_binding(pinned_initiator.key_version, &request.session, &verified.attempt_id)
            .await
            .map_err(|error| CallbackError::Unavailable(error.to_string()))?
        else {
            return Ok(CallbackReply::Neutral);
        };

        let claim = attempts_v1::ClaimOAuthCallback {
            attempt_id: verified.attempt_id.clone().into(),
            state_nonce_id: verified.state_nonce_id.clone().into(),
            state_signing_version: verified.state_signing_version.clone().into(),
            browser_binding_digest: browser_digest.into(),
            response_issuer: request
                .response_issuer
                .as_ref()
                .map(|issuer| types::Issuer { value: issuer.clone() })
                .into(),
            initiator_binding: initiator_binding.into(),
            resource_parent: self.parent.clone().into(),
        };
        let claim_transition = AttemptTransition::ClaimCallback(claim);
        if let Err(error) = trogon_decider::evaluate_decision(attempt_state.clone(), &claim_transition) {
            return match error {
                DecisionError::Decide(_) => Ok(CallbackReply::Neutral),
                DecisionError::Evolve(error) => Err(CallbackError::Internal(error.to_string())),
            };
        }
        let exchange_origin =
            if request.code.as_deref().is_some_and(|code| !code.is_empty()) && request.provider_error.is_none() {
                let Some(origin) = self
                    .routes
                    .exchange_origin(attempt, request.response_client_id.as_deref())
                    .await
                    .map_err(|error| CallbackError::Unavailable(error.to_string()))?
                else {
                    return Ok(CallbackReply::Neutral);
                };
                Some(origin)
            } else {
                None
            };
        if self.is_expired(attempt) {
            return Ok(CallbackReply::Neutral);
        }
        // A recovered append can authorize only the handler that attempted it.
        let claim_id = CommandId::new(uuid::Uuid::new_v4());
        let claimed_revision = match self
            .store
            .transition_attempt(claim_id, claim_transition, revision)
            .await
        {
            Ok(revision) => revision,
            Err(error) => match self
                .store
                .recover_attempt_command(&self.parent, &attempt_id, claim_id)
                .await
            {
                Ok(Some(revision)) => revision,
                Ok(None) => {
                    if error.is_callback_rejection()
                        || self
                            .phase_is_not(&attempt_id, attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
                            .await
                    {
                        return Ok(CallbackReply::Neutral);
                    }
                    return Err(CallbackError::Unavailable(error.to_string()));
                }
                Err(_) => return Err(CallbackError::Unavailable(error.to_string())),
            },
        };

        if let Some(raw_error) = request.provider_error.as_deref().filter(|error| !error.is_empty()) {
            let provider_error = normalize_provider_error(raw_error);
            return self
                .fail_claimed(
                    &verified.attempt_id,
                    &connection_id,
                    attempts_v1::AuthorizationFailureReason::ProviderAuthorizationError,
                    Some(provider_error),
                    claimed_revision,
                    &request.delivery_id,
                )
                .await;
        }
        let (Some(code), Some(exchange_origin)) = (request.code.as_deref(), exchange_origin) else {
            return self
                .fail_claimed(
                    &verified.attempt_id,
                    &connection_id,
                    attempts_v1::AuthorizationFailureReason::ExchangeInputLost,
                    None,
                    claimed_revision,
                    &request.delivery_id,
                )
                .await;
        };

        let start = attempts_v1::StartCodeExchange {
            attempt_id: verified.attempt_id.clone().into(),
            exchange_origin: exchange_origin.into(),
            resource_parent: self.parent.clone().into(),
        };
        let start_id = CommandId::derive(&claim_id.as_uuid(), b"start");
        let started_revision = match self
            .store
            .transition_attempt(start_id, AttemptTransition::StartExchange(start), claimed_revision)
            .await
        {
            Ok(revision) => revision,
            Err(error) => match self
                .store
                .recover_attempt_command(&self.parent, &attempt_id, start_id)
                .await
            {
                Ok(Some(revision)) => revision,
                Ok(None) => {
                    if error.is_callback_rejection()
                        || self
                            .phase_is_not(&attempt_id, attempts_v1::AuthorizationAttemptPhase::CallbackClaimed)
                            .await
                    {
                        return Ok(CallbackReply::Neutral);
                    }
                    return Err(CallbackError::Unavailable(error.to_string()));
                }
                Err(_) => return Err(CallbackError::Unavailable(error.to_string())),
            },
        };

        let sealed = match self.sealer.seal(code, &request.state).await {
            Ok(sealed) if !sealed.xkey_sealed_code.is_empty() && !sealed.xkey_sealed_state.is_empty() => sealed,
            Ok(_) | Err(_) => {
                return self
                    .fail_exchanging(
                        &verified.attempt_id,
                        &connection_id,
                        attempts_v1::AuthorizationFailureReason::ExchangeInputLost,
                        None,
                        started_revision,
                        &request.delivery_id,
                    )
                    .await;
            }
        };

        let request_proto = attempt.request.as_option().cloned();
        let exchange_request = exchange_v1::ExchangeAuthorizationCodeRequest {
            attempt_ref: types::AuthorizationAttemptRef {
                attempt_id: verified.attempt_id.clone().into(),
                resource_parent: self.parent.clone().into(),
            }
            .into(),
            capsule_ref: attempt.capsule_ref.clone(),
            provider_app: target.provider_app.clone(),
            connector_release: target.connector_release.clone(),
            authorization_server_metadata_digest: request_proto
                .as_ref()
                .and_then(|request| request.discovery.as_option())
                .and_then(|discovery| discovery.authorization_server_metadata_digest.as_option())
                .cloned()
                .into(),
            redirect_uri: request_proto
                .as_ref()
                .and_then(|request| request.redirect_uri.as_option())
                .map(|uri| uri.value.clone())
                .unwrap_or_default(),
            resource: request_proto
                .as_ref()
                .and_then(|request| request.resource.as_option())
                .cloned()
                .into(),
            xkey_sealed_code: sealed.xkey_sealed_code,
            xkey_sealed_state: sealed.xkey_sealed_state,
        };

        match self.exchanger.exchange(exchange_request).await {
            Ok(response) => {
                self.settle_exchange(
                    &verified.attempt_id,
                    &connection_id,
                    &request.session.principal_id,
                    response,
                    started_revision,
                    &request.delivery_id,
                )
                .await
            }
            Err(_) => {
                self.mark_outcome_unknown(
                    &verified.attempt_id,
                    &connection_id,
                    started_revision,
                    &request.delivery_id,
                )
                .await
            }
        }
    }

    /// Recovers an attempt whose callback delivery stopped between durable
    /// steps. It never sends an exchange: a claimed attempt that never wrote
    /// StartCodeExchange fails as input lost, and an Exchanging attempt becomes
    /// OutcomeUnknown for reconciliation.
    ///
    /// The caller must only invoke this for attempts whose delivery is no
    /// longer in flight (for example a reaper over expired attempts).
    pub async fn recover(&self, attempt_id: &str) -> Result<RecoveryOutcome, CallbackError> {
        if attempt_id.is_empty() {
            return Ok(RecoveryOutcome::NotClaimed);
        }
        let (attempt_state, revision) = match self.store.load_attempt(&self.parent, attempt_id).await {
            Ok(loaded) => loaded,
            Err(error) if error.is_callback_rejection() => return Ok(RecoveryOutcome::NotClaimed),
            Err(error) => return Err(CallbackError::Unavailable(error.to_string())),
        };
        let Some(attempt) = attempt_state.present() else {
            return Ok(RecoveryOutcome::NotClaimed);
        };
        let Some(revision) = revision else {
            return Ok(RecoveryOutcome::NotClaimed);
        };
        let Some(attempt_id_proto) = attempt.attempt_id.as_option().cloned() else {
            return Ok(RecoveryOutcome::NotClaimed);
        };
        match attempt.phase.as_known() {
            Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent) => Ok(RecoveryOutcome::NotClaimed),
            Some(attempts_v1::AuthorizationAttemptPhase::CallbackClaimed) => {
                let fail = attempts_v1::FailAuthorization {
                    attempt_id: attempt_id_proto.into(),
                    reason: attempts_v1::AuthorizationFailureReason::ExchangeInputLost.into(),
                    provider_error: None,
                    resource_parent: self.parent.clone().into(),
                };
                let command_id = self.recovery_command_id("recover-input-lost", attempt_id)?;
                match self
                    .store
                    .transition_attempt(command_id, AttemptTransition::Fail(fail), revision)
                    .await
                {
                    Ok(_) => Ok(RecoveryOutcome::Failed),
                    Err(error) => match self
                        .store
                        .recover_attempt_command(&self.parent, attempt_id, command_id)
                        .await
                    {
                        Ok(Some(_)) => Ok(RecoveryOutcome::Failed),
                        Ok(None) => {
                            if error.is_callback_rejection()
                                || self
                                    .phase_is_not(attempt_id, attempts_v1::AuthorizationAttemptPhase::CallbackClaimed)
                                    .await
                            {
                                Ok(RecoveryOutcome::Unchanged)
                            } else {
                                Err(CallbackError::Unavailable(error.to_string()))
                            }
                        }
                        Err(_) => Err(CallbackError::Unavailable(error.to_string())),
                    },
                }
            }
            Some(attempts_v1::AuthorizationAttemptPhase::Exchanging) => {
                let record = attempts_v1::RecordExchangeUnknown {
                    attempt_id: attempt_id_proto.into(),
                    resource_parent: self.parent.clone().into(),
                };
                let command_id = self.recovery_command_id("recover-unknown", attempt_id)?;
                match self
                    .store
                    .transition_attempt(command_id, AttemptTransition::RecordExchangeUnknown(record), revision)
                    .await
                {
                    Ok(_) => Ok(RecoveryOutcome::OutcomeUnknown),
                    Err(error) => match self
                        .store
                        .recover_attempt_command(&self.parent, attempt_id, command_id)
                        .await
                    {
                        Ok(Some(_)) => Ok(RecoveryOutcome::OutcomeUnknown),
                        Ok(None) => {
                            if error.is_callback_rejection()
                                || self
                                    .phase_is_not(attempt_id, attempts_v1::AuthorizationAttemptPhase::Exchanging)
                                    .await
                            {
                                Ok(RecoveryOutcome::Unchanged)
                            } else {
                                Err(CallbackError::Unavailable(error.to_string()))
                            }
                        }
                        Err(_) => Err(CallbackError::Unavailable(error.to_string())),
                    },
                }
            }
            Some(
                attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown
                | attempts_v1::AuthorizationAttemptPhase::Completed
                | attempts_v1::AuthorizationAttemptPhase::Failed
                | attempts_v1::AuthorizationAttemptPhase::Expired
                | attempts_v1::AuthorizationAttemptPhase::Cancelled,
            ) => Ok(RecoveryOutcome::Unchanged),
            Some(attempts_v1::AuthorizationAttemptPhase::Unspecified) | None => {
                Err(CallbackError::Internal("attempt phase is invalid".to_owned()))
            }
        }
    }

    fn is_expired(&self, attempt: &state_v1::AuthorizationAttempt) -> bool {
        attempt
            .expires_at
            .as_option()
            .is_none_or(|expires_at| (self.clock)() >= expires_at.seconds)
    }

    async fn phase_is_not(&self, attempt_id: &str, expected: attempts_v1::AuthorizationAttemptPhase) -> bool {
        match self.store.load_attempt(&self.parent, attempt_id).await {
            Ok((state, _)) => state.phase() != Some(expected),
            Err(_) => false,
        }
    }

    fn command_id(&self, purpose: &str, attempt_id: &str, delivery_id: &str) -> Result<CommandId, CallbackError> {
        let namespace = CommandId::from_str(CALLBACK_COMMAND_NAMESPACE)
            .map_err(|_| CallbackError::Internal("callback command namespace is invalid".to_owned()))?;
        let mut key = Vec::with_capacity(purpose.len() + attempt_id.len() + delivery_id.len() + 2);
        key.extend_from_slice(purpose.as_bytes());
        key.push(0);
        key.extend_from_slice(attempt_id.as_bytes());
        key.push(0);
        key.extend_from_slice(delivery_id.as_bytes());
        Ok(CommandId::derive(&namespace.as_uuid(), &key))
    }

    fn recovery_command_id(&self, purpose: &str, attempt_id: &str) -> Result<CommandId, CallbackError> {
        self.command_id(purpose, attempt_id, "")
    }

    async fn fail_claimed(
        &self,
        attempt_id: &types::AuthorizationAttemptId,
        connection_id: &types::ConnectionId,
        reason: attempts_v1::AuthorizationFailureReason,
        provider_error: Option<attempts_v1::ProviderOauthError>,
        expected_revision: u64,
        delivery_id: &str,
    ) -> Result<CallbackReply, CallbackError> {
        self.fail_attempt(
            attempt_id,
            connection_id,
            reason,
            provider_error,
            expected_revision,
            delivery_id,
            "fail-claimed",
        )
        .await
    }

    async fn fail_exchanging(
        &self,
        attempt_id: &types::AuthorizationAttemptId,
        connection_id: &types::ConnectionId,
        reason: attempts_v1::AuthorizationFailureReason,
        provider_error: Option<attempts_v1::ProviderOauthError>,
        expected_revision: u64,
        delivery_id: &str,
    ) -> Result<CallbackReply, CallbackError> {
        self.fail_attempt(
            attempt_id,
            connection_id,
            reason,
            provider_error,
            expected_revision,
            delivery_id,
            "fail-exchanging",
        )
        .await
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the failure record and its command identity are one cohesive operation"
    )]
    async fn fail_attempt(
        &self,
        attempt_id: &types::AuthorizationAttemptId,
        connection_id: &types::ConnectionId,
        reason: attempts_v1::AuthorizationFailureReason,
        provider_error: Option<attempts_v1::ProviderOauthError>,
        expected_revision: u64,
        delivery_id: &str,
        purpose: &str,
    ) -> Result<CallbackReply, CallbackError> {
        let fail = attempts_v1::FailAuthorization {
            attempt_id: attempt_id.clone().into(),
            reason: reason.into(),
            provider_error: provider_error.map(Into::into),
            resource_parent: self.parent.clone().into(),
        };
        let command_id = self.command_id(purpose, &attempt_id.value, delivery_id)?;
        let revision = match self
            .store
            .transition_attempt(command_id, AttemptTransition::Fail(fail), expected_revision)
            .await
        {
            Ok(revision) => revision,
            Err(error) => match self
                .store
                .recover_attempt_command(&self.parent, &attempt_id.value, command_id)
                .await
            {
                Ok(Some(revision)) => revision,
                Ok(None) => return Err(CallbackError::Unavailable(error.to_string())),
                Err(_) => return Err(CallbackError::Unavailable(error.to_string())),
            },
        };
        Ok(CallbackReply::Claimed(ClaimedCallback {
            attempt_id: attempt_id.clone(),
            connection_id: connection_id.clone(),
            stream_revision: revision,
            outcome: CallbackOutcome::Failed { reason, provider_error },
        }))
    }

    async fn settle_exchange(
        &self,
        attempt_id: &types::AuthorizationAttemptId,
        connection_id: &types::ConnectionId,
        initiating_principal: &str,
        response: exchange_v1::ExchangeAuthorizationCodeResponse,
        started_revision: u64,
        delivery_id: &str,
    ) -> Result<CallbackReply, CallbackError> {
        match response.result {
            Some(ExchangeResult::Staged(staged)) => {
                let staged_secret_ref = staged.staged_secret_ref.as_option().cloned();
                let staged_bundle_ref = staged
                    .bundle
                    .as_option()
                    .and_then(|bundle| bundle.secret_version_ref.as_option())
                    .cloned();
                match (staged_secret_ref, staged_bundle_ref) {
                    (Some(staged_secret_ref), Some(staged_bundle_ref))
                        if staged_bundle_ref.secret.as_option() == Some(&staged_secret_ref) =>
                    {
                        let staged = attempts_v1::RecordAuthorizationCredentialStaged {
                            attempt_id: attempt_id.clone().into(),
                            staged_bundle_ref: staged_bundle_ref.clone().into(),
                            initiating_principal: types::PrincipalId {
                                value: initiating_principal.to_owned(),
                            }
                            .into(),
                            resource_parent: self.parent.clone().into(),
                        };
                        let command_id = self.command_id("credential-staged", &attempt_id.value, delivery_id)?;
                        let stream_revision = match self
                            .store
                            .transition_attempt(
                                command_id,
                                AttemptTransition::RecordCredentialStaged(staged),
                                started_revision,
                            )
                            .await
                        {
                            Ok(revision) => revision,
                            Err(error) => match self
                                .store
                                .recover_attempt_command(&self.parent, &attempt_id.value, command_id)
                                .await
                            {
                                Ok(Some(revision)) => revision,
                                Ok(None) => return Err(CallbackError::Unavailable(error.to_string())),
                                Err(_) => return Err(CallbackError::Unavailable(error.to_string())),
                            },
                        };
                        Ok(CallbackReply::Claimed(ClaimedCallback {
                            attempt_id: attempt_id.clone(),
                            connection_id: connection_id.clone(),
                            stream_revision,
                            outcome: CallbackOutcome::ExchangeStaged { staged_bundle_ref },
                        }))
                    }
                    _ => {
                        self.mark_outcome_unknown(attempt_id, connection_id, started_revision, delivery_id)
                            .await
                    }
                }
            }
            Some(ExchangeResult::Failed(failure)) => {
                let reason = failure
                    .reason
                    .as_known()
                    .unwrap_or(exchange_v1::ExchangeFailureReason::Unspecified);
                match reason {
                    exchange_v1::ExchangeFailureReason::OutcomeUnknown
                    | exchange_v1::ExchangeFailureReason::Denied
                    | exchange_v1::ExchangeFailureReason::KeyDenied
                    | exchange_v1::ExchangeFailureReason::Unavailable
                    | exchange_v1::ExchangeFailureReason::Internal
                    | exchange_v1::ExchangeFailureReason::Unspecified => {
                        self.mark_outcome_unknown(attempt_id, connection_id, started_revision, delivery_id)
                            .await
                    }
                    exchange_v1::ExchangeFailureReason::CapsuleUnavailable
                    | exchange_v1::ExchangeFailureReason::ProviderUnreachable => {
                        self.fail_exchanging(
                            attempt_id,
                            connection_id,
                            attempts_v1::AuthorizationFailureReason::ExchangeInputLost,
                            None,
                            started_revision,
                            delivery_id,
                        )
                        .await
                    }
                    exchange_v1::ExchangeFailureReason::ProviderRejected => {
                        let provider_error = failure
                            .provider_error
                            .as_ref()
                            .map(|error| map_token_endpoint_error(error.as_known()))
                            .unwrap_or(attempts_v1::ProviderOauthError::Other);
                        self.fail_exchanging(
                            attempt_id,
                            connection_id,
                            attempts_v1::AuthorizationFailureReason::ProviderExchangeRejected,
                            Some(provider_error),
                            started_revision,
                            delivery_id,
                        )
                        .await
                    }
                    exchange_v1::ExchangeFailureReason::ClientAuthenticationRejected => {
                        self.fail_exchanging(
                            attempt_id,
                            connection_id,
                            attempts_v1::AuthorizationFailureReason::ProviderExchangeRejected,
                            Some(attempts_v1::ProviderOauthError::InvalidClient),
                            started_revision,
                            delivery_id,
                        )
                        .await
                    }
                    exchange_v1::ExchangeFailureReason::ProviderRateLimited => {
                        self.fail_exchanging(
                            attempt_id,
                            connection_id,
                            attempts_v1::AuthorizationFailureReason::ProviderExchangeRejected,
                            Some(attempts_v1::ProviderOauthError::TemporarilyUnavailable),
                            started_revision,
                            delivery_id,
                        )
                        .await
                    }
                    exchange_v1::ExchangeFailureReason::ResponseInvalid => {
                        self.fail_exchanging(
                            attempt_id,
                            connection_id,
                            attempts_v1::AuthorizationFailureReason::ProviderExchangeRejected,
                            Some(attempts_v1::ProviderOauthError::Other),
                            started_revision,
                            delivery_id,
                        )
                        .await
                    }
                }
            }
            None => {
                self.mark_outcome_unknown(attempt_id, connection_id, started_revision, delivery_id)
                    .await
            }
        }
    }

    async fn mark_outcome_unknown(
        &self,
        attempt_id: &types::AuthorizationAttemptId,
        connection_id: &types::ConnectionId,
        started_revision: u64,
        delivery_id: &str,
    ) -> Result<CallbackReply, CallbackError> {
        let record = attempts_v1::RecordExchangeUnknown {
            attempt_id: attempt_id.clone().into(),
            resource_parent: self.parent.clone().into(),
        };
        let command_id = self.command_id("exchange-unknown", &attempt_id.value, delivery_id)?;
        let revision = match self
            .store
            .transition_attempt(
                command_id,
                AttemptTransition::RecordExchangeUnknown(record),
                started_revision,
            )
            .await
        {
            Ok(revision) => revision,
            Err(error) => match self
                .store
                .recover_attempt_command(&self.parent, &attempt_id.value, command_id)
                .await
            {
                Ok(Some(revision)) => revision,
                Ok(None) => return Err(CallbackError::Unavailable(error.to_string())),
                Err(_) => return Err(CallbackError::Unavailable(error.to_string())),
            },
        };
        Ok(CallbackReply::Claimed(ClaimedCallback {
            attempt_id: attempt_id.clone(),
            connection_id: connection_id.clone(),
            stream_revision: revision,
            outcome: CallbackOutcome::OutcomeUnknown,
        }))
    }
}

use std::str::FromStr as _;

fn normalize_provider_error(raw: &str) -> attempts_v1::ProviderOauthError {
    match raw {
        "invalid_request" => Error::InvalidRequest,
        "unauthorized_client" => Error::UnauthorizedClient,
        "access_denied" => Error::AccessDenied,
        "unsupported_response_type" => Error::UnsupportedResponseType,
        "invalid_scope" => Error::InvalidScope,
        "server_error" => Error::ServerError,
        "temporarily_unavailable" => Error::TemporarilyUnavailable,
        "invalid_client" => Error::InvalidClient,
        "invalid_grant" => Error::InvalidGrant,
        "unsupported_grant_type" => Error::UnsupportedGrantType,
        "invalid_target" => Error::InvalidTarget,
        _ => Error::Other,
    }
}

fn map_token_endpoint_error(
    error: Option<trogonai_proto::secrets::credentials::v1alpha1::TokenEndpointError>,
) -> attempts_v1::ProviderOauthError {
    match error.unwrap_or(TokenError::Other) {
        TokenError::InvalidRequest => attempts_v1::ProviderOauthError::InvalidRequest,
        TokenError::InvalidClient => attempts_v1::ProviderOauthError::InvalidClient,
        TokenError::InvalidGrant => attempts_v1::ProviderOauthError::InvalidGrant,
        TokenError::UnauthorizedClient => attempts_v1::ProviderOauthError::UnauthorizedClient,
        TokenError::UnsupportedGrantType => attempts_v1::ProviderOauthError::UnsupportedGrantType,
        TokenError::InvalidScope => attempts_v1::ProviderOauthError::InvalidScope,
        TokenError::InvalidTarget => attempts_v1::ProviderOauthError::InvalidTarget,
        TokenError::Other | TokenError::Unspecified => attempts_v1::ProviderOauthError::Other,
    }
}
