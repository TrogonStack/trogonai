use trogonai_proto::connections::control::v1alpha1 as control_v1;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use types::CleanupObligationKind as Kind;
use v1::AuthorizationFailureReason as Reason;

use std::collections::BTreeSet;

use buffa::{Message as _, MessageName as _};
use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};
use trogonai_proto::connections::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_proto::connections::authorization_attempts::v1alpha1 as v1;
use trogonai_proto::connections::types::v1alpha1 as types;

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
pub struct AuthorizationAttemptState(pub state_v1::State);

impl AuthorizationAttemptState {
    pub fn present(&self) -> Option<&state_v1::AuthorizationAttempt> {
        match &self.0.state {
            Some(state_v1::state::State::Present(attempt)) => Some(attempt),
            _ => None,
        }
    }

    pub fn phase(&self) -> Option<v1::AuthorizationAttemptPhase> {
        self.present()?.phase.as_known()
    }

    fn into_present(attempt: state_v1::AuthorizationAttempt) -> Self {
        Self(state_v1::State {
            state: Some(state_v1::state::State::Present(Box::new(attempt))),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthorizationAttemptEvent(pub v1::AuthorizationAttemptEvent);

/// Decodes the durable staging fact without replaying the whole attempt.
/// Unknown event types are ignored by the continuation worker so the worker
/// can share the protected attempt stream with future lifecycle events.
pub fn decode_credential_staged_event(
    event_type: &str,
    payload: &[u8],
) -> Result<Option<v1::AuthorizationCredentialStaged>, buffa::DecodeError> {
    if event_type != v1::AuthorizationCredentialStaged::FULL_NAME {
        return Ok(None);
    }
    Ok(Some(v1::AuthorizationCredentialStaged::decode_from_slice(payload)?))
}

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
event_conversion!(v1::AuthorizationCredentialStaged, CredentialStaged);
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
            Some(v1::authorization_attempt_event::Event::CredentialStaged(_)) => {
                Ok(v1::AuthorizationCredentialStaged::FULL_NAME)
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
            Some(v1::authorization_attempt_event::Event::CredentialStaged(event)) => Ok(event.encode_to_vec()),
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

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let decoded = if event.event_type == v1::AuthorizationBegun::FULL_NAME {
            v1::AuthorizationBegun::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::OAuthCallbackClaimed::FULL_NAME {
            v1::OAuthCallbackClaimed::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::CodeExchangeStarted::FULL_NAME {
            v1::CodeExchangeStarted::decode_from_slice(event.payload).map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::ExchangeUnknownRecorded::FULL_NAME {
            v1::ExchangeUnknownRecorded::decode_from_slice(event.payload)
                .map(v1::authorization_attempt_event::Event::from)
        } else if event.event_type == v1::AuthorizationCredentialStaged::FULL_NAME {
            v1::AuthorizationCredentialStaged::decode_from_slice(event.payload)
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
            return Ok(EventDecodeOutcome::Skipped);
        };
        match decoded {
            Ok(event) => Ok(EventDecodeOutcome::Decoded(Self(v1::AuthorizationAttemptEvent {
                event: Some(event),
            }))),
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
    capsule: &trogonai_proto::secrets::v1alpha1::SecretRef,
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
    capsule: &trogonai_proto::secrets::v1alpha1::SecretRef,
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

impl Evolve<AuthorizationAttemptEvent> for AuthorizationAttemptState {
    type Error = AuthorizationAttemptEvolveError;

    fn evolve(self, event: &AuthorizationAttemptEvent) -> Result<Self, Self::Error> {
        let event = event
            .0
            .event
            .as_ref()
            .ok_or(AuthorizationAttemptEvolveError::MissingEvent)?;
        match event {
            v1::authorization_attempt_event::Event::Begun(begun) => {
                if self.present().is_some() {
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
                Ok(Self::into_present(state_v1::AuthorizationAttempt {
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
                }))
            }
            v1::authorization_attempt_event::Event::CallbackClaimed(claimed) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
                    claimed
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    claimed
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(&attempt, &[v1::AuthorizationAttemptPhase::AwaitingConsent])?;
                attempt.phase = v1::AuthorizationAttemptPhase::CallbackClaimed.into();
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::ExchangeStarted(started) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
                    started
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    started
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(&attempt, &[v1::AuthorizationAttemptPhase::CallbackClaimed])?;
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
                attempt.phase = v1::AuthorizationAttemptPhase::Exchanging.into();
                attempt.exchange_origin = started.exchange_origin.clone();
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::ExchangeUnknownRecorded(recorded) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
                    recorded
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    recorded
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(&attempt, &[v1::AuthorizationAttemptPhase::Exchanging])?;
                attempt.phase = v1::AuthorizationAttemptPhase::OutcomeUnknown.into();
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::CredentialStaged(staged) => {
                let attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
                    staged
                        .attempt_id
                        .as_option()
                        .ok_or_else(|| invalid("attempt id is required"))?,
                    staged
                        .resource_parent
                        .as_option()
                        .ok_or_else(|| invalid("event parent is required"))?,
                )?;
                require_phase(
                    &attempt,
                    &[
                        v1::AuthorizationAttemptPhase::Exchanging,
                        v1::AuthorizationAttemptPhase::OutcomeUnknown,
                    ],
                )?;
                let bundle = staged
                    .staged_bundle_ref
                    .as_option()
                    .ok_or_else(|| invalid("staged bundle is required"))?;
                if bundle.secret.as_option().is_none_or(|secret| secret.id.is_empty()) || bundle.version == 0 {
                    return Err(invalid("staged bundle is invalid"));
                }
                let principal = staged
                    .initiating_principal
                    .as_option()
                    .ok_or_else(|| invalid("initiating principal is required"))?;
                if principal.value.is_empty() {
                    return Err(invalid("initiating principal is invalid"));
                }
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::GrantedAuthorityCaptured(captured) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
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
                    &attempt,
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
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::Completed(completed) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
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
                    &attempt,
                    &[
                        v1::AuthorizationAttemptPhase::Exchanging,
                        v1::AuthorizationAttemptPhase::OutcomeUnknown,
                    ],
                )?;
                if !attempt.captured.is_set() {
                    return Err(invalid("completion requires captured authority"));
                }
                let expected = expected_generation(&attempt)?;
                if completed.authorization_generation != expected {
                    return Err(invalid("completion generation does not match the target"));
                }
                attempt.phase = v1::AuthorizationAttemptPhase::Completed.into();
                attempt.authorization_generation = Some(completed.authorization_generation);
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::Failed(failed) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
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
                validate_failure_transition(&attempt, failure)?;
                attempt.phase = v1::AuthorizationAttemptPhase::Failed.into();
                attempt.failure = failure.clone().into();
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::Cancelled(cancelled) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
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
                    &attempt,
                    &[
                        v1::AuthorizationAttemptPhase::AwaitingConsent,
                        v1::AuthorizationAttemptPhase::CallbackClaimed,
                    ],
                )?;
                attempt.phase = v1::AuthorizationAttemptPhase::Cancelled.into();
                Ok(Self::into_present(attempt))
            }
            v1::authorization_attempt_event::Event::Expired(expired) => {
                let mut attempt = self
                    .present()
                    .cloned()
                    .ok_or(AuthorizationAttemptEvolveError::MissingGenesis)?;
                ensure_identity(
                    &attempt,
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
                    &attempt,
                    &[
                        v1::AuthorizationAttemptPhase::AwaitingConsent,
                        v1::AuthorizationAttemptPhase::CallbackClaimed,
                    ],
                )?;
                attempt.phase = v1::AuthorizationAttemptPhase::Expired.into();
                Ok(Self::into_present(attempt))
            }
        }
    }
}

fn expected_generation(attempt: &state_v1::AuthorizationAttempt) -> Result<u64, AuthorizationAttemptEvolveError> {
    let target = attempt
        .target
        .as_option()
        .ok_or_else(|| invalid("attempt target is missing"))?;
    Ok(target
        .reconnect
        .as_option()
        .map(|reconnect| reconnect.expected_authorization_generation.saturating_add(1))
        .unwrap_or(1))
}

fn validate_failure_transition(
    attempt: &state_v1::AuthorizationAttempt,
    failure: &v1::AuthorizationFailure,
) -> Result<(), AuthorizationAttemptEvolveError> {
    let phase = attempt
        .phase
        .as_known()
        .ok_or_else(|| invalid("attempt phase is invalid"))?;
    if matches!(
        phase,
        v1::AuthorizationAttemptPhase::Completed
            | v1::AuthorizationAttemptPhase::Failed
            | v1::AuthorizationAttemptPhase::Expired
            | v1::AuthorizationAttemptPhase::Cancelled
    ) {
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
pub struct BeginAuthorization(pub v1::BeginAuthorization);

impl BeginAuthorization {
    fn attempt_id(&self) -> &str {
        self.0
            .attempt_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }
}

impl Decider for BeginAuthorization {
    type StreamId = str;
    type State = AuthorizationAttemptState;
    type Event = AuthorizationAttemptEvent;
    type DecideError = AuthorizationAttemptCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        self.attempt_id()
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(AuthorizationAttemptCommandError::AlreadyExists);
        }
        let parent = command
            .0
            .resource_parent
            .as_option()
            .ok_or_else(|| command_invalid("resource parent is required"))?;
        let target = command
            .0
            .target
            .as_option()
            .ok_or_else(|| command_invalid("target is required"))?;
        let request = command
            .0
            .request
            .as_option()
            .ok_or_else(|| command_invalid("request is required"))?;
        let callback = command
            .0
            .callback
            .as_option()
            .ok_or_else(|| command_invalid("callback is required"))?;
        let capsule = command
            .0
            .capsule_ref
            .as_option()
            .ok_or_else(|| command_invalid("capsule is required"))?;
        let expires_at = command
            .0
            .expires_at
            .as_option()
            .ok_or_else(|| command_invalid("expiry is required"))?;
        validate_genesis(
            command
                .0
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
        .map_err(|error| match error {
            AuthorizationAttemptEvolveError::IdentityMismatch => AuthorizationAttemptCommandError::IdentityMismatch,
            other => command_invalid(other.to_string()),
        })?;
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
pub enum AttemptTransition {
    ClaimCallback(v1::ClaimOAuthCallback),
    StartExchange(v1::StartCodeExchange),
    RecordExchangeUnknown(v1::RecordExchangeUnknown),
    StageAuthorizationCredential(v1::StageAuthorizationCredential),
    CaptureAuthority(v1::CaptureGrantedAuthority),
    Complete(v1::CompleteAuthorization),
    Fail(v1::FailAuthorization),
    Cancel(v1::CancelAuthorization),
    Expire(v1::ExpireAuthorization),
}

impl AttemptTransition {
    fn attempt_id(&self) -> &str {
        let id = match self {
            Self::ClaimCallback(command) => &command.attempt_id,
            Self::StartExchange(command) => &command.attempt_id,
            Self::RecordExchangeUnknown(command) => &command.attempt_id,
            Self::StageAuthorizationCredential(command) => &command.attempt_id,
            Self::CaptureAuthority(command) => &command.attempt_id,
            Self::Complete(command) => &command.attempt_id,
            Self::Fail(command) => &command.attempt_id,
            Self::Cancel(command) => &command.attempt_id,
            Self::Expire(command) => &command.attempt_id,
        };
        id.as_option().map(|id| id.value.as_str()).unwrap_or_default()
    }

    pub(crate) fn parent(&self) -> Option<&types::ProjectResourceParent> {
        match self {
            Self::ClaimCallback(command) => command.resource_parent.as_option(),
            Self::StartExchange(command) => command.resource_parent.as_option(),
            Self::RecordExchangeUnknown(command) => command.resource_parent.as_option(),
            Self::StageAuthorizationCredential(command) => command.resource_parent.as_option(),
            Self::CaptureAuthority(command) => command.resource_parent.as_option(),
            Self::Complete(command) => command.resource_parent.as_option(),
            Self::Fail(command) => command.resource_parent.as_option(),
            Self::Cancel(command) => command.resource_parent.as_option(),
            Self::Expire(command) => command.resource_parent.as_option(),
        }
    }
}

impl Decider for AttemptTransition {
    type StreamId = str;
    type State = AuthorizationAttemptState;
    type Event = AuthorizationAttemptEvent;
    type DecideError = AuthorizationAttemptCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        self.attempt_id()
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let attempt = state.present().ok_or(AuthorizationAttemptCommandError::NotFound)?;
        let attempt_id = match command {
            Self::ClaimCallback(command) => command.attempt_id.as_option(),
            Self::StartExchange(command) => command.attempt_id.as_option(),
            Self::RecordExchangeUnknown(command) => command.attempt_id.as_option(),
            Self::StageAuthorizationCredential(command) => command.attempt_id.as_option(),
            Self::CaptureAuthority(command) => command.attempt_id.as_option(),
            Self::Complete(command) => command.attempt_id.as_option(),
            Self::Fail(command) => command.attempt_id.as_option(),
            Self::Cancel(command) => command.attempt_id.as_option(),
            Self::Expire(command) => command.attempt_id.as_option(),
        }
        .ok_or_else(|| command_invalid("attempt id is required"))?;
        if attempt.attempt_id.as_option() != Some(attempt_id) || command.parent() != attempt.resource_parent.as_option()
        {
            return Err(AuthorizationAttemptCommandError::IdentityMismatch);
        }
        let phase = attempt
            .phase
            .as_known()
            .ok_or_else(|| command_invalid("attempt phase is invalid"))?;
        match command {
            Self::ClaimCallback(claim) => decide_claim(attempt, phase, claim),
            Self::StartExchange(start) => decide_start_exchange(attempt, phase, start),
            Self::RecordExchangeUnknown(record) => decide_exchange_unknown(phase, record),
            Self::StageAuthorizationCredential(staged) => decide_credential_staged(phase, staged),
            Self::CaptureAuthority(capture) => decide_capture(attempt, phase, capture),
            Self::Complete(complete) => decide_complete(attempt, phase, complete),
            Self::Fail(fail) => decide_fail(attempt, phase, fail),
            Self::Cancel(cancel) => decide_cancel(phase, cancel),
            Self::Expire(expire) => decide_expire(phase, expire),
        }
    }
}

fn decide_claim(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    claim: &v1::ClaimOAuthCallback,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    if phase != v1::AuthorizationAttemptPhase::AwaitingConsent {
        return Err(AuthorizationAttemptCommandError::LifecycleConflict);
    }
    let callback = attempt
        .callback
        .as_option()
        .ok_or_else(|| command_invalid("attempt callback is missing"))?;
    let request = attempt
        .request
        .as_option()
        .ok_or_else(|| command_invalid("attempt request is missing"))?;
    let response_issuer = claim.response_issuer.as_option();
    let issuer_matches = response_issuer == request.expected_issuer.as_option();
    if !issuer_matches && (request.response_issuer_required || response_issuer.is_some()) {
        return Err(AuthorizationAttemptCommandError::CallbackRejected);
    }
    if claim.state_nonce_id != callback.state_nonce_id
        || claim.state_signing_version != callback.state_signing_version
        || claim.browser_binding_digest != callback.browser_binding_digest
        || claim.initiator_binding != callback.initiator_binding
    {
        return Err(AuthorizationAttemptCommandError::CallbackRejected);
    }
    Ok(Decision::event(v1::OAuthCallbackClaimed {
        attempt_id: claim.attempt_id.clone(),
        resource_parent: claim.resource_parent.clone(),
    }))
}

fn decide_start_exchange(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    start: &v1::StartCodeExchange,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    if phase != v1::AuthorizationAttemptPhase::CallbackClaimed {
        return Err(AuthorizationAttemptCommandError::LifecycleConflict);
    }
    let origin = start
        .exchange_origin
        .as_option()
        .ok_or_else(|| command_invalid("exchange origin is required"))?;
    if origin.host.is_empty() || origin.port == 0 {
        return Err(command_invalid("exchange origin is invalid"));
    }
    let request = attempt
        .request
        .as_option()
        .ok_or_else(|| command_invalid("attempt request is missing"))?;
    Ok(Decision::event(v1::CodeExchangeStarted {
        attempt_id: start.attempt_id.clone(),
        exchange_origin: start.exchange_origin.clone(),
        redirect_uri: request.redirect_uri.clone(),
        resource: request.resource.clone(),
        resource_parent: start.resource_parent.clone(),
    }))
}

fn decide_exchange_unknown(
    phase: v1::AuthorizationAttemptPhase,
    command: &v1::RecordExchangeUnknown,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    if phase != v1::AuthorizationAttemptPhase::Exchanging {
        return Err(AuthorizationAttemptCommandError::LifecycleConflict);
    }
    Ok(Decision::event(v1::ExchangeUnknownRecorded {
        attempt_id: command.attempt_id.clone(),
        resource_parent: command.resource_parent.clone(),
    }))
}

fn decide_credential_staged(
    phase: v1::AuthorizationAttemptPhase,
    staged: &v1::StageAuthorizationCredential,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    if !matches!(
        phase,
        v1::AuthorizationAttemptPhase::Exchanging | v1::AuthorizationAttemptPhase::OutcomeUnknown
    ) {
        return Err(AuthorizationAttemptCommandError::LifecycleConflict);
    }
    let bundle = staged
        .staged_bundle_ref
        .as_option()
        .ok_or_else(|| command_invalid("staged bundle is required"))?;
    if bundle.secret.as_option().is_none_or(|secret| secret.id.is_empty()) || bundle.version == 0 {
        return Err(command_invalid("staged bundle is invalid"));
    }
    let principal = staged
        .initiating_principal
        .as_option()
        .ok_or_else(|| command_invalid("initiating principal is required"))?;
    if principal.value.is_empty() {
        return Err(command_invalid("initiating principal is invalid"));
    }
    Ok(Decision::event(v1::AuthorizationCredentialStaged {
        attempt_id: staged.attempt_id.clone(),
        staged_bundle_ref: staged.staged_bundle_ref.clone(),
        initiating_principal: staged.initiating_principal.clone(),
        resource_parent: staged.resource_parent.clone(),
    }))
}

fn decide_capture(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    capture: &v1::CaptureGrantedAuthority,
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
    let captured = capture
        .captured
        .as_option()
        .ok_or_else(|| command_invalid("captured authority is required"))?;
    let parent = attempt
        .resource_parent
        .as_option()
        .ok_or_else(|| command_invalid("attempt parent is missing"))?;
    validate_captured(captured, parent).map_err(|error| match error {
        AuthorizationAttemptEvolveError::IdentityMismatch => AuthorizationAttemptCommandError::IdentityMismatch,
        other => command_invalid(other.to_string()),
    })?;

    let target = attempt
        .target
        .as_option()
        .ok_or_else(|| command_invalid("attempt target is missing"))?;
    if let Some(reconnect) = target.reconnect.as_option() {
        let observed = captured
            .provider_account
            .as_option()
            .and_then(|account| account.fingerprint.as_option())
            .ok_or_else(|| command_invalid("provider account fingerprint is required"))?;
        if reconnect.expected_fingerprint.as_option() != Some(observed) {
            return Ok(Decision::event(v1::AuthorizationFailed {
                attempt_id: capture.attempt_id.clone(),
                failure: failure(v1::AuthorizationFailureReason::AccountMismatch, None).into(),
                resource_parent: capture.resource_parent.clone(),
            }));
        }
    }

    let requested = attempt
        .request
        .as_option()
        .and_then(|request| request.authority.as_option())
        .ok_or_else(|| command_invalid("requested authority is missing"))?;
    let granted = captured
        .granted_authority
        .as_option()
        .ok_or_else(|| command_invalid("granted authority is required"))?;
    let granted_scopes: BTreeSet<&str> = granted.scopes.iter().map(|scope| scope.value.as_str()).collect();
    if requested
        .required_scopes
        .iter()
        .any(|scope| !granted_scopes.contains(scope.value.as_str()))
    {
        return Ok(Decision::event(v1::AuthorizationFailed {
            attempt_id: capture.attempt_id.clone(),
            failure: failure(v1::AuthorizationFailureReason::RequiredScopeNotGranted, None).into(),
            resource_parent: capture.resource_parent.clone(),
        }));
    }

    Ok(Decision::event(v1::GrantedAuthorityCaptured {
        attempt_id: capture.attempt_id.clone(),
        captured: capture.captured.clone(),
        resource_parent: capture.resource_parent.clone(),
    }))
}

fn decide_complete(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    complete: &v1::CompleteAuthorization,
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
    let expected = expected_generation(attempt).map_err(|error| command_invalid(error.to_string()))?;
    if complete.authorization_generation != expected {
        return Err(AuthorizationAttemptCommandError::GenerationMismatch);
    }
    Ok(Decision::event(v1::AuthorizationCompleted {
        attempt_id: complete.attempt_id.clone(),
        authorization_generation: complete.authorization_generation,
        resource_parent: complete.resource_parent.clone(),
    }))
}

fn decide_fail(
    attempt: &state_v1::AuthorizationAttempt,
    phase: v1::AuthorizationAttemptPhase,
    fail: &v1::FailAuthorization,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    let reason = fail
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
        v1::AuthorizationFailureReason::AccountAlreadyConnected => {
            captured
                && attempt
                    .target
                    .as_option()
                    .is_some_and(|target| target.reconnect.as_option().is_none())
        }
        v1::AuthorizationFailureReason::AuthorizationGenerationStale => {
            captured
                && attempt
                    .target
                    .as_option()
                    .is_some_and(|target| target.reconnect.as_option().is_some())
        }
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
    let provider_error = fail.provider_error.as_ref().map(|error| error.as_known());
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
    Ok(Decision::event(v1::AuthorizationFailed {
        attempt_id: fail.attempt_id.clone(),
        failure: failure(reason, provider_error.flatten()).into(),
        resource_parent: fail.resource_parent.clone(),
    }))
}

fn decide_cancel(
    phase: v1::AuthorizationAttemptPhase,
    command: &v1::CancelAuthorization,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    match phase {
        v1::AuthorizationAttemptPhase::AwaitingConsent | v1::AuthorizationAttemptPhase::CallbackClaimed => {
            Ok(Decision::event(v1::AuthorizationCancelled {
                attempt_id: command.attempt_id.clone(),
                resource_parent: command.resource_parent.clone(),
            }))
        }
        v1::AuthorizationAttemptPhase::Exchanging | v1::AuthorizationAttemptPhase::OutcomeUnknown => {
            Err(AuthorizationAttemptCommandError::ExchangeSent)
        }
        _ => Err(AuthorizationAttemptCommandError::LifecycleConflict),
    }
}

fn decide_expire(
    phase: v1::AuthorizationAttemptPhase,
    command: &v1::ExpireAuthorization,
) -> Result<Decision<AttemptTransition>, AuthorizationAttemptCommandError> {
    match phase {
        v1::AuthorizationAttemptPhase::AwaitingConsent | v1::AuthorizationAttemptPhase::CallbackClaimed => {
            Ok(Decision::event(v1::AuthorizationExpired {
                attempt_id: command.attempt_id.clone(),
                resource_parent: command.resource_parent.clone(),
            }))
        }
        v1::AuthorizationAttemptPhase::Exchanging | v1::AuthorizationAttemptPhase::OutcomeUnknown => {
            Err(AuthorizationAttemptCommandError::ExchangeSent)
        }
        _ => Err(AuthorizationAttemptCommandError::LifecycleConflict),
    }
}

pub fn authorization_status(
    attempt: &state_v1::AuthorizationAttempt,
    stream_revision: u64,
    observed_at: buffa_types::google::protobuf::Timestamp,
) -> Option<trogonai_proto::connections::control::v1alpha1::AuthorizationStatus> {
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
        connection: resources_v1::ConnectionResourceName {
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
