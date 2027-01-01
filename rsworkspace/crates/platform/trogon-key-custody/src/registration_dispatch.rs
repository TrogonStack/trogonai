//! Protected administrative binding dispatch.
//!
//! The transport authenticates the caller before it reaches this module. The
//! dispatch then proves the caller is the registration's tenant owner at one
//! exact registration revision, checks live admission, mints and globally
//! claims the service KeyRef, validates the provider binding, authenticates the
//! validation receipt, appends through the protected decider, and only then
//! updates the derived projection.

mod claims;

pub use claims::{KeyRefClaim, KeyRefClaims, KvKeyRefClaims, KvKeyRefClaimsError};

use std::str::FromStr;

use buffa::MessageField;
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_key_management::{
    KeyCapability, KeyOperationError, KeyPurpose, KeyRef, KeyRefError, KeyState, KeyUsage, KeyUseDenialReason, TenantId,
};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::commands::BindExternalKeyCommand;
use crate::event_codec::KeyBackendEvent;
use crate::projection::{
    AdmissionView, AuthoritativeRegistration, AuthoritativeRegistrationReader, KeyCustodyProjection,
    ProjectionApplyError,
};
use crate::repository::{CustodyCommandError, KeyCustodyRepository, LoadError, apply_events};
use crate::state::BoundKey;

use trogon_decider_runtime::{StreamAppend, StreamRead};

/// A tenant identity that the transport authentication boundary has verified.
///
/// Construction belongs to that boundary. Dispatch never accepts a raw tenant
/// string as proof of the caller's identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedTenant {
    tenant: TenantId,
}

impl AuthenticatedTenant {
    pub fn new(tenant: TenantId) -> Self {
        Self { tenant }
    }

    pub fn tenant_id(&self) -> &TenantId {
        &self.tenant
    }
}

/// One logical administrative bind request.
///
/// The caller does not choose the KeyRef. The service derives it from
/// `command_id`, which is stable across every delivery of this request.
#[derive(Clone, Debug, PartialEq)]
pub struct BindExternalKeyRequest {
    pub command_id: CommandId,
    pub key_backend_id: String,
    pub expected_revision: u64,
    pub purpose: KeyPurpose,
    pub locator: pb::ProviderKeyLocator,
    pub required_capabilities: Vec<KeyCapability>,
}

impl BindExternalKeyRequest {
    pub fn new(
        command_id: CommandId,
        key_backend_id: impl Into<String>,
        expected_revision: u64,
        purpose: KeyPurpose,
        locator: pb::ProviderKeyLocator,
        required_capabilities: Vec<KeyCapability>,
    ) -> Result<Self, BindExternalKeyRequestError> {
        let key_backend_id = key_backend_id.into();
        if key_backend_id.is_empty() {
            return Err(BindExternalKeyRequestError::MissingKeyBackendId);
        }
        if expected_revision == 0 {
            return Err(BindExternalKeyRequestError::InvalidExpectedRevision);
        }
        if locator.provider.is_none() {
            return Err(BindExternalKeyRequestError::MissingLocator);
        }
        if required_capabilities.is_empty() {
            return Err(BindExternalKeyRequestError::MissingCapabilities);
        }
        Ok(Self {
            command_id,
            key_backend_id,
            expected_revision,
            purpose,
            locator,
            required_capabilities,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BindExternalKeyRequestError {
    #[error("key_backend_id is required")]
    MissingKeyBackendId,
    #[error("expected_revision must be positive")]
    InvalidExpectedRevision,
    #[error("a provider locator is required")]
    MissingLocator,
    #[error("at least one required capability is needed")]
    MissingCapabilities,
}

/// Mints the service-owned KeyRef for one logical bind command.
pub trait KeyRefMinter: Send + Sync {
    fn mint(&self, command_id: &CommandId) -> Result<KeyRef, KeyRefMintError>;
}

/// Derives a stable, opaque KeyRef from the command identity.
///
/// A retry of the same command therefore gets the same KeyRef, while distinct
/// command ids get distinct references. The fixed namespace keeps these
/// references separate from the event ids the command runtime derives.
#[derive(Clone, Copy, Debug, Default)]
pub struct ServiceKeyRefMinter;

mod constants;

use constants::KEY_REF_NAMESPACE;

impl KeyRefMinter for ServiceKeyRefMinter {
    fn mint(&self, command_id: &CommandId) -> Result<KeyRef, KeyRefMintError> {
        let namespace = CommandId::from_str(KEY_REF_NAMESPACE).map_err(|_| KeyRefMintError::Namespace)?;
        let derived = CommandId::derive(&namespace.as_uuid(), command_id.as_uuid().as_bytes());
        KeyRef::new(derived.to_string()).map_err(KeyRefMintError::Invalid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyRefMintError {
    #[error("the key ref namespace constant is invalid")]
    Namespace,
    #[error("the minted key ref is invalid")]
    Invalid(#[from] KeyRefError),
}

/// Provider validation and trusted receipt resolution for one binding.
///
/// `validate` performs provider I/O and records a trusted immutable receipt.
/// `authenticate` resolves that receipt against the exact request. Neither may
/// be called before live admission has passed.
pub trait BindingValidation: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn validate(
        &self,
        request: &BindingValidationRequest<'_>,
    ) -> impl Future<Output = Result<pb::KeyBindingValidationRef, Self::Error>> + Send;

    fn authenticate(
        &self,
        receipt: &pb::KeyBindingValidationRef,
        request: &BindingValidationRequest<'_>,
    ) -> impl Future<Output = Result<AuthenticatedBindingValidation, Self::Error>> + Send;
}

#[derive(Clone, Copy, Debug)]
pub struct BindingValidationRequest<'a> {
    pub key_ref: &'a KeyRef,
    pub key_backend_id: &'a str,
    pub registration_revision: u64,
    pub tenant: &'a TenantId,
    pub purpose: &'a KeyPurpose,
    pub locator: &'a pb::ProviderKeyLocator,
    pub required_capabilities: &'a [KeyCapability],
}

/// A validation receipt resolved against its trusted record.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthenticatedBindingValidation {
    receipt: pb::KeyBindingValidationRef,
    key_state: KeyState,
    capabilities: Vec<KeyCapability>,
}

impl AuthenticatedBindingValidation {
    pub fn new(receipt: pb::KeyBindingValidationRef, key_state: KeyState, capabilities: Vec<KeyCapability>) -> Self {
        Self {
            receipt,
            key_state,
            capabilities,
        }
    }

    pub fn receipt(&self) -> &pb::KeyBindingValidationRef {
        &self.receipt
    }

    pub fn key_state(&self) -> KeyState {
        self.key_state
    }

    pub fn capabilities(&self) -> &[KeyCapability] {
        &self.capabilities
    }
}

/// The durable custody facts a successful bind committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedBinding {
    pub key_ref: KeyRef,
    pub key_backend_id: String,
    pub stream_position: StreamPosition,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundExternalKey {
    pub key_ref: KeyRef,
    pub key_backend_id: String,
    pub stream_position: StreamPosition,
    pub already_committed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum BindExternalKeyError<ReadError, AppendError, ValidationError, ClaimsError, ProjectionError>
where
    ReadError: std::error::Error + 'static,
    AppendError: std::error::Error + 'static,
    ValidationError: std::error::Error + 'static,
    ClaimsError: std::error::Error + 'static,
    ProjectionError: std::error::Error + 'static,
{
    #[error("registration stream load failed: {0}")]
    RegistrationLoad(#[source] LoadError<ReadError>),
    #[error("registration has not been registered")]
    NotFound,
    #[error("the authenticated caller is not the registration's tenant owner")]
    NotOwner,
    #[error("a platform-owned registration cannot back a tenant binding")]
    PlatformOwned,
    #[error("registration revision mismatch: expected {expected}, actual {actual}")]
    RevisionMismatch { expected: u64, actual: u64 },
    #[error("registration is not active")]
    NotActive,
    #[error("registration is paused")]
    Paused,
    #[error("registration admission failed: {0}")]
    Admission(KeyOperationError),
    #[error("key ref minting failed: {0}")]
    Mint(#[from] KeyRefMintError),
    #[error("the key ref is claimed by a different bind command")]
    KeyRefClaimConflict,
    #[error("key ref claim failed: {0}")]
    Claims(#[source] ClaimsError),
    #[error("projection read failed: {0}")]
    ProjectionRead(#[source] ProjectionError),
    #[error("key ref is already bound")]
    KeyRefAlreadyBound,
    #[error("binding validation failed: {0}")]
    Validation(#[source] ValidationError),
    #[error("the provider key does not support a required capability")]
    UnsupportedCapability,
    #[error("the provider key state does not permit binding")]
    KeyState,
    #[error("bind command is invalid: {0}")]
    Command(#[from] crate::commands::KeyCustodyDecideError),
    #[error("registration append failed: {0}")]
    Append(#[source] Box<CustodyCommandError<ReadError, AppendError>>),
    #[error("registration stream has no position")]
    MissingStreamPosition,
    #[error("binding was appended but the projection kept the original route")]
    ProjectionConflict { committed: CommittedBinding },
    #[error("binding was appended but projection failed: {source}")]
    Projection {
        committed: CommittedBinding,
        #[source]
        source: ProjectionError,
    },
}

pub type BindExternalKeyFailure<ReadError, AppendError, ValidationError, ClaimsError, ProjectionError> =
    BindExternalKeyError<ReadError, AppendError, ValidationError, ClaimsError, ProjectionError>;

pub type BindExternalKeyResult<ReadError, AppendError, ValidationError, ClaimsError, ProjectionError> = Result<
    BoundExternalKey,
    BindExternalKeyError<ReadError, AppendError, ValidationError, ClaimsError, ProjectionError>,
>;

/// Classifies a projection failure so dispatch can distinguish a safe
/// create-only conflict from an infrastructure failure.
pub trait ProjectionFailure {
    fn is_binding_conflict(&self) -> bool;
}

impl ProjectionFailure for crate::projection::InMemoryProjectionError {
    fn is_binding_conflict(&self) -> bool {
        matches!(self, Self::Apply(ProjectionApplyError::BindingConflict))
    }
}

impl ProjectionFailure for crate::projection::KvProjectionError {
    fn is_binding_conflict(&self) -> bool {
        matches!(self, Self::Apply(ProjectionApplyError::BindingConflict))
    }
}

/// Composes the protected registration repository, live admission view, and
/// the service-owned binding ports.
pub struct RegistrationDispatch<S, P, A, M, V, C> {
    repository: KeyCustodyRepository<S>,
    admission: AdmissionView<P, A>,
    minter: M,
    validation: V,
    claims: C,
}

impl<S, P, A, M, V, C> RegistrationDispatch<S, P, A, M, V, C> {
    pub fn new(
        repository: KeyCustodyRepository<S>,
        admission: AdmissionView<P, A>,
        minter: M,
        validation: V,
        claims: C,
    ) -> Self {
        Self {
            repository,
            admission,
            minter,
            validation,
            claims,
        }
    }

    pub fn repository(&self) -> &KeyCustodyRepository<S> {
        &self.repository
    }

    pub fn admission(&self) -> &AdmissionView<P, A> {
        &self.admission
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VerifiedRegistrationOwner {
    tenant: TenantId,
    key_backend_id: String,
    revision: u64,
}

impl<S, P, A, M, V, C> RegistrationDispatch<S, P, A, M, V, C>
where
    S: StreamRead<str> + StreamAppend<str>,
    P: KeyCustodyProjection + Clone,
    A: AuthoritativeRegistrationReader,
    M: KeyRefMinter,
    V: BindingValidation,
    C: KeyRefClaims,
    P::Error: ProjectionFailure,
{
    /// Runs the protected administrative bind workflow.
    ///
    /// The order is: verified owner and exact revision, live admission, minted
    /// and claimed KeyRef, provider validation, authenticated receipt,
    /// discovered key-state/capability gates, append, then projection.
    pub async fn bind_external_key(
        &self,
        caller: &AuthenticatedTenant,
        request: BindExternalKeyRequest,
    ) -> BindExternalKeyResult<
        <S as StreamRead<str>>::Error,
        <S as StreamAppend<str>>::Error,
        V::Error,
        C::Error,
        P::Error,
    > {
        let loaded = self
            .repository
            .load(&request.key_backend_id)
            .await
            .map_err(BindExternalKeyError::RegistrationLoad)?;
        let registration =
            AuthoritativeRegistration::from_state(&loaded.state).ok_or(BindExternalKeyError::NotFound)?;
        let owner = verify_owner(&registration, caller)?;
        if owner.revision != request.expected_revision {
            return Err(BindExternalKeyError::RevisionMismatch {
                expected: request.expected_revision,
                actual: owner.revision,
            });
        }

        // This read is deliberately after the exact-revision check and before
        // any provider probe. A committed pause is observed even when the
        // derived projection is stale.
        self.admission
            .authorize_backend(&request.key_backend_id)
            .await
            .map_err(Self::map_admission)?;

        let key_ref = self.minter.mint(&request.command_id)?;
        let projection = self.admission.projection().clone();

        // A retry after a committed append repairs the projection without a
        // second provider call or a second event.
        if let Some(binding) = loaded.state.binding(key_ref.as_str()) {
            if !binding_matches(binding, &request) {
                return Err(BindExternalKeyError::KeyRefAlreadyBound);
            }
            let claim = KeyRefClaim::from_request(&owner, &request);
            if !self
                .claims
                .claim(&key_ref, &claim)
                .await
                .map_err(BindExternalKeyError::Claims)?
            {
                return Err(BindExternalKeyError::KeyRefClaimConflict);
            }
            let committed = CommittedBinding {
                key_ref: key_ref.clone(),
                key_backend_id: request.key_backend_id.clone(),
                stream_position: loaded.position.ok_or(BindExternalKeyError::MissingStreamPosition)?,
            };
            let event = external_key_bound_event(binding);
            if let Err(source) = projection.apply(&event).await {
                return Err(Self::projection_error(source, committed));
            }
            return Ok(BoundExternalKey {
                key_ref,
                key_backend_id: request.key_backend_id,
                stream_position: committed.stream_position,
                already_committed: true,
            });
        }

        let claim = KeyRefClaim::from_request(&owner, &request);
        if !self
            .claims
            .claim(&key_ref, &claim)
            .await
            .map_err(BindExternalKeyError::Claims)?
        {
            return Err(BindExternalKeyError::KeyRefClaimConflict);
        }

        // The claim is the global uniqueness authority. This check also
        // refuses a reference that predates the claim store before any
        // provider call or append.
        if projection
            .binding(key_ref.as_str())
            .await
            .map_err(BindExternalKeyError::ProjectionRead)?
            .is_some()
        {
            return Err(BindExternalKeyError::KeyRefAlreadyBound);
        }

        let validation_request = BindingValidationRequest {
            key_ref: &key_ref,
            key_backend_id: &request.key_backend_id,
            registration_revision: owner.revision,
            tenant: &owner.tenant,
            purpose: &request.purpose,
            locator: &request.locator,
            required_capabilities: &request.required_capabilities,
        };
        let receipt = self
            .validation
            .validate(&validation_request)
            .await
            .map_err(BindExternalKeyError::Validation)?;
        let authenticated = self
            .validation
            .authenticate(&receipt, &validation_request)
            .await
            .map_err(BindExternalKeyError::Validation)?;

        for required in &request.required_capabilities {
            if !authenticated.capabilities().contains(required) {
                return Err(BindExternalKeyError::UnsupportedCapability);
            }
        }
        if !authenticated.key_state().permits(KeyUsage::Wrap) {
            return Err(BindExternalKeyError::KeyState);
        }

        let command = BindExternalKeyCommand::new(
            request.key_backend_id.clone(),
            key_ref.as_str(),
            request.purpose.as_str(),
            request.locator.clone(),
            request
                .required_capabilities
                .iter()
                .map(|capability| match capability {
                    KeyCapability::EnvelopeWrapping => pb::KeyCapability::EnvelopeWrapping,
                    KeyCapability::JwsSigning => pb::KeyCapability::JwsSigning,
                })
                .collect(),
            authenticated.receipt().clone(),
        )?;
        let stream_position = loaded.position.ok_or(BindExternalKeyError::MissingStreamPosition)?;
        let result = self
            .repository
            .execute_with_command_id(&command, stream_position, request.command_id)
            .await
            .map_err(|error| BindExternalKeyError::Append(Box::new(error)))?;
        let committed = CommittedBinding {
            key_ref: key_ref.clone(),
            key_backend_id: request.key_backend_id.clone(),
            stream_position: result.stream_position,
        };

        // The append is authoritative. A projection failure is reported with
        // the committed position so the caller can repair the derived index,
        // but it never turns the durable append into a failed command.
        if let Err(source) = apply_events(&projection, &result.events).await {
            return Err(Self::projection_error(source, committed));
        }

        Ok(BoundExternalKey {
            key_ref,
            key_backend_id: request.key_backend_id,
            stream_position: result.stream_position,
            already_committed: false,
        })
    }

    #[allow(clippy::type_complexity)]
    fn map_admission(
        error: KeyOperationError,
    ) -> BindExternalKeyFailure<
        <S as StreamRead<str>>::Error,
        <S as StreamAppend<str>>::Error,
        V::Error,
        C::Error,
        P::Error,
    > {
        match error {
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive) => BindExternalKeyError::NotActive,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused) => BindExternalKeyError::Paused,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied) => BindExternalKeyError::NotFound,
            other => BindExternalKeyError::Admission(other),
        }
    }

    #[allow(clippy::type_complexity)]
    fn projection_error(
        source: P::Error,
        committed: CommittedBinding,
    ) -> BindExternalKeyFailure<
        <S as StreamRead<str>>::Error,
        <S as StreamAppend<str>>::Error,
        V::Error,
        C::Error,
        P::Error,
    > {
        if source.is_binding_conflict() {
            BindExternalKeyError::ProjectionConflict { committed }
        } else {
            BindExternalKeyError::Projection { committed, source }
        }
    }
}

fn verify_owner<ReadError, AppendError, ValidationError, ClaimsError, ProjectionError>(
    registration: &AuthoritativeRegistration,
    caller: &AuthenticatedTenant,
) -> Result<
    VerifiedRegistrationOwner,
    BindExternalKeyFailure<ReadError, AppendError, ValidationError, ClaimsError, ProjectionError>,
>
where
    ReadError: std::error::Error + 'static,
    AppendError: std::error::Error + 'static,
    ValidationError: std::error::Error + 'static,
    ClaimsError: std::error::Error + 'static,
    ProjectionError: std::error::Error + 'static,
{
    let tenant = registration
        .tenant
        .as_deref()
        .ok_or(BindExternalKeyError::PlatformOwned)?;
    if tenant != caller.tenant_id().as_str() {
        return Err(BindExternalKeyError::NotOwner);
    }
    Ok(VerifiedRegistrationOwner {
        tenant: caller.tenant_id().clone(),
        key_backend_id: registration.key_backend_id.clone(),
        revision: registration.revision,
    })
}

fn binding_matches(binding: &BoundKey, request: &BindExternalKeyRequest) -> bool {
    let required_capabilities: Vec<pb::KeyCapability> = request
        .required_capabilities
        .iter()
        .map(|capability| match capability {
            KeyCapability::EnvelopeWrapping => pb::KeyCapability::EnvelopeWrapping,
            KeyCapability::JwsSigning => pb::KeyCapability::JwsSigning,
        })
        .collect();
    binding.key_backend_id.value == request.key_backend_id
        && binding.purpose.value == request.purpose.as_str()
        && binding.required_capabilities == required_capabilities
}

fn external_key_bound_event(binding: &BoundKey) -> KeyBackendEvent {
    KeyBackendEvent::from_event(pb::key_backend_event::Event::ExternalKeyBound(Box::new(
        pb::ExternalKeyBound {
            key_backend_id: MessageField::some(binding.key_backend_id.clone()),
            key_ref: MessageField::some(binding.key_ref.clone()),
            purpose: MessageField::some(binding.purpose.clone()),
            required_capabilities: binding.required_capabilities.iter().copied().map(Into::into).collect(),
            validation: MessageField::some(binding.validation.clone()),
        },
    )))
}

#[cfg(test)]
mod tests;
