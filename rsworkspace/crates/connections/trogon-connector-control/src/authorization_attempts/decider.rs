use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use types::CleanupObligationKind as Kind;
use v1::AuthorizationFailureReason as Reason;

use std::collections::BTreeSet;

use buffa::{Message as _, MessageName as _};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError, EventType};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as v1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthorizationAttemptEvolveError {
    #[error("authorization attempt stream already has a genesis event")]
    AlreadyStarted,
    #[error("authorization attempt stream has no genesis event")]
    MissingGenesis,
    #[error("authorization attempt event is missing its payload")]
    MissingEvent,
    #[error("authorization attempt event belongs to another attempt or project")]
    IdentityMismatch,
    #[error("authorization attempt event is invalid: {0}")]
    Invalid(String),
    #[error("authorization attempt lifecycle does not allow this event")]
    LifecycleConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthorizationAttemptCommandError {
    #[error("authorization attempt already exists")]
    AlreadyExists,
    #[error("authorization attempt does not exist")]
    NotFound,
    #[error("authorization attempt command is invalid: {0}")]
    Invalid(String),
    #[error("authorization attempt command belongs to another attempt or project")]
    IdentityMismatch,
    #[error("authorization attempt lifecycle does not allow this command")]
    LifecycleConflict,
    #[error("the callback does not match the attempt's recorded binding")]
    CallbackRejected,
    #[error("the exchange has been sent and cannot be cancelled or expired")]
    ExchangeSent,
    #[error("the granted authority has already been captured")]
    AuthorityAlreadyCaptured,
    #[error("the granted authority must be captured first")]
    AuthorityNotCaptured,
    #[error("the failure reason is not valid from this phase")]
    FailureReasonNotAdmitted,
    #[error("the authorization generation is not the one this target expects")]
    GenerationMismatch,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AuthorizationAttemptState(Option<Box<RecordedAttempt>>);

#[derive(Clone, Debug, PartialEq)]
struct RecordedAttempt {
    phase: v1::AuthorizationAttemptPhase,
    attempt: state_v1::AuthorizationAttempt,
}

impl AuthorizationAttemptState {
    pub fn present(&self) -> Option<&state_v1::AuthorizationAttempt> {
        self.0.as_ref().map(|record| &record.attempt)
    }

    pub fn into_present(self) -> Option<state_v1::AuthorizationAttempt> {
        self.0.map(|record| record.attempt)
    }

    pub fn phase(&self) -> Option<v1::AuthorizationAttemptPhase> {
        self.0.as_ref().map(|record| record.phase)
    }

    pub(super) fn releases_reconnect_slot(&self) -> bool {
        self.phase().and_then(terminal_phase).is_some()
    }

    fn record(attempt: state_v1::AuthorizationAttempt) -> Result<Self, AuthorizationAttemptEvolveError> {
        let phase = attempt
            .phase
            .as_known()
            .ok_or_else(|| invalid("attempt phase is invalid"))?;
        Ok(Self(Some(Box::new(RecordedAttempt { phase, attempt }))))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthorizationAttemptEvent(pub v1::AuthorizationAttemptEvent);

macro_rules! event_conversion {
    ($type:ty, $variant:ident) => {
        impl From<$type> for AuthorizationAttemptEvent {
            fn from(event: $type) -> Self {
                Self(v1::AuthorizationAttemptEvent {
                    event: Some(v1::authorization_attempt_event::Event::$variant(Box::new(event))),
                })
            }
        }
    };
}

event_conversion!(v1::AuthorizationBegun, Begun);
event_conversion!(v1::OAuthCallbackClaimed, CallbackClaimed);
event_conversion!(v1::CodeExchangeStarted, ExchangeStarted);
event_conversion!(v1::ExchangeUnknownRecorded, ExchangeUnknownRecorded);
event_conversion!(v1::GrantedAuthorityCaptured, GrantedAuthorityCaptured);
event_conversion!(v1::AuthorizationCompleted, Completed);
event_conversion!(v1::AuthorizationFailed, Failed);
event_conversion!(v1::AuthorizationCancelled, Cancelled);
event_conversion!(v1::AuthorizationExpired, Expired);

impl EventType for AuthorizationAttemptEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::authorization_attempt_event::Event::Begun(_)) => Ok(v1::AuthorizationBegun::FULL_NAME),
            Some(v1::authorization_attempt_event::Event::CallbackClaimed(_)) => Ok(v1::OAuthCallbackClaimed::FULL_NAME),
            Some(v1::authorization_attempt_event::Event::ExchangeStarted(_)) => Ok(v1::CodeExchangeStarted::FULL_NAME),
            Some(v1::authorization_attempt_event::Event::ExchangeUnknownRecorded(_)) => {
                Ok(v1::ExchangeUnknownRecorded::FULL_NAME)
            }
            Some(v1::authorization_attempt_event::Event::GrantedAuthorityCaptured(_)) => {
                Ok(v1::GrantedAuthorityCaptured::FULL_NAME)
            }
            Some(v1::authorization_attempt_event::Event::Completed(_)) => Ok(v1::AuthorizationCompleted::FULL_NAME),
            Some(v1::authorization_attempt_event::Event::Failed(_)) => Ok(v1::AuthorizationFailed::FULL_NAME),
            Some(v1::authorization_attempt_event::Event::Cancelled(_)) => Ok(v1::AuthorizationCancelled::FULL_NAME),
            Some(v1::authorization_attempt_event::Event::Expired(_)) => Ok(v1::AuthorizationExpired::FULL_NAME),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for AuthorizationAttemptEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::authorization_attempt_event::Event::Begun(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::CallbackClaimed(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::ExchangeStarted(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::ExchangeUnknownRecorded(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::GrantedAuthorityCaptured(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::Completed(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::Failed(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::Cancelled(event)) => Ok(event.encode_to_vec()),
            Some(v1::authorization_attempt_event::Event::Expired(event)) => Ok(event.encode_to_vec()),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for AuthorizationAttemptEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let decoded = if event.event_type == v1::AuthorizationBegun::FULL_NAME {
            v1::AuthorizationBegun::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::OAuthCallbackClaimed::FULL_NAME {
            v1::OAuthCallbackClaimed::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::CodeExchangeStarted::FULL_NAME {
            v1::CodeExchangeStarted::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::ExchangeUnknownRecorded::FULL_NAME {
            v1::ExchangeUnknownRecorded::decode_from_slice(event.payload)
                .map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::GrantedAuthorityCaptured::FULL_NAME {
            v1::GrantedAuthorityCaptured::decode_from_slice(event.payload)
                .map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::AuthorizationCompleted::FULL_NAME {
            v1::AuthorizationCompleted::decode_from_slice(event.payload)
                .map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::AuthorizationFailed::FULL_NAME {
            v1::AuthorizationFailed::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::AuthorizationCancelled::FULL_NAME {
            v1::AuthorizationCancelled::decode_from_slice(event.payload)
                .map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::AuthorizationExpired::FULL_NAME {
            v1::AuthorizationExpired::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else {
            return Ok(None);
        };
        match decoded {
            Ok(event) => Ok(Some(Self(v1::AuthorizationAttemptEvent { event: Some(event) }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

impl EventIdentity for AuthorizationAttemptEvent {}

fn invalid(message: impl Into<String>) -> AuthorizationAttemptEvolveError {
    AuthorizationAttemptEvolveError::Invalid(message.into())
}

fn command_invalid(message: impl Into<String>) -> AuthorizationAttemptCommandError {
    AuthorizationAttemptCommandError::Invalid(message.into())
}

fn parent_id(parent: &types::ProjectResourceParent) -> Result<&str, AuthorizationAttemptEvolveError> {
    parent
        .project_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("missing project id"))
}

fn validate_parent(parent: &types::ProjectResourceParent) -> Result<(), AuthorizationAttemptEvolveError> {
    parent_id(parent).map(|_| ())
}

fn validate_attempt_id(attempt_id: &types::AuthorizationAttemptId) -> Result<(), AuthorizationAttemptEvolveError> {
    if attempt_id.value.is_empty() {
        return Err(invalid("missing authorization attempt id"));
    }
    Ok(())
}

fn validate_digest(digest: &types::Digest) -> Result<(), AuthorizationAttemptEvolveError> {
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(invalid("digest must be sha256"));
    }
    Ok(())
}

fn validate_owner(
    owner: &types::ConnectionOwner,
    parent: &types::ProjectResourceParent,
) -> Result<(), AuthorizationAttemptEvolveError> {
    match owner.owner.as_ref() {
        Some(types::connection_owner::Owner::Project(project)) => {
            if project.project_id.as_option() != parent.project_id.as_option() {
                return Err(invalid("project owner must equal the custody parent"));
            }
        }
        Some(types::connection_owner::Owner::Workspace(_)) => {}
        Some(types::connection_owner::Owner::Person(person)) => {
            if person
                .principal_id
                .as_option()
                .is_none_or(|principal| principal.value.is_empty())
            {
                return Err(invalid("person owner is missing its principal"));
            }
        }
        None => return Err(invalid("missing owner")),
    }
    Ok(())
}

fn validate_release(release: &types::ConnectorReleaseRef) -> Result<(), AuthorizationAttemptEvolveError> {
    let parent = release
        .resource_parent
        .as_option()
        .ok_or_else(|| invalid("release parent is required"))?;
    if parent.connector_id.as_option().is_none_or(|id| id.value.is_empty())
        || release.release_id.as_option().is_none_or(|id| id.value.is_empty())
    {
        return Err(invalid("release identity is incomplete"));
    }
    validate_digest(
        release
            .definition_digest
            .as_option()
            .ok_or_else(|| invalid("release digest is required"))?,
    )
}

fn validate_app(
    app: &types::ProviderAppRef,
    parent: &types::ProjectResourceParent,
) -> Result<(), AuthorizationAttemptEvolveError> {
    if app.provider_app_id.as_option().is_none_or(|id| id.value.is_empty()) {
        return Err(invalid("provider app id is required"));
    }
    match app.resource_parent.as_option().and_then(|parent| parent.scope.as_ref()) {
        Some(types::provider_app_parent::Scope::Platform(_)) => Ok(()),
        Some(types::provider_app_parent::Scope::Project(project)) if project.as_ref() == parent => Ok(()),
        _ => Err(invalid("provider app must be platform-scoped or share custody")),
    }
}

fn validate_target(
    target: &v1::AuthorizationTarget,
    parent: &types::ProjectResourceParent,
) -> Result<(), AuthorizationAttemptEvolveError> {
    if target.resource_parent.as_option() != Some(parent) {
        return Err(AuthorizationAttemptEvolveError::IdentityMismatch);
    }
    if target.connection_id.as_option().is_none_or(|id| id.value.is_empty()) {
        return Err(invalid("missing target connection id"));
    }
    validate_owner(
        target
            .owner
            .as_option()
            .ok_or_else(|| invalid("target owner is required"))?,
        parent,
    )?;
    validate_release(
        target
            .connector_release
            .as_option()
            .ok_or_else(|| invalid("target release is required"))?,
    )?;
    validate_app(
        target
            .provider_app
            .as_option()
            .ok_or_else(|| invalid("target provider app is required"))?,
        parent,
    )?;
    if let Some(reconnect) = target.reconnect.as_option() {
        if reconnect.expected_authorization_generation == 0 {
            return Err(invalid("reconnect generation must be positive"));
        }
        let fingerprint = reconnect
            .expected_fingerprint
            .as_option()
            .ok_or_else(|| invalid("reconnect fingerprint is required"))?;
        if fingerprint.value.len() != 32 || fingerprint.generation == 0 {
            return Err(invalid("reconnect fingerprint is invalid"));
        }
    }
    if let Some(own_grant) = target.own_grant.as_option() {
        if own_grant
            .source_role
            .as_option()
            .is_none_or(|role| role.value.is_empty())
        {
            return Err(invalid("own-grant source role is required"));
        }
        if let Some(actor) = own_grant.actor_app_ref.as_option() {
            validate_app(actor, parent)?;
        }
    }
    Ok(())
}

fn validate_scopes(scopes: &[types::ProviderScope]) -> Result<(), AuthorizationAttemptEvolveError> {
    let mut seen = BTreeSet::new();
    for scope in scopes {
        if scope.value.is_empty() || !seen.insert(scope.value.as_str()) {
            return Err(invalid("scopes must be nonempty and unique"));
        }
    }
    Ok(())
}

fn validate_request(request: &v1::AuthorizationRequest) -> Result<(), AuthorizationAttemptEvolveError> {
    let authority = request
        .authority
        .as_option()
        .ok_or_else(|| invalid("requested authority is required"))?;
    validate_scopes(&authority.required_scopes)?;
    validate_scopes(&authority.optional_scopes)?;
    let required: BTreeSet<&str> = authority
        .required_scopes
        .iter()
        .map(|scope| scope.value.as_str())
        .collect();
    if authority
        .optional_scopes
        .iter()
        .any(|scope| required.contains(scope.value.as_str()))
    {
        return Err(invalid("a scope cannot be both required and optional"));
    }
    let redirect = request
        .redirect_uri
        .as_option()
        .ok_or_else(|| invalid("redirect URI is required"))?;
    if redirect.value.is_empty() || redirect.value.contains('#') {
        return Err(invalid("redirect URI must be absolute and have no fragment"));
    }
    if request
        .expected_issuer
        .as_option()
        .is_none_or(|issuer| issuer.value.is_empty())
    {
        return Err(invalid("expected issuer is required"));
    }
    if request.resource.is_set()
        && request
            .discovery
            .as_option()
            .and_then(|discovery| discovery.protected_resource_metadata_digest.as_option())
            .is_none()
    {
        return Err(invalid("MCP authorization requires a protected resource metadata pin"));
    }
    if let Some(discovery) = request.discovery.as_option() {
        validate_digest(
            discovery
                .authorization_server_metadata_digest
                .as_option()
                .ok_or_else(|| invalid("authorization server metadata digest is required"))?,
        )?;
        if let Some(digest) = discovery.protected_resource_metadata_digest.as_option() {
            validate_digest(digest)?;
        }
    }
    Ok(())
}

fn validate_callback(callback: &v1::CallbackBinding) -> Result<(), AuthorizationAttemptEvolveError> {
    if callback
        .state_nonce_id
        .as_option()
        .is_none_or(|nonce| nonce.value.is_empty())
        || callback
            .state_signing_version
            .as_option()
            .is_none_or(|version| version.value == 0)
        || callback
            .browser_binding_digest
            .as_option()
            .is_none_or(|digest| digest.value.len() != 32)
    {
        return Err(invalid("callback binding is incomplete"));
    }
    let initiator = callback
        .initiator_binding
        .as_option()
        .ok_or_else(|| invalid("session initiator binding is required"))?;
    if initiator.key_version == 0 || initiator.digest.len() != 32 {
        return Err(invalid("session initiator binding is invalid"));
    }
    Ok(())
}

fn validate_capsule(
    capsule: &trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef,
) -> Result<(), AuthorizationAttemptEvolveError> {
    if capsule.id.len() != 43 {
        return Err(invalid("capsule reference is invalid"));
    }
    Ok(())
}

fn validate_expiry(
    expires_at: &buffa_types::google::protobuf::Timestamp,
) -> Result<(), AuthorizationAttemptEvolveError> {
    if expires_at.seconds <= 0 || !(0..1_000_000_000).contains(&expires_at.nanos) {
        return Err(invalid("expiry is invalid"));
    }
    Ok(())
}

fn validate_captured(
    captured: &v1::CapturedAuthority,
    parent: &types::ProjectResourceParent,
) -> Result<(), AuthorizationAttemptEvolveError> {
    if captured.resource_parent.as_option() != Some(parent) {
        return Err(AuthorizationAttemptEvolveError::IdentityMismatch);
    }
    let staged = captured
        .staged_bundle_ref
        .as_option()
        .ok_or_else(|| invalid("staged bundle reference is required"))?;
    if staged.secret.as_option().is_none_or(|secret| secret.id.len() != 43) || staged.version == 0 {
        return Err(invalid("staged bundle reference is invalid"));
    }
    let account = captured
        .provider_account
        .as_option()
        .ok_or_else(|| invalid("provider account is required"))?;
    let subject_kind = account
        .subject_kind
        .as_known()
        .ok_or_else(|| invalid("provider subject kind is invalid"))?;
    if subject_kind == types::ProviderSubjectKind::Unspecified {
        return Err(invalid("provider subject kind is required"));
    }
    let fingerprint = account
        .fingerprint
        .as_option()
        .ok_or_else(|| invalid("provider account fingerprint is required"))?;
    if fingerprint.value.len() != 32 || fingerprint.generation == 0 {
        return Err(invalid("provider account fingerprint is invalid"));
    }
    if subject_kind == types::ProviderSubjectKind::User
        && (account.account_id.is_some()
            || account.organization_id.is_some()
            || account.workspace_id.is_some()
            || account.installation_id.is_some())
    {
        return Err(invalid("a user account carries no provider ids"));
    }
    let granted = captured
        .granted_authority
        .as_option()
        .ok_or_else(|| invalid("granted authority is required"))?;
    if granted
        .evidence
        .as_known()
        .is_none_or(|evidence| evidence == types::ScopeEvidence::Unspecified)
    {
        return Err(invalid("granted authority evidence is required"));
    }
    validate_scopes(&granted.scopes)?;
    let mut resources = BTreeSet::new();
    for resource in &granted.resource_refs {
        if resource.value.is_empty() || !resources.insert(resource.value.as_str()) {
            return Err(invalid("granted resource refs must be nonempty and unique"));
        }
    }
    Ok(())
}

fn validate_genesis(
    attempt_id: &types::AuthorizationAttemptId,
    target: &v1::AuthorizationTarget,
    request: &v1::AuthorizationRequest,
    callback: &v1::CallbackBinding,
    capsule: &trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef,
    expires_at: &buffa_types::google::protobuf::Timestamp,
    parent: &types::ProjectResourceParent,
) -> Result<(), AuthorizationAttemptEvolveError> {
    validate_attempt_id(attempt_id)?;
    validate_parent(parent)?;
    validate_target(target, parent)?;
    validate_request(request)?;
    validate_callback(callback)?;
    validate_capsule(capsule)?;
    validate_expiry(expires_at)
}

fn ensure_identity(
    attempt: &state_v1::AuthorizationAttempt,
    attempt_id: &types::AuthorizationAttemptId,
    parent: &types::ProjectResourceParent,
) -> Result<(), AuthorizationAttemptEvolveError> {
    if attempt.attempt_id.as_option() != Some(attempt_id) || attempt.resource_parent.as_option() != Some(parent) {
        return Err(AuthorizationAttemptEvolveError::IdentityMismatch);
    }
    Ok(())
}

fn require_phase(
    attempt: &state_v1::AuthorizationAttempt,
    allowed: &[v1::AuthorizationAttemptPhase],
) -> Result<(), AuthorizationAttemptEvolveError> {
    let phase = attempt
        .phase
        .as_known()
        .ok_or_else(|| invalid("attempt phase is invalid"))?;
    if !allowed.contains(&phase) {
        return Err(AuthorizationAttemptEvolveError::LifecycleConflict);
    }
    Ok(())
}

fn cleanup_obligations(reason: v1::AuthorizationFailureReason) -> Vec<buffa::EnumValue<types::CleanupObligationKind>> {
    let mut obligations = Vec::new();
    if reason == Reason::ExchangeOutcomeLost {
        obligations.push(Kind::UnknownExchangeGrant.into());
    }
    if matches!(
        reason,
        Reason::IdentityProbeFailed
            | Reason::RequiredScopeNotGranted
            | Reason::AccountMismatch
            | Reason::AccountAlreadyConnected
            | Reason::AuthorizationGenerationStale
            | Reason::ActivationRefused
    ) {
        obligations.push(Kind::DiscardedBundle.into());
    }
    obligations
}

fn failure(
    reason: v1::AuthorizationFailureReason,
    provider_error: Option<v1::ProviderOauthError>,
) -> v1::AuthorizationFailure {
    v1::AuthorizationFailure {
        reason: reason.into(),
        provider_error: provider_error.map(Into::into),
        cleanup_obligations: cleanup_obligations(reason),
    }
}

/// The final disposition of an authorization attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorizationAttemptTerminalReason {
    Completed,
    Failed,
    Expired,
    Cancelled,
}

fn terminal_phase(phase: v1::AuthorizationAttemptPhase) -> Option<AuthorizationAttemptTerminalReason> {
    match phase {
        v1::AuthorizationAttemptPhase::Completed => Some(AuthorizationAttemptTerminalReason::Completed),
        v1::AuthorizationAttemptPhase::Failed => Some(AuthorizationAttemptTerminalReason::Failed),
        v1::AuthorizationAttemptPhase::Expired => Some(AuthorizationAttemptTerminalReason::Expired),
        v1::AuthorizationAttemptPhase::Cancelled => Some(AuthorizationAttemptTerminalReason::Cancelled),
        v1::AuthorizationAttemptPhase::Unspecified
        | v1::AuthorizationAttemptPhase::AwaitingConsent
        | v1::AuthorizationAttemptPhase::CallbackClaimed
        | v1::AuthorizationAttemptPhase::Exchanging
        | v1::AuthorizationAttemptPhase::OutcomeUnknown => None,
    }
}

impl Terminal for AuthorizationAttemptState {
    type Reason = AuthorizationAttemptTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        terminal_phase(state.phase()?)
    }
}

impl Evolve<AuthorizationAttemptEvent> for AuthorizationAttemptState {
    type Error = AuthorizationAttemptEvolveError;

    fn evolve(self, event: &AuthorizationAttemptEvent) -> Result<Self, Self::Error> {
        let event = event
            .0
            .event
            .as_ref()
            .ok_or(AuthorizationAttemptEvolveError::MissingEvent)?;
        let mut state = self;
        let existing = state.0.as_deref_mut().map(|record| &mut record.attempt);
        let next_phase = match event {
            v1::authorization_attempt_event::Event::Begun(begun) => {
                if existing.is_some() {
                    return Err(AuthorizationAttemptEvolveError::AlreadyStarted);
                }
                let parent = begun
                    .resource_parent
                    .as_option()
                    .ok_or_else(|| invalid("genesis parent is required"))?;
                validate_genesis(
                    begun
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    begun.target.as_option().ok_or_else(|| invalid("target is required"))?,
                    begun
                        .request
                        .as_option()
                        .ok_or_else(|| invalid("request is required"))?,
                    begun
                        .callback
                        .as_option()
                        .ok_or_else(|| invalid("callback is required"))?,
                    begun
                        .capsule_ref
                        .as_option()
                        .ok_or_else(|| invalid("capsule is required"))?,
                    begun
                        .expires_at
                        .as_option()
                        .ok_or_else(|| invalid("expiry is required"))?,
                    parent,
                )?;
                return Self::record(state_v1::AuthorizationAttempt {
                    attempt_id: begun.attempt_id.clone(),
                    target: begun.target.clone(),
                    request: begun.request.clone(),
                    callback: begun.callback.clone(),
                    capsule_ref: begun.capsule_ref.clone(),
                    expires_at: begun.expires_at.clone(),
                    phase: v1::AuthorizationAttemptPhase::AwaitingConsent.into(),
                    exchange_origin: Default::default(),
                    captured: Default::default(),
                    authorization_generation: None,
                    failure: Default::default(),
                    resource_parent: begun.resource_parent.clone(),
                });
            }
            v1::authorization_attempt_event::Event::CallbackClaimed(claimed) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    claimed
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    claimed
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(attempt, &[v1::AuthorizationAttemptPhase::AwaitingConsent])?;
                v1::AuthorizationAttemptPhase::CallbackClaimed
            }
            v1::authorization_attempt_event::Event::ExchangeStarted(started) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    started
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    started
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(attempt, &[v1::AuthorizationAttemptPhase::CallbackClaimed])?;
                let request = attempt
                    .request
                    .as_option()
                    .ok_or_else(|| invalid("attempt request is missing"))?;
                if started.redirect_uri != request.redirect_uri || started.resource != request.resource {
                    return Err(invalid("exchange event does not repeat the recorded request"));
                }
                let origin = started
                    .exchange_origin
                    .as_option()
                    .ok_or_else(|| invalid("exchange origin is required"))?;
                if origin.host.is_empty() || origin.port == 0 {
                    return Err(invalid("exchange origin is invalid"));
                }
                attempt.exchange_origin = started.exchange_origin.clone();
                v1::AuthorizationAttemptPhase::Exchanging
            }
            v1::authorization_attempt_event::Event::ExchangeUnknownRecorded(recorded) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    recorded
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    recorded
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(attempt, &[v1::AuthorizationAttemptPhase::Exchanging])?;
                v1::AuthorizationAttemptPhase::OutcomeUnknown
            }
            v1::authorization_attempt_event::Event::GrantedAuthorityCaptured(captured) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    captured
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    captured
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(
                    attempt,
                    &[
                        v1::AuthorizationAttemptPhase::Exchanging,
                        v1::AuthorizationAttemptPhase::OutcomeUnknown,
                    ],
                )?;
                if attempt.captured.is_set() {
                    return Err(AuthorizationAttemptEvolveError::LifecycleConflict);
                }
                let captured = captured
                    .captured
                    .as_option()
                    .ok_or_else(|| invalid("captured authority is required"))?;
                validate_captured(
                    captured,
                    attempt
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("attempt parent is missing"))?,
                )?;
                attempt.captured = captured.clone().into();
                return Ok(state);
            }
            v1::authorization_attempt_event::Event::Completed(completed) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    completed
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    completed
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(
                    attempt,
                    &[
                        v1::AuthorizationAttemptPhase::Exchanging,
                        v1::AuthorizationAttemptPhase::OutcomeUnknown,
                    ],
                )?;
                if !attempt.captured.is_set() {
                    return Err(invalid("completion requires captured authority"));
                }
                let expected = expected_generation(attempt);
                if completed.authorization_generation != expected {
                    return Err(invalid("completion generation does not match the target"));
                }
                attempt.authorization_generation = Some(completed.authorization_generation);
                v1::AuthorizationAttemptPhase::Completed
            }
            v1::authorization_attempt_event::Event::Failed(failed) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    failed
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    failed
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                let failure = failed
                    .failure
                    .as_option()
                    .ok_or_else(|| invalid("failure is required"))?;
                validate_failure_transition(attempt, failure)?;
                attempt.failure = failure.clone().into();
                v1::AuthorizationAttemptPhase::Failed
            }
            v1::authorization_attempt_event::Event::Cancelled(cancelled) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    cancelled
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    cancelled
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(
                    attempt,
                    &[
                        v1::AuthorizationAttemptPhase::AwaitingConsent,
                        v1::AuthorizationAttemptPhase::CallbackClaimed,
                    ],
                )?;
                v1::AuthorizationAttemptPhase::Cancelled
            }
            v1::authorization_attempt_event::Event::Expired(expired) => {
                let attempt = existing.ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    attempt,
                    expired
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    expired
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(
                    attempt,
                    &[
                        v1::AuthorizationAttemptPhase::AwaitingConsent,
                        v1::AuthorizationAttemptPhase::CallbackClaimed,
                    ],
                )?;
                v1::AuthorizationAttemptPhase::Expired
            }
        };
        let record = state
            .0
            .as_deref_mut()
            .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
        record.phase = next_phase;
        record.attempt.phase = next_phase.into();
        Ok(state)
    }
}

fn expected_generation(attempt: &state_v1::AuthorizationAttempt) -> u64 {
    attempt
        .target
        .reconnect
        .as_option()
        .map(|reconnect| reconnect.expected_authorization_generation.saturating_add(1))
        .unwrap_or(1)
}

fn validate_failure_transition(
    attempt: &state_v1::AuthorizationAttempt,
    failure: &v1::AuthorizationFailure,
) -> Result<(), AuthorizationAttemptEvolveError> {
    let phase = attempt
        .phase
        .as_known()
        .ok_or_else(|| invalid("attempt phase is invalid"))?;
    if terminal_phase(phase).is_some() {
        return Err(AuthorizationAttemptEvolveError::LifecycleConflict);
    }
    let reason = failure
        .reason
        .as_known()
        .ok_or_else(|| invalid("failure reason is invalid"))?;
    if reason == v1::AuthorizationFailureReason::Unspecified {
        return Err(invalid("failure reason is required"));
    }
    let provider_error = failure.provider_error.as_ref().map(|error| error.as_known());
    if matches!(
        reason,
        v1::AuthorizationFailureReason::ProviderAuthorizationError
            | v1::AuthorizationFailureReason::ProviderExchangeRejected
    ) {
        if provider_error
            .flatten()
            .is_none_or(|error| error == v1::ProviderOauthError::Unspecified)
        {
            return Err(invalid("provider failure requires a normalized provider error"));
        }
    } else if provider_error.is_some() {
        return Err(invalid("only provider failures carry a provider error"));
    }
    if failure.cleanup_obligations != cleanup_obligations(reason) {
        return Err(invalid("cleanup obligations must be derived by the decider"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct BeginAuthorization(v1::BeginAuthorization);

impl BeginAuthorization {
    pub(crate) fn parent(&self) -> &types::ProjectResourceParent {
        &self.0.resource_parent
    }
}

fn command_input(error: AuthorizationAttemptEvolveError) -> AuthorizationAttemptCommandError {
    match error {
        AuthorizationAttemptEvolveError::IdentityMismatch => AuthorizationAttemptCommandError::IdentityMismatch,
        other => command_invalid(other.to_string()),
    }
}

impl TryFrom<v1::BeginAuthorization> for BeginAuthorization {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::BeginAuthorization) -> Result<Self, Self::Error> {
        let parent = command
            .resource_parent
            .as_option()
            .ok_or_else(|| command_invalid("resource parent is required"))?;
        let target = command
            .target
            .as_option()
            .ok_or_else(|| command_invalid("target is required"))?;
        let request = command
            .request
            .as_option()
            .ok_or_else(|| command_invalid("request is required"))?;
        let callback = command
            .callback
            .as_option()
            .ok_or_else(|| command_invalid("callback is required"))?;
        let capsule = command
            .capsule_ref
            .as_option()
            .ok_or_else(|| command_invalid("capsule is required"))?;
        let expires_at = command
            .expires_at
            .as_option()
            .ok_or_else(|| command_invalid("expiry is required"))?;
        validate_genesis(
            command
                .attempt_id
                .as_option()
                .ok_or_else(|| command_invalid("attempt id is required"))?,
            target,
            request,
            callback,
            capsule,
            expires_at,
            parent,
        )
        .map_err(command_input)?;
        Ok(Self(command))
    }
}

impl Decider for BeginAuthorization {
    type StreamId = str;
    type State = AuthorizationAttemptState;
    type Event = AuthorizationAttemptEvent;
    type DecideError = AuthorizationAttemptCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.attempt_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(AuthorizationAttemptCommandError::AlreadyExists);
        }
        Ok(Decision::event(v1::AuthorizationBegun {
            attempt_id: command.0.attempt_id.clone(),
            target: command.0.target.clone(),
            request: command.0.request.clone(),
            callback: command.0.callback.clone(),
            capsule_ref: command.0.capsule_ref.clone(),
            expires_at: command.0.expires_at.clone(),
            resource_parent: command.0.resource_parent.clone(),
        }))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttemptTransition {
    attempt_id: types::AuthorizationAttemptId,
    parent: types::ProjectResourceParent,
    action: AttemptAction,
}

#[derive(Clone, Debug, PartialEq)]
enum AttemptAction {
    ClaimCallback {
        binding: v1::CallbackBinding,
        issuer: Option<types::Issuer>,
    },
    StartExchange(v1::ExchangeOrigin),
    RecordExchangeUnknown,
    CaptureAuthority(v1::CapturedAuthority),
    Complete(u64),
    Fail {
        reason: v1::AuthorizationFailureReason,
        provider_error: Option<v1::ProviderOauthError>,
    },
    Cancel,
    Expire,
}

impl AttemptTransition {
    fn new(
        attempt_id: Option<types::AuthorizationAttemptId>,
        parent: Option<types::ProjectResourceParent>,
        action: AttemptAction,
    ) -> Result<Self, AuthorizationAttemptCommandError> {
        let attempt_id = attempt_id.ok_or_else(|| command_invalid("attempt id is required"))?;
        let parent = parent.ok_or_else(|| command_invalid("resource parent is required"))?;
        validate_attempt_id(&attempt_id).map_err(command_input)?;
        validate_parent(&parent).map_err(command_input)?;
        Ok(Self {
            attempt_id,
            parent,
            action,
        })
    }

    pub(crate) fn parent(&self) -> &types::ProjectResourceParent {
        &self.parent
    }

    pub(super) fn require_binding(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
    ) -> Result<(), AuthorizationAttemptCommandError> {
        ensure_identity(attempt, &self.attempt_id, &self.parent).map_err(command_input)?;
        if let AttemptAction::ClaimCallback { binding, issuer } = &self.action {
            if attempt.phase.as_known() != Some(v1::AuthorizationAttemptPhase::AwaitingConsent) {
                return Err(AuthorizationAttemptCommandError::LifecycleConflict);
            }
            let request = &attempt.request;
            if attempt.callback.as_option() != Some(binding)
                || (issuer.as_ref() != request.expected_issuer.as_option()
                    && (request.response_issuer_required || issuer.is_some()))
            {
                return Err(AuthorizationAttemptCommandError::CallbackRejected);
            }
        }
        Ok(())
    }
}

impl TryFrom<v1::ClaimOAuthCallback> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::ClaimOAuthCallback) -> Result<Self, Self::Error> {
        let binding = v1::CallbackBinding {
            state_nonce_id: command.state_nonce_id,
            state_signing_version: command.state_signing_version,
            browser_binding_digest: command.browser_binding_digest,
            initiator_binding: command.initiator_binding,
        };
        validate_callback(&binding).map_err(command_input)?;
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::ClaimCallback {
                binding,
                issuer: command.response_issuer.into_option(),
            },
        )
    }
}

impl TryFrom<v1::StartCodeExchange> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::StartCodeExchange) -> Result<Self, Self::Error> {
        let origin = command
            .exchange_origin
            .into_option()
            .ok_or_else(|| command_invalid("exchange origin is required"))?;
        if origin.host.is_empty() || origin.port == 0 {
            return Err(command_invalid("exchange origin is invalid"));
        }
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::StartExchange(origin),
        )
    }
}

impl TryFrom<v1::RecordExchangeUnknown> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::RecordExchangeUnknown) -> Result<Self, Self::Error> {
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::RecordExchangeUnknown,
        )
    }
}

impl TryFrom<v1::CaptureGrantedAuthority> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::CaptureGrantedAuthority) -> Result<Self, Self::Error> {
        let captured = command
            .captured
            .into_option()
            .ok_or_else(|| command_invalid("captured authority is required"))?;
        let parent = command
            .resource_parent
            .as_option()
            .ok_or_else(|| command_invalid("resource parent is required"))?;
        validate_captured(&captured, parent).map_err(command_input)?;
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::CaptureAuthority(captured),
        )
    }
}

impl TryFrom<v1::CompleteAuthorization> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::CompleteAuthorization) -> Result<Self, Self::Error> {
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::Complete(command.authorization_generation),
        )
    }
}

impl TryFrom<v1::FailAuthorization> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::FailAuthorization) -> Result<Self, Self::Error> {
        let reason = command
            .reason
            .as_known()
            .ok_or_else(|| command_invalid("failure reason is required"))?;
        if reason == v1::AuthorizationFailureReason::Unspecified {
            return Err(command_invalid("failure reason is required"));
        }
        if matches!(
            reason,
            v1::AuthorizationFailureReason::RequiredScopeNotGranted | v1::AuthorizationFailureReason::AccountMismatch
        ) {
            return Err(AuthorizationAttemptCommandError::FailureReasonNotAdmitted);
        }
        let provider_error = command.provider_error.as_ref().map(|error| error.as_known());
        if matches!(
            reason,
            v1::AuthorizationFailureReason::ProviderAuthorizationError
                | v1::AuthorizationFailureReason::ProviderExchangeRejected
        ) {
            if provider_error
                .flatten()
                .is_none_or(|error| error == v1::ProviderOauthError::Unspecified)
            {
                return Err(command_invalid("provider failure requires a normalized provider error"));
            }
        } else if provider_error.is_some() {
            return Err(command_invalid("only provider failures carry a provider error"));
        }
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::Fail {
                reason,
                provider_error: provider_error.flatten(),
            },
        )
    }
}

impl TryFrom<v1::CancelAuthorization> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::CancelAuthorization) -> Result<Self, Self::Error> {
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::Cancel,
        )
    }
}

impl TryFrom<v1::ExpireAuthorization> for AttemptTransition {
    type Error = AuthorizationAttemptCommandError;

    fn try_from(command: v1::ExpireAuthorization) -> Result<Self, Self::Error> {
        Self::new(
            command.attempt_id.into_option(),
            command.resource_parent.into_option(),
            AttemptAction::Expire,
        )
    }
}

impl Decider for AttemptTransition {
    type StreamId = str;
    type State = AuthorizationAttemptState;
    type Event = AuthorizationAttemptEvent;
    type DecideError = AuthorizationAttemptCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.attempt_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let record = state.0.as_ref().ok_or(AuthorizationAttemptCommandError::NotFound)?;
        let attempt = &record.attempt;
        command.require_binding(attempt)?;
        let phase = record.phase;
        match &command.action {
            AttemptAction::ClaimCallback { .. } => Ok(Decision::event(v1::OAuthCallbackClaimed {
                attempt_id: command.attempt_id.clone().into(),
                resource_parent: command.parent.clone().into(),
            })),
            AttemptAction::StartExchange(origin) => {
                if phase != v1::AuthorizationAttemptPhase::CallbackClaimed {
                    return Err(AuthorizationAttemptCommandError::LifecycleConflict);
                }
                Ok(Decision::event(v1::CodeExchangeStarted {
                    attempt_id: command.attempt_id.clone().into(),
                    exchange_origin: origin.clone().into(),
                    redirect_uri: attempt.request.redirect_uri.clone(),
                    resource: attempt.request.resource.clone(),
                    resource_parent: command.parent.clone().into(),
                }))
            }
            AttemptAction::RecordExchangeUnknown => {
                if phase != v1::AuthorizationAttemptPhase::Exchanging {
                    return Err(AuthorizationAttemptCommandError::LifecycleConflict);
                }
                Ok(Decision::event(v1::ExchangeUnknownRecorded {
                    attempt_id: command.attempt_id.clone().into(),
                    resource_parent: command.parent.clone().into(),
                }))
            }
            AttemptAction::CaptureAuthority(captured) => decide_capture(attempt, phase, command, captured),
            AttemptAction::Complete(generation) => decide_complete(attempt, phase, command, *generation),
            AttemptAction::Fail { reason, provider_error } => {
                decide_fail(attempt, phase, command, *reason, *provider_error)
            }
            AttemptAction::Cancel | AttemptAction::Expire
                if matches!(
                    phase,
                    v1::AuthorizationAttemptPhase::Exchanging | v1::AuthorizationAttemptPhase::OutcomeUnknown
                ) =>
            {
                Err(AuthorizationAttemptCommandError::ExchangeSent)
            }
            AttemptAction::Cancel => Ok(Decision::event(v1::AuthorizationCancelled {
                attempt_id: command.attempt_id.clone().into(),
                resource_parent: command.parent.clone().into(),
            })),
            AttemptAction::Expire => Ok(Decision::event(v1::AuthorizationExpired {
                attempt_id: command.attempt_id.clone().into(),
                resource_parent: command.parent.clone().into(),
            })),
        }
    }
}

fn decide_capture(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    command: &AttemptTransition,
    captured: &v1::CapturedAuthority,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    if !matches!(
        phase,
        v1::AuthorizationAttemptPhase::Exchanging | v1::AuthorizationAttemptPhase::OutcomeUnknown
    ) {
        return Err(AuthorizationAttemptCommandError::LifecycleConflict);
    }
    if attempt.captured.is_set() {
        return Err(AuthorizationAttemptCommandError::AuthorityAlreadyCaptured);
    }
    let target = &attempt.target;
    if let Some(reconnect) = target.reconnect.as_option() {
        let observed = captured.provider_account.fingerprint.as_option();
        if reconnect.expected_fingerprint.as_option() != observed {
            return Ok(Decision::event(v1::AuthorizationFailed {
                attempt_id: command.attempt_id.clone().into(),
                failure: failure(v1::AuthorizationFailureReason::AccountMismatch, None).into(),
                resource_parent: command.parent.clone().into(),
            }));
        }
    }

    let requested = &attempt.request.authority;
    let granted = &captured.granted_authority;
    let granted_scopes: BTreeSet<&str> = granted.scopes.iter().map(|scope| scope.value.as_str()).collect();
    if requested
        .required_scopes
        .iter()
        .any(|scope| !granted_scopes.contains(scope.value.as_str()))
    {
        return Ok(Decision::event(v1::AuthorizationFailed {
            attempt_id: command.attempt_id.clone().into(),
            failure: failure(v1::AuthorizationFailureReason::RequiredScopeNotGranted, None).into(),
            resource_parent: command.parent.clone().into(),
        }));
    }

    Ok(Decision::event(v1::GrantedAuthorityCaptured {
        attempt_id: command.attempt_id.clone().into(),
        captured: captured.clone().into(),
        resource_parent: command.parent.clone().into(),
    }))
}

fn decide_complete(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    command: &AttemptTransition,
    generation: u64,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    if !matches!(
        phase,
        v1::AuthorizationAttemptPhase::Exchanging | v1::AuthorizationAttemptPhase::OutcomeUnknown
    ) {
        return Err(AuthorizationAttemptCommandError::LifecycleConflict);
    }
    if !attempt.captured.is_set() {
        return Err(AuthorizationAttemptCommandError::AuthorityNotCaptured);
    }
    let expected = expected_generation(attempt);
    if generation != expected {
        return Err(AuthorizationAttemptCommandError::GenerationMismatch);
    }
    Ok(Decision::event(v1::AuthorizationCompleted {
        attempt_id: command.attempt_id.clone().into(),
        authorization_generation: generation,
        resource_parent: command.parent.clone().into(),
    }))
}

fn decide_fail(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    command: &AttemptTransition,
    reason: v1::AuthorizationFailureReason,
    provider_error: Option<v1::ProviderOauthError>,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    let captured = attempt.captured.is_set();
    let allowed = match reason {
        v1::AuthorizationFailureReason::ProviderAuthorizationError => {
            phase == v1::AuthorizationAttemptPhase::CallbackClaimed
        }
        v1::AuthorizationFailureReason::ProviderExchangeRejected => {
            phase == v1::AuthorizationAttemptPhase::Exchanging && !captured
        }
        v1::AuthorizationFailureReason::ExchangeInputLost => {
            matches!(
                phase,
                v1::AuthorizationAttemptPhase::CallbackClaimed | v1::AuthorizationAttemptPhase::Exchanging
            ) && !captured
        }
        v1::AuthorizationFailureReason::ExchangeOutcomeLost => {
            phase == v1::AuthorizationAttemptPhase::OutcomeUnknown && !captured
        }
        v1::AuthorizationFailureReason::IdentityProbeFailed => {
            matches!(
                phase,
                v1::AuthorizationAttemptPhase::Exchanging | v1::AuthorizationAttemptPhase::OutcomeUnknown
            ) && !captured
        }
        v1::AuthorizationFailureReason::AccountAlreadyConnected => captured && attempt.target.reconnect.is_unset(),
        v1::AuthorizationFailureReason::AuthorizationGenerationStale => captured && attempt.target.reconnect.is_set(),
        v1::AuthorizationFailureReason::ActivationRefused => captured,
        v1::AuthorizationFailureReason::StateSigningKeyRevoked => matches!(
            phase,
            v1::AuthorizationAttemptPhase::AwaitingConsent | v1::AuthorizationAttemptPhase::CallbackClaimed
        ),
        _ => false,
    };
    if !allowed {
        return Err(AuthorizationAttemptCommandError::FailureReasonNotAdmitted);
    }
    Ok(Decision::event(v1::AuthorizationFailed {
        attempt_id: command.attempt_id.clone().into(),
        failure: failure(reason, provider_error).into(),
        resource_parent: command.parent.clone().into(),
    }))
}

pub fn authorization_status(
    attempt: &state_v1::AuthorizationAttempt,
    stream_revision: u64,
    observed_at: buffa_types::google::protobuf::Timestamp,
) -> Option<trogonai_connections_proto::control::v1alpha1::AuthorizationStatus> {
    let parent = attempt.resource_parent.as_option()?.clone();
    let target = attempt.target.as_option()?;
    let attempt_id = attempt.attempt_id.as_option()?.clone();
    let connection_id = target.connection_id.as_option()?.clone();
    let phase = attempt.phase.as_known()?;
    let failure = match attempt.failure.as_option() {
        Some(failure) => {
            let reason = match failure.reason.as_known()? {
                v1::AuthorizationFailureReason::ProviderAuthorizationError
                | v1::AuthorizationFailureReason::ProviderExchangeRejected => {
                    control_v1::ControlFailureReason::ProviderRejected
                }
                v1::AuthorizationFailureReason::ExchangeOutcomeLost => control_v1::ControlFailureReason::OutcomeUnknown,
                v1::AuthorizationFailureReason::AccountAlreadyConnected => {
                    control_v1::ControlFailureReason::AccountAlreadyConnected
                }
                v1::AuthorizationFailureReason::AccountMismatch => control_v1::ControlFailureReason::AccountMismatch,
                v1::AuthorizationFailureReason::AuthorizationGenerationStale => {
                    control_v1::ControlFailureReason::RevisionConflict
                }
                _ => control_v1::ControlFailureReason::AuthorizationFailed,
            };
            Some(control_v1::ControlFailure {
                reason: reason.into(),
                retry_after: Default::default(),
            })
        }
        None => None,
    };
    Some(control_v1::AuthorizationStatus {
        resource: resources_v1::AuthorizationAttemptResourceName {
            resource_parent: parent.clone().into(),
            attempt_id: attempt_id.into(),
        }
        .into(),
        connection: types::ConnectionResourceName {
            resource_parent: parent.clone().into(),
            connection_id: connection_id.into(),
        }
        .into(),
        phase: phase.into(),
        expires_at: attempt.expires_at.clone(),
        stream_revision,
        observed_at: observed_at.into(),
        failure: failure.into(),
        resource_parent: parent.into(),
    })
}
