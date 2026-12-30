//! Reconcile a Ready Session's primary route with live provider authority.
//! Issue and dispatch primary grants under live launch and policy leases.

mod attestation;
mod authority;
mod constants;
mod execute;
mod execution;
mod grant;
mod invocation;
mod invocations;
mod journal;
mod managed_turn;
mod native;
pub(crate) use native::NativeTarget;
pub use native::responses_invocation_id;
pub mod oauth;
mod object_store;
mod protocol;
#[cfg(any(test, feature = "team-sessions"))]
mod team_binding;
mod turns;
#[cfg(any(test, feature = "team-sessions"))]
pub use team_binding::{OwnedPeerLaunch, TeamBinding, TeamBindingError};

pub use attestation::{ReadyChallenge, ReadyConfiguration, ReadyLaunch, ReadyLaunchAuthority, ReadySignatures};
pub use authority::{
    APPROVAL_STREAM, ApprovalLease, ApprovalPermissions, ApprovalPermissionsError, ApprovalRole, ApprovedEndCommand,
    ApprovedLaunch, ApprovedPrimaryAccess, ApprovedRecoveredExit, ApprovedStartCommand, ApprovedTurn, AttemptApprovals,
    EndCommandPins, PrimaryAccessPins, RecoveredExitPins, RegistryAssignmentPins, SourceAccessPins, StartCommandPins,
    TurnAccessPins, approval_stream_config, approval_subjects,
};
pub use constants::{PRIMARY_COMPLETIONS_STREAM, PRIMARY_INVOCATIONS_STREAM, PRIMARY_INVOCATIONS_SUBJECTS};
pub(in crate::provider_connection) use execute::TurnInventory;
pub use execute::{ManagedTurnCall, TurnError, TurnHost, TurnReply, TurnRequest};
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use execution::HandoffReady;
pub use execution::{IssuedExecutionCommand, IssuedLaunch, SupervisedAttempt, SupervisedSession};
#[cfg(test)]
pub(crate) use grant::CompletionGate;
use grant::RetainedPrimaryCompletionSeal;
pub use grant::{
    AttemptConfirmationKey, DispatchError, PrimaryBackend, PrimaryGrant, PrimaryGrantAuthority, PrimaryGrantTicket,
    PrimaryHostOperation, PrimaryProof, PrimaryStream, SupervisorReady,
};
pub use invocation::PrimaryInvocation;
pub use invocations::PrimaryInvocationLedger;
pub use journal::{
    JOURNAL_DEFAULT_MAX_PREFIX_SCAN, OldestRetainedJournalGeneration, OldestRetainedJournalGenerationError,
    OldestRetainedJournalGenerationReader, PrimaryCompletionJournal, SENDER_RECOVERY_STREAM,
    oldest_retained_journal_generation, primary_completion_series, primary_completion_subjects, sender_recovery_series,
};
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use journal::{SenderRecoveryJournal, sender_recovery_subjects};
pub use managed_turn::{ManagedTurnDriveParts, managed_turn_pins};
use managed_turn::{PrimaryTurnIds, compose_managed_turn_owners};
pub use object_store::{JetStreamReadyEvidencePublisher, JetStreamReadyEvidenceReader, ready_evidence_object_name};

use std::time::Duration;

use axum::http::Uri;
use tokio::io::{AsyncRead, AsyncReadExt};
use trogon_decider_runtime::StreamRead;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{CombinedLease, ManagedReadyPlanIdentity, wire::plan::ResolvedModelRoute};
use trogon_session_store::{ReadyPlanAuthority, SessionFactCodec, SessionKey, SessionRuntime, wire};
use trogonai_proto::session_contracts::trogonai::model_access::provider_connections::v1alpha1::ProviderProtocol;

use self::constants::{ATTESTATION_TIMEOUT, MAX_ATTESTATION_BYTES};
use super::super::{
    anthropic, bedrock, chat_completions,
    credential_release::{ModelCredentialBinding, ModelCredentialMappings},
    custody_inventory::{CustodyInventoryError, ProviderCustodyInventory},
    google,
    history::ProviderConnectionHistory,
};
use super::{
    CredentialBindingId, ProviderConnectionId, ProviderConnectionState, ProviderValidationReceiptError,
    ProviderValidationReceipts, Sha256Digest, TenantAccount, ValidatedCredentialPin, issuer::ApprovedModel,
    responses_route, state_v1, v1alpha1,
};

/// Trusted tenant, Session and executor principal for one execution owner.
#[derive(Clone)]
pub struct SupervisedSessionScope {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub caller: SubjectPrincipal,
}

// Retain both authorities that authorized the first Ready read. A later
// successful read must never replace a withdrawn source or plan lease.
pub(crate) type ReadyLease<L, S> = CombinedLease<L, CombinedLease<S, S>>;

pub(crate) struct NativeRequest {
    pub protocol: oauth::PersonalProtocol,
    pub model: String,
    pub body: Vec<u8>,
    pub stream: bool,
    pub count: bool,
    pub beta_query: bool,
    pub beta: Option<String>,
}

pub(crate) enum NativeReply {
    Finite {
        status: axum::http::StatusCode,
        content_type: axum::http::HeaderValue,
        body: Vec<u8>,
    },
    Stream(trogonai_harness_host::http::ResponseBody),
}

impl NativeReply {
    pub(crate) fn json(body: Vec<u8>) -> Self {
        Self::Finite {
            status: axum::http::StatusCode::OK,
            content_type: axum::http::HeaderValue::from_static("application/json"),
            body,
        }
    }
}

/// Deployment-owned access to the original Ready attestation. Resolve the
/// opaque locator only inside the authorized tenant, Session and attempt.
/// Return `Ok(None)` for missing evidence. Stream the complete object so the
/// Model Access service can enforce the size limit without accepting a truncated prefix.
pub trait ReadyEvidenceReader: Send + Sync {
    type Body: AsyncRead + Unpin + Send;

    fn open(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
        locator: &wire::StorageLocator,
    ) -> impl Future<Output = std::io::Result<Option<Self::Body>>> + Send;
}

/// The model service reads the connection, validation and custody stores
/// and writes only its own invocation claims.
pub struct SessionProviderStores {
    pub history: ProviderConnectionHistory,
    pub receipts: ProviderValidationReceipts,
    pub inventory: ProviderCustodyInventory,
    pub invocations: PrimaryInvocationLedger,
}

/// The deployment binds one Session namespace to a tenant account. Neither
/// comes from the model request or its route.
pub struct SessionRoutes<E, L> {
    tenant: TenantAccount,
    namespace: NatsToken,
    stores: SessionProviderStores,
    evidence: E,
    launches: L,
    oauth: Option<oauth::PersonalOAuth>,
    #[cfg(test)]
    turn_transport: std::sync::Mutex<Option<crate::provider_connection::transport::ProviderTransport>>,
    /// Test-only gate between the two authorized evidence reads in [`Self::verify_leased`].
    /// Not a production API: the monitor installs nothing here.
    #[cfg(test)]
    between_authorized_reads: std::sync::Mutex<Option<BetweenAuthorizedReads>>,
}

/// Bounded hand-off used by tests to append between the two authorized evidence reads.
#[cfg(test)]
struct BetweenAuthorizedReads {
    pub after_first: tokio::sync::oneshot::Sender<()>,
    pub before_second: tokio::sync::oneshot::Receiver<()>,
}

#[derive(Clone, PartialEq, Eq)]
enum PrimaryTarget {
    OAuth(oauth::PersonalProtocol),
    OAuthStream(oauth::PersonalProtocol),
    Responses,
    ChatCompletions(Uri, chat_completions::OutputLimitField),
    AnthropicMessages(Uri),
    GoogleGemini(Uri),
    Converse(Uri),
    InvokeModel(Uri),
}

#[derive(PartialEq, Eq)]
enum RouteCredential {
    Static(ValidatedCredentialPin),
    OAuth([u8; 32]),
}

struct LiveBinding {
    target: PrimaryTarget,
    key: ModelCredentialBinding,
    state: ProviderConnectionState,
    mappings: ModelCredentialMappings,
    pin: ValidatedCredentialPin,
}

/// A verified snapshot for grant admission. Dispatch still needs live Session,
/// provider and custody checks, plus proof of possession on the request.
pub struct VerifiedReadyRoute {
    target: PrimaryTarget,
    launch: ReadyLaunch,
    identity: ManagedReadyPlanIdentity,
    credential: RouteCredential,
    oauth_revision: Option<u64>,
    confirmation_thumbprint: String,
    ready_digest: [u8; 32],
    turns: turns::PrimaryTurns,
}

impl VerifiedReadyRoute {
    pub fn launch(&self) -> &ReadyLaunch {
        &self.launch
    }

    pub fn identity(&self) -> &ManagedReadyPlanIdentity {
        &self.identity
    }

    pub fn credential(&self) -> Option<&ValidatedCredentialPin> {
        match &self.credential {
            RouteCredential::Static(pin) => Some(pin),
            RouteCredential::OAuth(_) => None,
        }
    }

    /// RFC 7638 SHA-256, unpadded base64url.
    pub fn confirmation_thumbprint(&self) -> &str {
        &self.confirmation_thumbprint
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionRouteError {
    #[error("the requested Session attempt is not currently authorized")]
    Attempt,
    /// History advanced during verification. Recheck the entire attempt before use.
    #[error("Session history advanced during Ready verification")]
    ConcurrentProgress,
    #[error("the Ready attestation is missing or does not match the authorized attempt")]
    Attestation,
    #[error("the managed route does not match the current provider connection")]
    Route,
    #[error("the current provider binding lacks matching validation and custody evidence")]
    Credential,
    #[error("provider route authority is unavailable")]
    Unavailable,
}

#[derive(Debug, thiserror::Error)]
pub enum GrantError {
    #[error(transparent)]
    Route(#[from] SessionRouteError),
    #[error("the model service denied this primary grant")]
    Denied,
    #[error("the primary grant expired")]
    Expired,
    #[error("the primary grant or its authority was withdrawn")]
    Revoked,
    #[error("the request proof does not match the primary grant")]
    Proof,
    #[error("the primary request does not match the admitted provider profile")]
    Request,
    #[error("this model invocation has already been admitted")]
    Replay,
    #[error("the primary invocation claim could not be confirmed")]
    ClaimUnconfirmed,
    #[error("the primary grant has reached its invocation limit")]
    Exhausted,
    #[error("model access authority is unavailable")]
    Unavailable,
}

impl GrantError {
    /// Authority could not be read, which neither confirms nor withdraws it.
    fn is_outage(&self) -> bool {
        matches!(self, Self::Unavailable | Self::Route(SessionRouteError::Unavailable))
    }
}

impl<E: ReadyEvidenceReader, L: ReadyLaunchAuthority> SessionRoutes<E, L> {
    pub fn new(
        tenant: TenantAccount,
        namespace: NatsToken,
        stores: SessionProviderStores,
        evidence: E,
        launches: L,
    ) -> Self {
        Self {
            tenant,
            namespace,
            stores,
            evidence,
            launches,
            oauth: None,
            #[cfg(test)]
            turn_transport: std::sync::Mutex::new(None),
            #[cfg(test)]
            between_authorized_reads: std::sync::Mutex::new(None),
        }
    }

    /// Bind this worker exclusively to one personal account and relay grant.
    #[must_use]
    pub fn with_personal_oauth(mut self, oauth: oauth::PersonalOAuth) -> Self {
        self.oauth = Some(oauth);
        self
    }

    /// Install a one-shot local TLS transport for a measured turn.
    /// Production code never calls this; attach paths and fixtures own the handoff.
    #[cfg(test)]
    pub(crate) fn set_turn_transport(&self, transport: crate::provider_connection::transport::ProviderTransport) {
        *self.turn_transport.lock().unwrap() = Some(transport);
    }

    /// Install a one-shot gate between the two authorized evidence reads.
    /// Production code never calls this; it exists only for deterministic race tests.
    #[cfg(test)]
    fn set_between_authorized_reads(&self, gate: BetweenAuthorizedReads) {
        *self.between_authorized_reads.lock().unwrap() = Some(gate);
    }

    #[cfg(test)]
    async fn await_between_authorized_reads(&self) {
        let gate = self.between_authorized_reads.lock().unwrap().take();
        if let Some(BetweenAuthorizedReads {
            after_first,
            before_second,
        }) = gate
        {
            let _ = after_first.send(());
            let _ = before_second.await;
        }
    }

    /// Verify both detached signatures against the independently authorized
    /// launch and retain launch authority through the final Session read.
    pub async fn verify_ready<S, A, C>(
        &self,
        sessions: &SessionRuntime<S, A, C>,
        reader: &SubjectPrincipal,
        key: &SessionKey,
        attempt: &str,
        digest: &wire::Digest,
    ) -> Result<VerifiedReadyRoute, SessionRouteError>
    where
        S: StreamRead<SessionKey>,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
        C: SessionFactCodec,
    {
        self.verify_leased(sessions, reader, key, attempt, digest)
            .await
            .map(|(route, _, _)| route)
    }

    async fn verify_leased<S, A, C>(
        &self,
        sessions: &SessionRuntime<S, A, C>,
        reader: &SubjectPrincipal,
        key: &SessionKey,
        attempt: &str,
        digest: &wire::Digest,
    ) -> Result<(VerifiedReadyRoute, ReadyLease<L::Lease, A::Lease>, std::time::Instant), SessionRouteError>
    where
        S: StreamRead<SessionKey>,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
        C: SessionFactCodec,
    {
        if key.namespace() != &self.namespace {
            return Err(SessionRouteError::Attempt);
        }
        let current = || async {
            sessions
                .authorize_ready_evidence_leased(reader, key, attempt, digest)
                .await
                .map_err(|error| match error {
                    trogon_session_store::SessionError::ConcurrentProgress => SessionRouteError::ConcurrentProgress,
                    _ => SessionRouteError::Unavailable,
                })?
                .ok_or(SessionRouteError::Attempt)
        };
        let (observed, source, plan) = Box::pin(current()).await?;
        let admission = CombinedLease::new(source, plan);
        let identity = observed.identity();
        if identity.session_key() != key
            || digest.algorithm != "sha256"
            || identity.plan_digest().as_slice() != digest.value
        {
            return Err(SessionRouteError::Attempt);
        }
        let attestation = read_attestation(
            &self.evidence,
            &self.tenant,
            key,
            attempt,
            observed.locator(),
            ATTESTATION_TIMEOUT,
            |bytes| observed.matches_attestation(bytes),
        )
        .await?;
        let (launch, lease) =
            tokio::time::timeout(ATTESTATION_TIMEOUT, self.launches.authorize(&self.tenant, key, attempt))
                .await
                .map_err(|_| SessionRouteError::Unavailable)??
                .ok_or(SessionRouteError::Attestation)?;
        let lease = CombinedLease::new(lease, admission);
        let deadline = trogon_session_store::SessionAdmissionLease::deadline(&lease);
        let route = attestation::while_live(&lease, async {
            let challenge = launch.for_attempt(&self.tenant, key, attempt, &observed)?;
            let confirmation_thumbprint = challenge.verify(&attestation)?.to_owned();
            let (target, credential, oauth_revision) = if let Some(oauth) = &self.oauth {
                if !oauth.confirms(&confirmation_thumbprint) {
                    return Err(SessionRouteError::Attestation);
                }
                let (pin, revision) = oauth.verify(&self.tenant, reader, identity, attempt).await?;
                (
                    if oauth.route.streaming() {
                        PrimaryTarget::OAuthStream(oauth.route.protocol)
                    } else {
                        PrimaryTarget::OAuth(oauth.route.protocol)
                    },
                    RouteCredential::OAuth(pin),
                    Some(revision),
                )
            } else {
                let binding = self
                    .check_binding(&identity.project_id().value, &identity.primary().route)
                    .await?;
                (binding.target, RouteCredential::Static(binding.pin), None)
            };
            #[cfg(test)]
            self.await_between_authorized_reads().await;
            let (confirmed, _source, _plan) = Box::pin(current()).await?;
            let confirmed_challenge = launch.for_attempt(&self.tenant, key, attempt, &confirmed)?;
            let same_attempt = confirmed.locator() == observed.locator()
                && confirmed.matches_attestation(&attestation)
                && confirmed.identity().route_digest() == identity.route_digest()
                && confirmed.identity().selection_digest() == identity.selection_digest()
                && confirmed_challenge == challenge;
            if !same_attempt || confirmed.position() < observed.position() {
                return Err(SessionRouteError::Attempt);
            }
            if confirmed.position() > observed.position() {
                return Err(SessionRouteError::ConcurrentProgress);
            }
            Ok(VerifiedReadyRoute {
                target,
                launch,
                turns: turns::PrimaryTurns::from_starts(
                    confirmed.pending_turn_starts(),
                    identity.primary_model_name(),
                    |turn| confirmed.prompt_digest(turn),
                ),
                identity: confirmed.into_identity(),
                credential,
                oauth_revision,
                confirmation_thumbprint,
                ready_digest: challenge.digest,
            })
        })
        .await?;
        Ok((route, lease, deadline))
    }

    async fn check_binding(&self, project: &str, route: &ResolvedModelRoute) -> Result<LiveBinding, SessionRouteError> {
        let connection =
            ProviderConnectionId::parse(&route.connection_id.value).map_err(|_| SessionRouteError::Route)?;
        let binding =
            CredentialBindingId::parse(&route.credential_binding_id.value).map_err(|_| SessionRouteError::Route)?;
        let current = || async {
            self.stores
                .history
                .load_active(&self.tenant, &connection)
                .await
                .map_err(|_| SessionRouteError::Unavailable)?
                .ok_or(SessionRouteError::Route)
        };
        let (state, receipt) = current().await?;
        let target = match_route(project, route, &state)?;
        let pin = self
            .stores
            .receipts
            .active_credential_pin(&self.tenant, &state, &receipt)
            .await
            .map_err(|error| match error {
                ProviderValidationReceiptError::Inspect(_) | ProviderValidationReceiptError::Read(_) => {
                    SessionRouteError::Unavailable
                }
                _ => SessionRouteError::Credential,
            })?
            .ok_or(SessionRouteError::Credential)?;
        let key = ModelCredentialBinding::new(self.tenant.clone(), connection.clone(), binding);
        let mappings = self
            .stores
            .inventory
            .resolve(&key, &state)
            .await
            .map_err(|error| match error {
                CustodyInventoryError::Unavailable => SessionRouteError::Unavailable,
                _ => SessionRouteError::Credential,
            })?;
        if !mappings.matches_credential(&key, pin.credential_digest()) {
            return Err(SessionRouteError::Credential);
        }
        let (confirmed, confirmed_receipt) = current().await?;
        if confirmed != state || confirmed_receipt != receipt {
            return Err(SessionRouteError::Route);
        }
        Ok(LiveBinding {
            target,
            key,
            state,
            mappings,
            pin,
        })
    }
}

async fn read_attestation(
    evidence: &impl ReadyEvidenceReader,
    tenant: &TenantAccount,
    key: &SessionKey,
    attempt: &str,
    locator: &wire::StorageLocator,
    timeout: Duration,
    matches: impl FnOnce(&[u8]) -> bool,
) -> Result<Vec<u8>, SessionRouteError> {
    let bytes = tokio::time::timeout(timeout, async {
        let body = evidence
            .open(tenant, key, attempt, locator)
            .await
            .map_err(|_| SessionRouteError::Unavailable)?
            .ok_or(SessionRouteError::Attestation)?;
        let mut bytes = Vec::new();
        body.take(MAX_ATTESTATION_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| SessionRouteError::Unavailable)?;
        Ok::<_, SessionRouteError>(bytes)
    })
    .await
    .map_err(|_| SessionRouteError::Unavailable)??;
    if bytes.is_empty() || bytes.len() > MAX_ATTESTATION_BYTES || !matches(&bytes) {
        return Err(SessionRouteError::Attestation);
    }
    Ok(bytes)
}

fn match_route(
    project: &str,
    route: &ResolvedModelRoute,
    state: &ProviderConnectionState,
) -> Result<PrimaryTarget, SessionRouteError> {
    let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
        return Err(SessionRouteError::Route);
    };
    let active =
        responses_route(state, v1alpha1::ProviderConnectionLifecycle::Active).ok_or(SessionRouteError::Route)?;
    let catalog = &route.catalog_pin;
    let digest = |value: &trogon_session_plan::wire::agent::Digest| {
        Sha256Digest::from_digest(&super::Digest {
            algorithm: value.algorithm.clone(),
            value: value.value.clone(),
        })
        .map_err(|_| SessionRouteError::Route)
    };
    let model = route.provider_model.value.clone();
    let catalog_id = catalog.version_ref.model_id.clone();
    let version = catalog.version_ref.version.clone();
    let definition = digest(&catalog.definition_digest)?;
    let (target, approved) = match route.protocol.and_then(|value| value.as_known()) {
        Some(ProviderProtocol::OpenaiResponses) => (
            PrimaryTarget::Responses,
            ApprovedModel::new(model, catalog_id, version, definition),
        ),
        Some(ProviderProtocol::OpenaiChatCompletions) => {
            let output_limit_field = active.output_limit_field.ok_or(SessionRouteError::Route)?;
            let uri = chat_completions::chat_completions_uri(active.base_url).ok_or(SessionRouteError::Route)?;
            (
                PrimaryTarget::ChatCompletions(uri, output_limit_field),
                ApprovedModel::openai_chat(model, catalog_id, version, definition, output_limit_field),
            )
        }
        Some(ProviderProtocol::AnthropicMessages) => {
            let uri = anthropic::messages_uri(active.base_url, &model).ok_or(SessionRouteError::Route)?;
            (
                PrimaryTarget::AnthropicMessages(uri),
                ApprovedModel::anthropic(model, catalog_id, version, definition),
            )
        }
        Some(ProviderProtocol::GeminiGenerateContent) => {
            let uri = google::generate_content_uri(active.base_url, &model).ok_or(SessionRouteError::Route)?;
            (
                PrimaryTarget::GoogleGemini(uri),
                ApprovedModel::google_gemini(model, catalog_id, version, definition),
            )
        }
        Some(ProviderProtocol::BedrockConverse) => {
            let uri = bedrock::converse_uri(active.base_url, &model).ok_or(SessionRouteError::Route)?;
            (
                PrimaryTarget::Converse(uri),
                ApprovedModel::bedrock("us-east-1", model, catalog_id, version, definition),
            )
        }
        Some(ProviderProtocol::BedrockModelInvoke) => {
            let uri = bedrock::invoke_model_uri(active.base_url, &model).ok_or(SessionRouteError::Route)?;
            (
                PrimaryTarget::InvokeModel(uri),
                ApprovedModel::bedrock_invoke_model("us-east-1", model, catalog_id, version, definition),
            )
        }
        // The protobuf vocabulary names Vertex protocols, but this crate has
        // no reviewed endpoint, model catalog or credential contract for
        // them. Do not let them fall through to another provider driver.
        Some(ProviderProtocol::GoogleGenerateContent | ProviderProtocol::GoogleRawPredict) => {
            return Err(SessionRouteError::Route);
        }
        _ => return Err(SessionRouteError::Route),
    };
    let approved = approved.map_err(|_| SessionRouteError::Route)?;
    if route.provider_subject.is_set()
        || connection.configuration.parent.value != project
        || connection.routing_policy.eligibility.as_known() != Some(v1alpha1::ProviderRoutingEligibility::Enabled)
        || !approved.permits(&active)
        || active.connection_id != route.connection_id.value
        || active.binding_id != route.credential_binding_id.value
        || active.configuration_digest != digest(&route.connection_configuration_digest)?
        || active.binding_digest != digest(&route.credential_configuration_digest)?
    {
        return Err(SessionRouteError::Route);
    }
    Ok(target)
}

#[cfg(test)]
mod tests;
