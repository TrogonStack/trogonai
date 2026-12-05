//! Tenant default wrapping-key policy for one exact key purpose.
//!
//! A default is policy for future envelopes only. An existing envelope keeps
//! the `KeyRef` stored with it, and every later provider operation resolves and
//! rechecks that exact reference through the live admission view. Setting a
//! default never retargets an existing envelope and never replaces the
//! provider-side recheck (ADR#0030 Decisions 3 and 6).

use std::convert::Infallible;

use async_nats::SubjectError;
use async_nats::jetstream;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::{Message as _, MessageField, MessageName as _};
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType, Evolve,
    WritePrecondition,
};
use trogon_decider_nats::{
    EnsureStreamError, ProtectedHistoryError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectState, ensure_stream, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, CommandId, EventId, ExecutionResult, ReadFrom, ReadStreamRequest, StreamAppend,
    StreamPosition, StreamRead,
};
use trogon_key_management::{
    KeyAdmissionView, KeyOperationError, KeyPurpose, KeyRef, KeyUsage, KeyUseDenialReason, TenantId,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::platform::key_custody::v1alpha1 as pb;

use crate::projection::AuthoritativeRegistrationReader;
use crate::registration_dispatch::AuthenticatedTenant;

/// The event type persisted for every tenant default-key stream event.
pub const DEFAULT_KEY_EVENT_TYPE: &str = pb::DefaultKeyEvent::FULL_NAME;
/// The JetStream stream that records every tenant default-key stream.
pub const KEY_CUSTODY_DEFAULT_KEY_STREAM: &str = "KEY_CUSTODY_DEFAULT_KEY_EVENTS";
/// Subject prefix for tenant default-key streams.
pub const KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX: &str = "trogon.key_custody.default_key";
/// KV bucket required by the default-key decider store for snapshots.
pub const KEY_CUSTODY_DEFAULT_KEY_SNAPSHOT_BUCKET: &str = "key_custody_default_key_snapshots";

const DEFAULT_KEY_STREAM_ID_PREFIX: &str = "default-key:v1:";

/// Builds the one stream identity for an exact tenant and key purpose.
///
/// The tenant length is part of the identity, so no two distinct
/// `(tenant, purpose)` pairs can share a stream even when either value contains
/// separators.
pub fn default_key_stream_id(tenant: &str, purpose: &str) -> String {
    format!("{DEFAULT_KEY_STREAM_ID_PREFIX}{}:{tenant}{purpose}", tenant.len())
}

/// Owned wrapper that lets the crate implement the decider codec traits for the
/// generated protobuf default-key event envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DefaultKeyEvent(pub pb::DefaultKeyEvent);

impl DefaultKeyEvent {
    pub fn from_event(event: pb::default_key_event::Event) -> Self {
        Self(pb::DefaultKeyEvent { event: Some(event) })
    }

    pub fn as_proto(&self) -> &pb::DefaultKeyEvent {
        &self.0
    }

    pub fn into_proto(self) -> pb::DefaultKeyEvent {
        self.0
    }
}

impl From<pb::DefaultKeyEvent> for DefaultKeyEvent {
    fn from(value: pb::DefaultKeyEvent) -> Self {
        Self(value)
    }
}

impl trogon_decider_runtime::EventIdentity for DefaultKeyEvent {}

impl EventType for DefaultKeyEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        if self.0.event.is_none() {
            return Err(EventPayloadError::MissingEvent);
        }
        Ok(DEFAULT_KEY_EVENT_TYPE)
    }
}

impl EventEncode for DefaultKeyEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        if self.0.event.is_none() {
            return Err(EventPayloadError::MissingEvent);
        }
        Ok(self.0.encode_to_vec())
    }
}

impl EventDecode for DefaultKeyEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if event.event_type != DEFAULT_KEY_EVENT_TYPE {
            return Err(EventPayloadError::unknown_event_type(event.event_type));
        }
        let decoded = pb::DefaultKeyEvent::decode_from_slice(event.payload).map_err(EventPayloadError::Decode)?;
        if decoded.event.is_none() {
            return Err(EventPayloadError::MissingEvent);
        }
        Ok(EventDecodeOutcome::Decoded(Self(decoded)))
    }
}

/// The latest default selected for one exact tenant and purpose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultKey {
    pub tenant: String,
    pub purpose: String,
    pub key_ref: String,
}

/// Replay state for one tenant default-key stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultKeyState {
    current: Option<DefaultKey>,
}

impl DefaultKeyState {
    pub fn current(&self) -> Option<&DefaultKey> {
        self.current.as_ref()
    }

    /// Resolves the default for a new envelope.
    ///
    /// This is deliberately not an indirection for existing envelopes: a
    /// caller must persist the returned `KeyRef` with the envelope it writes
    /// and keep using that stored reference later.
    pub fn resolve_for_new_envelope(&self) -> Option<&DefaultKey> {
        self.current.as_ref()
    }

    pub fn tenant(&self) -> Option<&str> {
        self.current.as_ref().map(|current| current.tenant.as_str())
    }

    pub fn purpose(&self) -> Option<&str> {
        self.current.as_ref().map(|current| current.purpose.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DefaultKeyEvolveError {
    #[error("event is missing its concrete case")]
    MissingEvent,
    #[error("event is missing required field {0}")]
    MissingField(&'static str),
    #[error("event tenant and purpose do not match the default-key stream")]
    IdentityMismatch,
}

impl Evolve<DefaultKeyEvent> for DefaultKeyState {
    type Error = DefaultKeyEvolveError;

    fn evolve(mut self, event: &DefaultKeyEvent) -> Result<Self, Self::Error> {
        let pb::default_key_event::Event::DefaultKeySet(inner) =
            event.0.event.as_ref().ok_or(DefaultKeyEvolveError::MissingEvent)?;
        let tenant = inner
            .tenant
            .as_option()
            .map(|tenant| tenant.value.clone())
            .filter(|tenant| !tenant.is_empty())
            .ok_or(DefaultKeyEvolveError::MissingField("tenant"))?;
        let purpose = inner
            .purpose
            .as_option()
            .map(|purpose| purpose.value.clone())
            .filter(|purpose| !purpose.is_empty())
            .ok_or(DefaultKeyEvolveError::MissingField("purpose"))?;
        let key_ref = inner
            .key_ref
            .as_option()
            .map(|key_ref| key_ref.value.clone())
            .filter(|key_ref| !key_ref.is_empty())
            .ok_or(DefaultKeyEvolveError::MissingField("key_ref"))?;

        if let Some(current) = &self.current
            && (current.tenant != tenant || current.purpose != purpose)
        {
            return Err(DefaultKeyEvolveError::IdentityMismatch);
        }
        self.current = Some(DefaultKey {
            tenant,
            purpose,
            key_ref,
        });
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SetDefaultKeyDecideError {
    #[error("command is invalid: {0}")]
    Invalid(&'static str),
    #[error("default-key stream identity does not match the command")]
    StreamIdentityMismatch,
    #[error("a default key has already been selected")]
    AlreadyInitialized,
}

/// Selects an already bound KeyRef as the tenant's default for new envelopes of
/// one purpose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetDefaultKeyCommand {
    tenant: String,
    purpose: String,
    key_ref: String,
    stream_id: String,
    initial_only: bool,
}

impl SetDefaultKeyCommand {
    pub fn new(
        tenant: impl Into<String>,
        purpose: impl Into<String>,
        key_ref: impl Into<String>,
    ) -> Result<Self, SetDefaultKeyDecideError> {
        let tenant = tenant.into();
        let purpose = purpose.into();
        let key_ref = key_ref.into();
        if tenant.is_empty() {
            return Err(SetDefaultKeyDecideError::Invalid("tenant"));
        }
        if purpose.is_empty() {
            return Err(SetDefaultKeyDecideError::Invalid("purpose"));
        }
        if key_ref.is_empty() {
            return Err(SetDefaultKeyDecideError::Invalid("key_ref"));
        }
        let stream_id = default_key_stream_id(&tenant, &purpose);
        Ok(Self {
            tenant,
            purpose,
            key_ref,
            stream_id,
            initial_only: false,
        })
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn purpose(&self) -> &str {
        &self.purpose
    }

    pub fn key_ref(&self) -> &str {
        &self.key_ref
    }
}

impl Decider for SetDefaultKeyCommand {
    type StreamId = str;
    type State = DefaultKeyState;
    type Event = DefaultKeyEvent;
    type DecideError = SetDefaultKeyDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.initial_only && state.current().is_some() {
            return Err(SetDefaultKeyDecideError::AlreadyInitialized);
        }
        if let Some(current) = state.current()
            && (current.tenant != command.tenant || current.purpose != command.purpose)
        {
            return Err(SetDefaultKeyDecideError::StreamIdentityMismatch);
        }
        let default_key_set = pb::DefaultKeySet {
            tenant: MessageField::some(NodeId {
                value: command.tenant.clone(),
            }),
            purpose: MessageField::some(pb::KeyPurpose {
                value: command.purpose.clone(),
            }),
            key_ref: MessageField::some(pb::KeyRef {
                value: command.key_ref.clone(),
            }),
        };
        Ok(Decision::event(DefaultKeyEvent::from_event(
            pb::default_key_event::Event::DefaultKeySet(Box::new(default_key_set)),
        )))
    }
}

pub fn set_default_key_from_proto(
    command: &pb::SetDefaultKey,
) -> Result<SetDefaultKeyCommand, SetDefaultKeyDecideError> {
    let tenant = command
        .tenant
        .as_option()
        .map(|tenant| tenant.value.clone())
        .ok_or(SetDefaultKeyDecideError::Invalid("tenant"))?;
    let purpose = command
        .purpose
        .as_option()
        .map(|purpose| purpose.value.clone())
        .ok_or(SetDefaultKeyDecideError::Invalid("purpose"))?;
    let key_ref = command
        .key_ref
        .as_option()
        .map(|key_ref| key_ref.value.clone())
        .ok_or(SetDefaultKeyDecideError::Invalid("key_ref"))?;
    SetDefaultKeyCommand::new(tenant, purpose, key_ref)
}

/// Command execution error for the tenant default-key stream.
pub type DefaultKeyCommandError<ReadError, AppendError> = CommandError<
    SetDefaultKeyDecideError,
    DefaultKeyEvolveError,
    Infallible,
    ReadError,
    AppendError,
    EventPayloadError<buffa::DecodeError>,
    EventPayloadError<buffa::DecodeError>,
    EventPayloadError<buffa::DecodeError>,
>;

/// Successful default-key command execution result.
pub type DefaultKeyExecution = ExecutionResult<DefaultKeyState, DefaultKeyEvent>;

#[derive(Clone, Debug, PartialEq)]
pub struct LoadedDefaultKey {
    pub state: DefaultKeyState,
    pub position: Option<StreamPosition>,
}

struct DefaultKeyReceipt {
    key_ref: String,
    previous: Option<StreamPosition>,
    position: StreamPosition,
}

#[derive(Debug, thiserror::Error)]
pub enum DefaultKeyLoadError<ReadError: std::error::Error + 'static> {
    #[error("default-key stream read failed: {0}")]
    Read(#[source] ReadError),
    #[error("default-key event decode failed: {0}")]
    Decode(#[from] EventPayloadError<buffa::DecodeError>),
    #[error("default-key event replay failed: {0}")]
    Evolve(#[from] DefaultKeyEvolveError),
}

/// Repository over one tenant default-key stream per exact tenant and purpose.
#[derive(Clone, Debug)]
pub struct DefaultKeyRepository<S> {
    store: S,
}

impl<S> DefaultKeyRepository<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &S {
        &self.store
    }
}

impl<S> DefaultKeyRepository<S>
where
    S: StreamRead<str>,
{
    /// Replays the default-key stream for one exact tenant and purpose.
    pub async fn load(
        &self,
        tenant: &str,
        purpose: &str,
    ) -> Result<LoadedDefaultKey, DefaultKeyLoadError<<S as StreamRead<str>>::Error>> {
        self.load_stream(&default_key_stream_id(tenant, purpose)).await
    }

    /// Replays one default-key stream by its already-scoped identity.
    pub async fn load_stream(
        &self,
        stream_id: &str,
    ) -> Result<LoadedDefaultKey, DefaultKeyLoadError<<S as StreamRead<str>>::Error>> {
        self.replay(stream_id, None).await.map(|(state, _)| state)
    }

    async fn replay(
        &self,
        stream_id: &str,
        lookup: Option<EventId>,
    ) -> Result<(LoadedDefaultKey, Option<DefaultKeyReceipt>), DefaultKeyLoadError<<S as StreamRead<str>>::Error>> {
        let response = self
            .store
            .read_stream(ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(DefaultKeyLoadError::Read)?;
        let mut state = DefaultKeyState::default();
        let mut previous = None;
        let mut receipt = None;
        for stored in &response.events {
            if let Some(event) = stored.decode::<DefaultKeyEvent>()?.into_decoded() {
                state = state.evolve(&event)?;
                let current = state.current().ok_or(DefaultKeyEvolveError::MissingEvent)?;
                if default_key_stream_id(&current.tenant, &current.purpose) != stream_id {
                    return Err(DefaultKeyEvolveError::IdentityMismatch.into());
                }
                if lookup.as_ref() == Some(&stored.event.id) {
                    receipt = Some(DefaultKeyReceipt {
                        key_ref: current.key_ref.clone(),
                        previous,
                        position: stored.stream_position,
                    });
                }
                previous = Some(stored.stream_position);
            }
        }
        Ok((
            LoadedDefaultKey {
                state,
                position: response.current_position,
            },
            receipt,
        ))
    }

    /// Resolves the latest default for future envelopes of this purpose.
    pub async fn latest_default(
        &self,
        tenant: &str,
        purpose: &str,
    ) -> Result<Option<DefaultKey>, DefaultKeyLoadError<<S as StreamRead<str>>::Error>> {
        Ok(self.load(tenant, purpose).await?.state.current().cloned())
    }
}

impl<S> DefaultKeyRepository<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    /// Creates the default-key stream. A retry uses the same command id at the
    /// dispatch layer; this method supplies no expected revision.
    pub async fn set_default_key(
        &self,
        command: &SetDefaultKeyCommand,
    ) -> Result<
        DefaultKeyExecution,
        DefaultKeyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>,
    > {
        self.set_default_key_with_command_id(command, None).await
    }

    /// Creates the default-key stream with a stable command id.
    pub async fn set_default_key_with_command_id(
        &self,
        command: &SetDefaultKeyCommand,
        command_id: impl Into<Option<CommandId>>,
    ) -> Result<
        DefaultKeyExecution,
        DefaultKeyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>,
    > {
        let command = SetDefaultKeyCommand {
            initial_only: true,
            ..command.clone()
        };
        CommandExecution::new(&self.store, &command)
            .with_command_id(command_id)
            .execute()
            .await
    }

    /// Executes a default-key change against the caller's observed revision.
    pub async fn execute(
        &self,
        command: &SetDefaultKeyCommand,
        expected_revision: StreamPosition,
    ) -> Result<
        DefaultKeyExecution,
        DefaultKeyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>,
    > {
        self.execute_with_command_id(command, expected_revision, None).await
    }

    /// Executes a default-key change with a stable command id for retries.
    pub async fn execute_with_command_id(
        &self,
        command: &SetDefaultKeyCommand,
        expected_revision: StreamPosition,
        command_id: impl Into<Option<CommandId>>,
    ) -> Result<
        DefaultKeyExecution,
        DefaultKeyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>,
    > {
        CommandExecution::new(&self.store, command)
            .with_expected_revision(expected_revision)
            .with_command_id(command_id)
            .execute()
            .await
    }
}

#[derive(Clone, Debug)]
pub struct DefaultKeySubjectResolver {
    scope: SubjectScope,
}

impl DefaultKeySubjectResolver {
    pub fn new(prefix: impl AsRef<str>) -> Result<Self, trogon_decider_nats::SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(prefix)?,
        })
    }

    pub fn scope(&self) -> &SubjectScope {
        &self.scope
    }

    /// Resolves one exact tenant and purpose to its event subject.
    pub fn subject_for(&self, tenant: &str, purpose: &str) -> Result<StreamSubject, DefaultKeySubjectError> {
        self.subject_for_stream_id(&default_key_stream_id(tenant, purpose))
    }

    /// Resolves one already-scoped stream identity to its event subject. The
    /// identity is encoded as one base64url token so it cannot widen the
    /// subject subtree.
    pub fn subject_for_stream_id(&self, stream_id: &str) -> Result<StreamSubject, DefaultKeySubjectError> {
        if stream_id.is_empty() {
            return Err(DefaultKeySubjectError::EmptyStreamId);
        }
        let token = URL_SAFE_NO_PAD.encode(stream_id.as_bytes());
        Ok(StreamSubject::new(format!("{}{}", self.scope.as_prefix(), token))?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DefaultKeySubjectError {
    #[error("default-key stream id is empty")]
    EmptyStreamId,
    #[error(transparent)]
    Subject(#[from] SubjectError),
    #[error(transparent)]
    Stream(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for DefaultKeySubjectResolver {
    type Error = DefaultKeySubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject_for_stream_id(stream_id)?;
        let current_position = subject_current_position(events_stream, &subject)
            .await
            .map_err(DefaultKeySubjectError::Stream)?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EnsureDefaultKeyStreamError {
    #[error(transparent)]
    Ensure(#[from] EnsureStreamError),
    #[error("default-key stream does not preserve its event history")]
    History(#[from] ProtectedHistoryError),
}

/// Creates or opens the default-key stream with deletion and purge disabled.
pub async fn ensure_default_key_stream(
    js: &jetstream::Context,
) -> Result<jetstream::stream::Stream, EnsureDefaultKeyStreamError> {
    let stream = ensure_stream(
        js,
        jetstream::stream::Config {
            name: KEY_CUSTODY_DEFAULT_KEY_STREAM.to_string(),
            subjects: vec![format!("{KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX}.>")],
            retention: jetstream::stream::RetentionPolicy::Limits,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        },
    )
    .await?;
    require_protected_history(&stream.cached_info().config)?;
    Ok(stream)
}

/// An authenticated tenant administrator.
///
/// Construction belongs to the transport boundary, after it has authenticated
/// the caller and authorized tenant administration. Dispatch only checks that
/// the administrator's tenant is the tenant named by the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedTenantAdmin {
    tenant: TenantId,
}

impl AuthenticatedTenantAdmin {
    pub fn new(tenant: TenantId) -> Self {
        Self { tenant }
    }

    pub fn tenant_id(&self) -> &TenantId {
        &self.tenant
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TenantAdminResolutionError<E: std::error::Error + 'static> {
    #[error("the authoritative registration could not be read: {0}")]
    Authoritative(#[source] E),
    #[error("the registration is not committed")]
    NotCommitted,
    #[error("the authoritative registration identity does not match")]
    Conflict,
    #[error("the registration is platform owned")]
    PlatformOwned,
    #[error("the authenticated caller is not an admin of tenant '{0}'")]
    NotTenantAdmin(String),
}

/// Resolves tenant administration from the authoritative registration owner.
///
/// The caller's transport-authenticated tenant must be the tenant that owns
/// the registration. This is the only tenant-admin fact the custody service
/// can prove locally; transport must still authenticate the caller and any
/// broader administrative policy before it reaches this check.
pub async fn resolve_tenant_admin<A>(
    authoritative: &A,
    caller: &AuthenticatedTenant,
    key_backend_id: &str,
) -> Result<AuthenticatedTenantAdmin, TenantAdminResolutionError<A::Error>>
where
    A: AuthoritativeRegistrationReader,
{
    let registration = authoritative
        .registration(key_backend_id)
        .await
        .map_err(TenantAdminResolutionError::Authoritative)?
        .ok_or(TenantAdminResolutionError::NotCommitted)?;
    if registration.key_backend_id != key_backend_id {
        return Err(TenantAdminResolutionError::Conflict);
    }
    let tenant = registration
        .tenant
        .as_deref()
        .ok_or(TenantAdminResolutionError::PlatformOwned)?;
    if tenant != caller.tenant_id().as_str() {
        return Err(TenantAdminResolutionError::NotTenantAdmin(
            caller.tenant_id().as_str().to_string(),
        ));
    }
    Ok(AuthenticatedTenantAdmin::new(caller.tenant_id().clone()))
}

/// One logical set-default request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetDefaultKeyRequest {
    pub command_id: CommandId,
    pub tenant: TenantId,
    pub purpose: KeyPurpose,
    pub key_ref: KeyRef,
    /// The revision the caller observed. `None` is valid only for the first
    /// default on a tenant and purpose.
    pub expected_revision: Option<StreamPosition>,
}

impl SetDefaultKeyRequest {
    pub fn new(
        command_id: CommandId,
        tenant: TenantId,
        purpose: KeyPurpose,
        key_ref: KeyRef,
        expected_revision: Option<StreamPosition>,
    ) -> Self {
        Self {
            command_id,
            tenant,
            purpose,
            key_ref,
            expected_revision,
        }
    }
}

/// The durable default a successful command selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedDefaultKey {
    pub tenant: TenantId,
    pub purpose: KeyPurpose,
    pub key_ref: KeyRef,
    pub stream_position: StreamPosition,
    pub already_committed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SetDefaultKeyError<ReadError, AppendError>
where
    ReadError: std::error::Error + 'static,
    AppendError: std::error::Error + 'static,
{
    #[error("the authenticated caller is not an admin of tenant '{0}'")]
    NotTenantAdmin(String),
    #[error("default-key stream load failed: {0}")]
    Load(#[source] DefaultKeyLoadError<ReadError>),
    #[error("an expected revision is required once a default key exists")]
    ExpectedRevisionRequired,
    #[error("default-key revision mismatch: expected {expected:?}, actual {actual:?}")]
    RevisionMismatch {
        expected: StreamPosition,
        actual: Option<StreamPosition>,
    },
    #[error("the committed default-key event could not be read back")]
    CommittedEventUnobserved,
    #[error("the default-key command ID belongs to a different intent")]
    IdempotencyConflict,
    #[error("key reference admission failed: {0}")]
    Admission(KeyOperationError),
    #[error("the admitted binding is for a different key reference")]
    KeyRefMismatch,
    #[error("the key reference is not bound to this tenant and purpose")]
    BindingMismatch,
    #[error("the key backend is not active")]
    BackendNotActive,
    #[error("the key backend is paused")]
    BackendPaused,
    #[error("the key is not eligible for wrapping")]
    NotWrapEligible,
    #[error("the key does not support envelope wrapping")]
    UnsupportedCapability,
    #[error("the key reference is not bound")]
    KeyRefNotFound,
    #[error("default-key command is invalid: {0}")]
    Command(#[from] SetDefaultKeyDecideError),
    #[error("default-key append failed: {0}")]
    Append(#[source] DefaultKeyCommandError<ReadError, AppendError>),
}

type SetDefaultKeyResult<S> =
    Result<CommittedDefaultKey, SetDefaultKeyError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>>;

/// Composes the protected default-key repository with the live admission view.
pub struct DefaultKeyDispatch<S, A> {
    repository: DefaultKeyRepository<S>,
    admission: A,
}

impl<S, A> DefaultKeyDispatch<S, A> {
    pub fn new(repository: DefaultKeyRepository<S>, admission: A) -> Self {
        Self { repository, admission }
    }

    pub fn repository(&self) -> &DefaultKeyRepository<S> {
        &self.repository
    }

    pub fn admission(&self) -> &A {
        &self.admission
    }
}

impl<S, A> DefaultKeyDispatch<S, A>
where
    S: StreamRead<str> + StreamAppend<str>,
    A: KeyAdmissionView,
{
    /// Runs the protected set-default workflow.
    ///
    /// The order is: authenticated tenant admin, exact tenant and purpose
    /// stream, expected revision, exact existing live wrap-eligible KeyRef,
    /// then the decider append. The provider is not called here. A later wrap
    /// still resolves and rechecks the selected KeyRef before any provider
    /// call, so this admission check never weakens that recheck.
    pub async fn set_default_key(
        &self,
        caller: &AuthenticatedTenantAdmin,
        request: SetDefaultKeyRequest,
    ) -> SetDefaultKeyResult<S> {
        if caller.tenant_id() != &request.tenant {
            return Err(SetDefaultKeyError::NotTenantAdmin(request.tenant.as_str().to_string()));
        }

        let stream_id = default_key_stream_id(request.tenant.as_str(), request.purpose.as_str());
        let event_id = request.command_id.event_id(0);
        let (loaded, receipt) = self
            .repository
            .replay(&stream_id, Some(event_id))
            .await
            .map_err(SetDefaultKeyError::Load)?;

        if let Some(receipt) = receipt {
            return Self::confirm_receipt(request, receipt, true);
        }

        let expected_revision = match (request.expected_revision, loaded.position) {
            (Some(expected), Some(actual)) if expected != actual => {
                return Err(SetDefaultKeyError::RevisionMismatch {
                    expected,
                    actual: Some(actual),
                });
            }
            (Some(expected), None) => {
                return Err(SetDefaultKeyError::RevisionMismatch { expected, actual: None });
            }
            (None, Some(_)) => return Err(SetDefaultKeyError::ExpectedRevisionRequired),
            (Some(expected), Some(_)) => Some(expected),
            (None, None) => None,
        };

        let binding = self
            .admission
            .binding(&request.key_ref)
            .await
            .map_err(map_admission::<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>)?;
        if binding.key_ref() != &request.key_ref {
            return Err(SetDefaultKeyError::KeyRefMismatch);
        }
        binding
            .authorize(&request.tenant, &request.purpose, KeyUsage::Wrap)
            .map_err(map_admission::<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>)?;

        let command = SetDefaultKeyCommand::new(
            request.tenant.as_str(),
            request.purpose.as_str(),
            request.key_ref.as_str(),
        )?;
        match expected_revision {
            Some(expected_revision) => {
                self.repository
                    .execute_with_command_id(&command, expected_revision, request.command_id)
                    .await
            }
            None => {
                self.repository
                    .set_default_key_with_command_id(&command, request.command_id)
                    .await
            }
        }
        .map_err(SetDefaultKeyError::Append)?;

        let (_, receipt) = self
            .repository
            .replay(&stream_id, Some(event_id))
            .await
            .map_err(SetDefaultKeyError::Load)?;
        let receipt = receipt.ok_or(SetDefaultKeyError::CommittedEventUnobserved)?;
        Self::confirm_receipt(request, receipt, false)
    }

    fn confirm_receipt(
        request: SetDefaultKeyRequest,
        receipt: DefaultKeyReceipt,
        already_committed: bool,
    ) -> SetDefaultKeyResult<S> {
        if receipt.key_ref != request.key_ref.as_str() || receipt.previous != request.expected_revision {
            return Err(SetDefaultKeyError::IdempotencyConflict);
        }
        Ok(CommittedDefaultKey {
            tenant: request.tenant,
            purpose: request.purpose,
            key_ref: request.key_ref,
            stream_position: receipt.position,
            already_committed,
        })
    }
}

fn map_admission<ReadError, AppendError>(error: KeyOperationError) -> SetDefaultKeyError<ReadError, AppendError>
where
    ReadError: std::error::Error + 'static,
    AppendError: std::error::Error + 'static,
{
    match error {
        KeyOperationError::BindingMismatch => SetDefaultKeyError::BindingMismatch,
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied) => SetDefaultKeyError::KeyRefNotFound,
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive) => SetDefaultKeyError::BackendNotActive,
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused) => SetDefaultKeyError::BackendPaused,
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState) => SetDefaultKeyError::NotWrapEligible,
        KeyOperationError::UnsupportedCapability => SetDefaultKeyError::UnsupportedCapability,
        other => SetDefaultKeyError::Admission(other),
    }
}

#[cfg(test)]
mod tests;
