use std::future::Future;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use trogon_credential_domain::AuditCorrelationId as StoreAuditCorrelationId;
use trogon_secret_store::{SecretMaterial, SecretStoreTokenSetGet, TokenSetLocator, TokenSetRef, TokenSetStoreError};
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AccessExpiry;
use trogonai_secrets_credentials_proto::v1alpha1::CredentialPurpose;

use super::{AdmittedStagedProbe, RegisteredStageCaller, StagedProbeAccessError, StagedProbeStage};
use crate::broker_material::{TokenSetOpenError, TokenSetOpener, TokenSetSealBinding};
use crate::stage_custody::material_adapter::{StageMaterialAdapterError, StageWriteContextSource};
use crate::stage_custody::{StageError, staged_secret_ref_for_attempt};

/// The custody-owned coordinates of one staged token-set envelope.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedProbeContext {
    pub tenant_id: NodeId,
    pub staged_store_ref: TokenSetRef,
    pub store_correlation_id: StoreAuditCorrelationId,
    pub fence: u64,
}

/// Resolves the exact staged store reference and KSM binding inputs for one
/// admitted attempt. The implementation must derive the staged locator from
/// custody state, never from request input.
pub trait StagedProbeContextSource: Send + Sync {
    fn context(
        &self,
        admitted: &AdmittedStagedProbe,
        stage: &StagedProbeStage,
    ) -> impl Future<Output = Result<StagedProbeContext, StagedProbeAccessError>> + Send;
}

/// Adapts the existing stage write-context source to a probe read.
///
/// The source is a custody read parameterized by the registered
/// connections-service caller, not an authorization path for the probe
/// worker. The probe worker's own authority has already admitted the exact
/// attempt before this adapter is called.
#[derive(Clone, Debug)]
pub struct StageWriteContextStagedProbe<W> {
    inner: W,
    caller: RegisteredStageCaller,
}

impl<W> StageWriteContextStagedProbe<W> {
    pub fn new(inner: W, caller: RegisteredStageCaller) -> Self {
        Self { inner, caller }
    }
}

impl<W> StagedProbeContextSource for StageWriteContextStagedProbe<W>
where
    W: StageWriteContextSource,
{
    async fn context(
        &self,
        admitted: &AdmittedStagedProbe,
        _stage: &StagedProbeStage,
    ) -> Result<StagedProbeContext, StagedProbeAccessError> {
        let context = self
            .inner
            .write_context(self.caller.as_stage_caller(), &admitted.attempt_ref)
            .await
            .map_err(map_context_error)?;
        if context.attempt_ref != admitted.attempt_ref || context.store_correlation_id.as_str().is_empty() {
            return Err(StagedProbeAccessError::Integrity);
        }
        Ok(StagedProbeContext {
            tenant_id: context.tenant_id,
            staged_store_ref: context.staged_store_ref,
            store_correlation_id: context.store_correlation_id,
            fence: context.fence,
        })
    }
}

/// The opened staged access token. The refresh token never crosses this port.
#[derive(Clone, Debug)]
pub struct OpenedStagedProbe {
    pub access_token: SecretString,
    pub access_expiry: AccessExpiry,
    pub bundle_generation: u64,
}

/// Reads and opens the exact staged token set for an admitted probe.
pub trait StagedProbeMaterial: Send + Sync {
    fn open(
        &self,
        admitted: &AdmittedStagedProbe,
        stage: &StagedProbeStage,
    ) -> impl Future<Output = Result<OpenedStagedProbe, StagedProbeAccessError>> + Send;
}

/// Reads the staged envelope from the token-set store and opens it through the
/// KSM `TokenSetOpener` port with the staged binding.
pub struct TokenSetStagedProbeMaterial<X, G, O> {
    contexts: X,
    store: G,
    opener: O,
}

impl<X, G, O> TokenSetStagedProbeMaterial<X, G, O> {
    pub fn new(contexts: X, store: G, opener: O) -> Self {
        Self {
            contexts,
            store,
            opener,
        }
    }
}

impl<X, G, O> StagedProbeMaterial for TokenSetStagedProbeMaterial<X, G, O>
where
    X: StagedProbeContextSource,
    G: SecretStoreTokenSetGet,
    O: TokenSetOpener,
{
    async fn open(
        &self,
        admitted: &AdmittedStagedProbe,
        stage: &StagedProbeStage,
    ) -> Result<OpenedStagedProbe, StagedProbeAccessError> {
        let context = self.contexts.context(admitted, stage).await?;
        validate_store_ref(&context, admitted)?;
        let stored = self
            .store
            .get_token_set(&context.staged_store_ref, &context.store_correlation_id)
            .await
            .map_err(map_store_error)?;
        let value = match stored {
            SecretMaterial::Plaintext(value) => value,
            SecretMaterial::Verifier(_) => return Err(StagedProbeAccessError::Denied),
        };
        let sealed = STANDARD
            .decode(value.as_str())
            .map_err(|_| StagedProbeAccessError::Integrity)?;
        if sealed.is_empty() {
            return Err(StagedProbeAccessError::Integrity);
        }
        let attempt_id = admitted
            .attempt_ref
            .attempt_id
            .as_option()
            .ok_or(StagedProbeAccessError::Denied)?;
        let staged_secret_ref = staged_secret_ref_for_attempt(attempt_id);
        if stage.staged_bundle_ref.secret.as_option() != Some(&staged_secret_ref) {
            return Err(StagedProbeAccessError::Integrity);
        }
        let binding = TokenSetSealBinding::new(
            context.tenant_id,
            staged_secret_ref,
            CredentialPurpose::Staged,
            super::STAGED_PROBE_BUNDLE_GENERATION,
        )
        .map_err(|_| StagedProbeAccessError::Integrity)?;
        let opened = self
            .opener
            .open(&sealed, &binding, &admitted.correlation_id)
            .await
            .map_err(map_open_error)?;
        let expected_expiry = stage
            .bundle
            .access_expiry
            .as_option()
            .ok_or(StagedProbeAccessError::Integrity)?;
        if opened.bundle_generation != super::STAGED_PROBE_BUNDLE_GENERATION
            || opened.fence != context.fence
            || &opened.access_expiry != expected_expiry
            || opened.access_token.as_str().is_empty()
        {
            return Err(StagedProbeAccessError::Integrity);
        }
        Ok(OpenedStagedProbe {
            access_token: opened.access_token,
            access_expiry: opened.access_expiry,
            bundle_generation: opened.bundle_generation,
        })
    }
}

fn validate_store_ref(
    context: &StagedProbeContext,
    admitted: &AdmittedStagedProbe,
) -> Result<(), StagedProbeAccessError> {
    let attempt_id = admitted
        .attempt_ref
        .attempt_id
        .as_option()
        .ok_or(StagedProbeAccessError::Denied)?;
    if context.staged_store_ref.version().get() != super::STAGED_PROBE_STORE_VERSION {
        return Err(StagedProbeAccessError::Integrity);
    }
    match context.staged_store_ref.locator() {
        TokenSetLocator::Staged { attempt_id: stored, .. } if stored.as_str() == attempt_id.value => Ok(()),
        _ => Err(StagedProbeAccessError::Denied),
    }
}

fn map_store_error(error: TokenSetStoreError) -> StagedProbeAccessError {
    match error {
        TokenSetStoreError::Missing { .. } | TokenSetStoreError::VersionMissing { .. } => {
            StagedProbeAccessError::Integrity
        }
        TokenSetStoreError::Unreadable { .. } => StagedProbeAccessError::Denied,
        TokenSetStoreError::BackendUnavailable { .. } => StagedProbeAccessError::Unavailable("token-set store"),
    }
}

fn map_open_error(error: TokenSetOpenError) -> StagedProbeAccessError {
    match error {
        TokenSetOpenError::KeyDenied => StagedProbeAccessError::KeyDenied,
        TokenSetOpenError::Unavailable => StagedProbeAccessError::Unavailable("KSM"),
        TokenSetOpenError::Integrity | TokenSetOpenError::Malformed => StagedProbeAccessError::Integrity,
    }
}

fn map_context_error(error: StageMaterialAdapterError) -> StagedProbeAccessError {
    match error {
        StageMaterialAdapterError::Context | StageMaterialAdapterError::ScopeAuthority => {
            StagedProbeAccessError::Denied
        }
        StageMaterialAdapterError::Conflict
        | StageMaterialAdapterError::Unavailable
        | StageMaterialAdapterError::OutcomeUnknown => StagedProbeAccessError::Unavailable("stage context"),
        StageMaterialAdapterError::Integrity | StageMaterialAdapterError::Malformed => {
            StagedProbeAccessError::Integrity
        }
        StageMaterialAdapterError::KeyDenied => StagedProbeAccessError::KeyDenied,
        StageMaterialAdapterError::Metadata(error) => map_stage_error(error),
    }
}

fn map_stage_error(error: StageError) -> StagedProbeAccessError {
    match error {
        StageError::Denied | StageError::NotFound | StageError::Refused(_) | StageError::Invalid(_) => {
            StagedProbeAccessError::Denied
        }
        StageError::Conflict | StageError::Unavailable(_) | StageError::OutcomeUnknown(_) => {
            StagedProbeAccessError::Unavailable("stage metadata")
        }
        StageError::KeyDenied => StagedProbeAccessError::KeyDenied,
        StageError::Integrity => StagedProbeAccessError::Integrity,
        StageError::Throttled => StagedProbeAccessError::Throttled,
    }
}
