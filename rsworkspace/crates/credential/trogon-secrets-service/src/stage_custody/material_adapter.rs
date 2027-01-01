//! Stage-side material composition for the native Connector rollout.
//!
//! The adapter keeps the sealed token envelope and the secret store on the
//! custody side of the staged exchange. `AuthorizationCodeStage` writes the
//! staged envelope before acknowledging the stage metadata, and `StageMaterial`
//! opens that envelope only with the staged binding before re-sealing it to the
//! distinct live binding.

use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_credential_domain::{
    AuditCorrelationId as StoreAuditCorrelationId, CredentialRef, CredentialVersion, RuntimeServiceId,
};
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_secret_store::{
    SecretDestroyReason, SecretMaterial, SecretStoreCasError, SecretStoreCorrelatedStageDestroy,
    SecretStoreCreateTokenSet, SecretStoreTokenSetCompareAndSet, SecretStoreTokenSetGet, TokenSetCreateError,
    TokenSetCreatePolicy, TokenSetLocator, TokenSetRef, TokenSetStoreError,
};
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef, ConnectionId, CredentialResourceParent, GrantedAuthority,
    ProjectResourceParent, ProviderResourceRef, ProviderScope, ScopeEvidence, credential_resource_parent,
};
use trogonai_connections_proto::catalog::v1alpha1::ScopeOmission;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialPurpose, TokenBundle};

use super::StageAuthority;
use super::error::StageError;
use super::ports::{PromotedStageMaterial, StageCaller, StageMaterial, StageMaterialPromotion, StageMethod};
use super::service::{StageCustodyService, StageReceipt, StagedBundleMetadata};
use crate::TenantAccount;
use crate::authorization_code_custody::{
    AuthorizationCodeStage, StageAuthorizationCodeRequest, StageFailure, StagedAuthorizationCode,
};
use crate::broker_material::{
    LiveTokenSetOwnerError, LiveTokenSetOwnerRegistry, LiveTokenSetOwnerReservation, LiveTokenSetOwnerStore,
    OpenedTokenSet, TokenSetOpenError, TokenSetOpener, TokenSetPlaintext, TokenSetSealBinding, TokenSetSealError,
    TokenSetSealer,
};

/// The durable create-only write required by ADR 0095.
///
/// `Staged` requires `cas = 0` with `max_versions = 1`; `Live` requires
/// `cas = 0` with `cas_required = true` and `max_versions = 2`. The
/// implementation must return the exact expected reference on success and
/// must never overwrite an existing value.
pub trait CreateOnlySecretStore: Send + Sync {
    fn create(
        &self,
        expected: &CredentialRef,
        value: SecretString,
        policy: CreateOnlyPolicy,
        correlation_id: &StoreAuditCorrelationId,
    ) -> impl Future<Output = Result<CredentialRef, CreateOnlySecretError>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CreateOnlyPolicy {
    Staged,
    Live,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CreateOnlySecretError {
    #[error("the secret already exists")]
    AlreadyExists,
    #[error("the secret store is unavailable")]
    Unavailable,
    #[error("the secret store did not confirm the create")]
    OutcomeUnknown,
}

/// The trusted context the exchange composition must bind before staging.
///
/// `staged_store_ref` uses the custody owner's token-set path for the exact
/// authorization attempt, at version 1. The stage's public `SecretRef` does
/// not identify that path on its own.
#[derive(Clone, Debug, PartialEq)]
pub struct StageWriteContext {
    pub tenant_id: NodeId,
    pub caller: StageCallerIdentity,
    pub attempt_ref: AuthorizationAttemptRef,
    pub connection_id: ConnectionId,
    pub staged_store_ref: TokenSetRef,
    pub expires_at: Timestamp,
    pub token_type: String,
    pub fence: u64,
    pub audit_correlation_id: AuditCorrelationId,
    pub store_correlation_id: StoreAuditCorrelationId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StageCallerIdentity {
    pub tenant: TenantAccount,
    pub service: RuntimeServiceId,
}

impl StageCallerIdentity {
    fn caller(&self, method: StageMethod) -> Result<StageCaller, StageMaterialAdapterError> {
        let subject = format!(
            "{}.secrets.v1.service.{}.SecretExchangeService.{}",
            self.tenant,
            self.service,
            method.name()
        );
        StageCaller::from_subject(&subject, method).map_err(|_| StageMaterialAdapterError::Context)
    }
}

/// The trusted context needed to promote one protected stage.
#[derive(Clone, Debug, PartialEq)]
pub struct StagePromotionContext {
    pub tenant_id: NodeId,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_secret_ref: SecretRef,
    pub staged_store_ref: TokenSetRef,
    pub staged_bundle_generation: u64,
    pub live_secret_ref: SecretRef,
    pub live_bundle_generation: u64,
    /// The authorization generation carried by the protection receipt. It is
    /// deliberately not used as the token-set bundle generation.
    pub authorization_generation: u64,
    pub live_store_target: LiveStoreTarget,
    pub token_type: String,
    pub issuer: String,
    pub resource: Option<String>,
    pub operation_id: String,
    pub fence: u64,
    pub audit_correlation_id: AuditCorrelationId,
    pub store_correlation_id: StoreAuditCorrelationId,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LiveStoreTarget {
    Create { expected: TokenSetRef },
    CompareAndSet { expected: TokenSetRef },
}

/// The trusted context needed to destroy one staged envelope.
#[derive(Clone, Debug, PartialEq)]
pub struct StageDestroyContext {
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_secret_ref: SecretRef,
    pub staged_store_ref: TokenSetRef,
    pub store_correlation_id: StoreAuditCorrelationId,
}

/// Owner hook for the context missing from `StageMaterialPromotion` and
/// `StageMaterial::destroy`.
pub trait StagePromotionContextSource: Send + Sync {
    fn promotion_context(
        &self,
        request: &StageMaterialPromotion,
    ) -> impl Future<Output = Result<StagePromotionContext, StageMaterialAdapterError>> + Send;

    fn destroy_context(
        &self,
        staged_bundle_ref: &SecretVersionRef,
    ) -> impl Future<Output = Result<StageDestroyContext, StageMaterialAdapterError>> + Send;
}

/// Durable stage metadata operations, implemented by the reviewed stage
/// service rather than a second metadata store.
pub trait StageMetadata: Send + Sync {
    fn stage_token_bundle(
        &self,
        command: trogonai_secrets_credentials_proto::v1alpha1::StageTokenBundle,
    ) -> impl Future<Output = Result<StageReceipt, StageError>> + Send;

    fn staged_metadata(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<Option<StagedBundleMetadata>, StageError>> + Send;
}

impl<S, A, M> StageMetadata for StageCustodyService<S, A, M>
where
    S: StreamRead<str> + StreamAppend<str> + Send + Sync,
    A: StageAuthority,
    M: StageMaterial,
{
    async fn stage_token_bundle(
        &self,
        command: trogonai_secrets_credentials_proto::v1alpha1::StageTokenBundle,
    ) -> Result<StageReceipt, StageError> {
        StageCustodyService::stage_token_bundle(self, command).await
    }

    async fn staged_metadata(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<StagedBundleMetadata>, StageError> {
        self.staged(caller, attempt_ref, None).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StageMaterialAdapterError {
    #[error("the trusted stage material context does not match the request")]
    Context,
    #[error("the staged material already exists with different content")]
    Conflict,
    #[error("the staged material store is unavailable")]
    Unavailable,
    #[error("the staged material write outcome is unknown")]
    OutcomeUnknown,
    #[error("the staged material failed its integrity checks")]
    Integrity,
    #[error("the staged material is malformed")]
    Malformed,
    #[error("the tenant key refused the staged material")]
    KeyDenied,
    #[error("the staged scope authority is not established")]
    ScopeAuthority,
    #[error(transparent)]
    Metadata(#[from] StageError),
}

impl From<StageMaterialAdapterError> for StageError {
    fn from(error: StageMaterialAdapterError) -> Self {
        match error {
            StageMaterialAdapterError::Context | StageMaterialAdapterError::ScopeAuthority => {
                Self::Invalid(error.to_string())
            }
            StageMaterialAdapterError::Conflict => Self::Conflict,
            StageMaterialAdapterError::Unavailable => Self::Unavailable(error.to_string()),
            StageMaterialAdapterError::OutcomeUnknown => Self::OutcomeUnknown(error.to_string()),
            StageMaterialAdapterError::Integrity | StageMaterialAdapterError::Malformed => Self::Integrity,
            StageMaterialAdapterError::KeyDenied => Self::KeyDenied,
            StageMaterialAdapterError::Metadata(error) => error,
        }
    }
}

impl From<TokenSetOpenError> for StageMaterialAdapterError {
    fn from(error: TokenSetOpenError) -> Self {
        match error {
            TokenSetOpenError::KeyDenied => Self::KeyDenied,
            TokenSetOpenError::Unavailable => Self::Unavailable,
            TokenSetOpenError::Integrity | TokenSetOpenError::Malformed => Self::Integrity,
        }
    }
}

impl From<TokenSetSealError> for StageMaterialAdapterError {
    fn from(error: TokenSetSealError) -> Self {
        match error {
            TokenSetSealError::KeyDenied => Self::KeyDenied,
            TokenSetSealError::Unavailable => Self::Unavailable,
            TokenSetSealError::Internal => Self::Integrity,
        }
    }
}

/// `AuthorizationCodeStage` composition for one admitted exchange.
///
/// The context is fixed by the exchange owner, so a caller cannot select a
/// different tenant, attempt, connection, store identity, or purpose.
pub struct AuthorizationCodeStageAdapter<C, G, O, S, L> {
    create: C,
    get: G,
    opener: O,
    sealer: S,
    lifecycle: L,
    context: StageWriteContext,
}

impl<C, G, O, S, L> AuthorizationCodeStageAdapter<C, G, O, S, L> {
    pub fn new(create: C, get: G, opener: O, sealer: S, lifecycle: L, context: StageWriteContext) -> Self {
        Self {
            create,
            get,
            opener,
            sealer,
            lifecycle,
            context,
        }
    }
}

impl<C, G, O, S, L> AuthorizationCodeStage for AuthorizationCodeStageAdapter<C, G, O, S, L>
where
    C: SecretStoreCreateTokenSet,
    G: SecretStoreTokenSetGet,
    O: TokenSetOpener,
    S: TokenSetSealer,
    L: StageMetadata,
{
    type Error = StageMaterialAdapterError;

    async fn stage(&self, request: StageAuthorizationCodeRequest) -> Result<StagedAuthorizationCode, Self::Error> {
        let prepared = PreparedStage::new(&self.context, &request)?;
        self.ensure_staged_material(&prepared).await?;
        let command = self.stage_command(&prepared)?;
        match self.lifecycle.stage_token_bundle(command.clone()).await {
            Ok(receipt) => prepared.acknowledged(receipt),
            Err(error) => match self.reconcile_metadata(&prepared).await? {
                Some(staged) => Ok(staged),
                None => Err(StageMaterialAdapterError::Metadata(error)),
            },
        }
    }

    async fn staged(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<StagedAuthorizationCode>, Self::Error> {
        if attempt_ref != &self.context.attempt_ref {
            return Err(StageMaterialAdapterError::Context);
        }
        let caller = self.context.caller.caller(StageMethod::GetStagedTokenBundle)?;
        self.lifecycle
            .staged_metadata(&caller, attempt_ref)
            .await?
            .map(|metadata| self.metadata_staged(metadata))
            .transpose()
    }

    fn classify(&self, error: &Self::Error) -> StageFailure {
        match error {
            StageMaterialAdapterError::KeyDenied => StageFailure::KeyDenied,
            StageMaterialAdapterError::Conflict => StageFailure::Conflict,
            StageMaterialAdapterError::Unavailable => StageFailure::Unavailable,
            StageMaterialAdapterError::Metadata(StageError::KeyDenied) => StageFailure::KeyDenied,
            StageMaterialAdapterError::Metadata(StageError::Conflict) => StageFailure::Conflict,
            StageMaterialAdapterError::Metadata(StageError::Unavailable(_)) => StageFailure::Unavailable,
            _ => StageFailure::Internal,
        }
    }
}

impl<C, G, O, S, L> AuthorizationCodeStageAdapter<C, G, O, S, L>
where
    C: SecretStoreCreateTokenSet,
    G: SecretStoreTokenSetGet,
    O: TokenSetOpener,
    S: TokenSetSealer,
    L: StageMetadata,
{
    async fn ensure_staged_material(&self, prepared: &PreparedStage) -> Result<(), StageMaterialAdapterError> {
        match self
            .get
            .get_token_set(&self.context.staged_store_ref, &self.context.store_correlation_id)
            .await
        {
            Ok(material) => self.reconcile_staged_material(material, prepared).await,
            Err(TokenSetStoreError::Missing { .. } | TokenSetStoreError::VersionMissing { .. }) => {
                self.create_staged_material(prepared).await
            }
            Err(error) => Err(map_store_error(error)),
        }
    }

    async fn create_staged_material(&self, prepared: &PreparedStage) -> Result<(), StageMaterialAdapterError> {
        let sealed = self
            .sealer
            .seal(
                &prepared.plaintext,
                &prepared.staged_binding,
                &self.context.audit_correlation_id,
            )
            .await?;
        let value = encode_stored(&sealed)?;
        match self
            .create
            .create_token_set(
                self.context.staged_store_ref.locator(),
                value,
                TokenSetCreatePolicy::Staged,
                &self.context.store_correlation_id,
            )
            .await
        {
            Ok(written) => verify_written(&self.context.staged_store_ref, &written),
            Err(TokenSetCreateError::AlreadyExists | TokenSetCreateError::OutcomeUnknown) => {
                let material = self
                    .get
                    .get_token_set(&self.context.staged_store_ref, &self.context.store_correlation_id)
                    .await
                    .map_err(map_store_error)?;
                self.reconcile_staged_material(material, prepared).await
            }
            Err(TokenSetCreateError::Unavailable) => Err(StageMaterialAdapterError::Unavailable),
            Err(TokenSetCreateError::StoragePolicy { .. }) => Err(StageMaterialAdapterError::Integrity),
        }
    }

    async fn reconcile_staged_material(
        &self,
        material: SecretMaterial,
        prepared: &PreparedStage,
    ) -> Result<(), StageMaterialAdapterError> {
        let opened = self.open_staged(material, prepared).await?;
        if opened_matches(&opened, &prepared.plaintext) {
            Ok(())
        } else {
            Err(StageMaterialAdapterError::Conflict)
        }
    }

    async fn open_staged(
        &self,
        material: SecretMaterial,
        prepared: &PreparedStage,
    ) -> Result<OpenedTokenSet, StageMaterialAdapterError> {
        let value = material.as_plaintext().ok_or(StageMaterialAdapterError::Integrity)?;
        let sealed = decode_stored(value)?;
        self.opener
            .open(&sealed, &prepared.staged_binding, &self.context.audit_correlation_id)
            .await
            .map_err(Into::into)
    }

    fn stage_command(
        &self,
        prepared: &PreparedStage,
    ) -> Result<trogonai_secrets_credentials_proto::v1alpha1::StageTokenBundle, StageMaterialAdapterError> {
        let project = attempt_project(&self.context.attempt_ref)?;
        let resource_parent = CredentialResourceParent {
            scope: Some(credential_resource_parent::Scope::Project(Box::new(project.clone()))),
        };
        Ok(trogonai_secrets_credentials_proto::v1alpha1::StageTokenBundle {
            secret_ref: MessageField::some(prepared.staged_secret_ref.clone()),
            attempt_ref: MessageField::some(self.context.attempt_ref.clone()),
            connection_id: MessageField::some(self.context.connection_id.clone()),
            bundle: MessageField::some(prepared.bundle.clone()),
            expires_at: MessageField::some(self.context.expires_at.clone()),
            resource_parent: MessageField::some(resource_parent),
        })
    }

    async fn reconcile_metadata(
        &self,
        prepared: &PreparedStage,
    ) -> Result<Option<StagedAuthorizationCode>, StageMaterialAdapterError> {
        let caller = self.context.caller.caller(StageMethod::GetStagedTokenBundle)?;
        self.lifecycle
            .staged_metadata(&caller, &self.context.attempt_ref)
            .await?
            .map(|metadata| self.metadata_staged_exact(metadata, prepared))
            .transpose()
    }

    fn metadata_staged_exact(
        &self,
        metadata: StagedBundleMetadata,
        prepared: &PreparedStage,
    ) -> Result<StagedAuthorizationCode, StageMaterialAdapterError> {
        let staged = self.metadata_staged(metadata)?;
        if staged.bundle != prepared.bundle {
            return Err(StageMaterialAdapterError::Conflict);
        }
        Ok(staged)
    }

    fn metadata_staged(
        &self,
        metadata: StagedBundleMetadata,
    ) -> Result<StagedAuthorizationCode, StageMaterialAdapterError> {
        let staged_secret_ref = super::staged_secret_ref_for_attempt(
            self.context
                .attempt_ref
                .attempt_id
                .as_option()
                .ok_or(StageMaterialAdapterError::Context)?,
        );
        if metadata.attempt_ref != self.context.attempt_ref
            || metadata.staged_bundle_ref.secret.as_option() != Some(&staged_secret_ref)
            || metadata.staged_bundle_ref.version != STAGED_STORE_VERSION
            || metadata.bundle.secret_version_ref.as_option() != Some(&metadata.staged_bundle_ref)
        {
            return Err(StageMaterialAdapterError::Integrity);
        }
        Ok(StagedAuthorizationCode {
            staged_secret_ref,
            bundle: metadata.bundle,
        })
    }
}

struct PreparedStage {
    staged_secret_ref: SecretRef,
    staged_binding: TokenSetSealBinding,
    plaintext: TokenSetPlaintext,
    bundle: TokenBundle,
}

impl PreparedStage {
    fn new(
        context: &StageWriteContext,
        request: &StageAuthorizationCodeRequest,
    ) -> Result<Self, StageMaterialAdapterError> {
        validate_write_context(context)?;
        if request.attempt_ref != context.attempt_ref {
            return Err(StageMaterialAdapterError::Context);
        }
        let attempt_id = request
            .attempt_ref
            .attempt_id
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        let staged_secret_ref = super::staged_secret_ref_for_attempt(attempt_id);
        if !matches_staged_store_ref(&context.staged_store_ref, &attempt_id.value) {
            return Err(StageMaterialAdapterError::Context);
        }
        let bundle = TokenBundle {
            secret_version_ref: MessageField::some(SecretVersionRef {
                secret: MessageField::some(staged_secret_ref.clone()),
                version: STAGED_STORE_VERSION,
            }),
            refresh_token_expires_at: request
                .tokens
                .refresh_token_expires_at
                .map(timestamp)
                .transpose()?
                .map(MessageField::some)
                .unwrap_or_default(),
            granted_authority: MessageField::some(granted_authority(request)?),
            access_expiry: MessageField::some(request.tokens.access_expiry.clone()),
        };
        let plaintext = TokenSetPlaintext {
            access_token: request.tokens.access_token.clone(),
            refresh_token: request.tokens.refresh_token.clone(),
            token_type: context.token_type.clone(),
            access_expiry: request.tokens.access_expiry.clone(),
            refresh_token_expires_at: request.tokens.refresh_token_expires_at,
            earliest_refresh_at: request.tokens.earliest_refresh_at,
            granted_scope: request.tokens.granted_scope.clone(),
            issuer: request.issuer.clone(),
            resource: request.resource.clone(),
            bundle_generation: STAGED_BUNDLE_GENERATION,
            operation_id: request.operation_id.as_str().to_owned(),
            fence: context.fence,
        };
        let staged_binding = TokenSetSealBinding {
            tenant_id: context.tenant_id.clone(),
            secret_ref: staged_secret_ref.clone(),
            purpose: CredentialPurpose::Staged,
            bundle_generation: STAGED_BUNDLE_GENERATION,
        };
        Ok(Self {
            staged_secret_ref,
            staged_binding,
            plaintext,
            bundle,
        })
    }

    fn acknowledged(&self, receipt: StageReceipt) -> Result<StagedAuthorizationCode, StageMaterialAdapterError> {
        if receipt.staged_bundle_ref.secret.as_option() != Some(&self.staged_secret_ref)
            || receipt.staged_bundle_ref.version != STAGED_STORE_VERSION
            || receipt.stage_stream_revision == 0
        {
            return Err(StageMaterialAdapterError::Integrity);
        }
        Ok(StagedAuthorizationCode {
            staged_secret_ref: self.staged_secret_ref.clone(),
            bundle: self.bundle.clone(),
        })
    }
}

fn validate_write_context(context: &StageWriteContext) -> Result<(), StageMaterialAdapterError> {
    if context.tenant_id.value.is_empty()
        || context.tenant_id.value.contains('.')
        || context.connection_id.value.is_empty()
        || context.token_type.is_empty()
        || context.fence == 0
        || context.audit_correlation_id.value.is_empty()
        || context.store_correlation_id.as_str().is_empty()
        || context.expires_at.seconds <= 0
        || !(0..1_000_000_000).contains(&context.expires_at.nanos)
    {
        return Err(StageMaterialAdapterError::Context);
    }
    let _ = context.caller.caller(StageMethod::GetStagedTokenBundle)?;
    Ok(())
}

fn attempt_project(attempt_ref: &AuthorizationAttemptRef) -> Result<&ProjectResourceParent, StageMaterialAdapterError> {
    attempt_ref
        .resource_parent
        .as_option()
        .ok_or(StageMaterialAdapterError::Context)
}

fn granted_authority(request: &StageAuthorizationCodeRequest) -> Result<GrantedAuthority, StageMaterialAdapterError> {
    let (scopes, evidence) = match &request.tokens.granted_scope {
        Some(scopes) => (scopes, ScopeEvidence::ProviderReported),
        None => match request.scope_omission {
            ScopeOmission::GrantEqualsRequest => (&request.requested_scopes, ScopeEvidence::DocumentedOmission),
            ScopeOmission::Probe | ScopeOmission::Unspecified => {
                return Err(StageMaterialAdapterError::ScopeAuthority);
            }
        },
    };
    Ok(GrantedAuthority {
        scopes: scopes
            .iter()
            .map(|scope| ProviderScope { value: scope.clone() })
            .collect(),
        resource_refs: request
            .resource
            .iter()
            .map(|resource| ProviderResourceRef {
                value: resource.clone(),
            })
            .collect(),
        evidence: evidence.into(),
    })
}

fn timestamp(time: SystemTime) -> Result<Timestamp, StageMaterialAdapterError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| StageMaterialAdapterError::Malformed)?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).map_err(|_| StageMaterialAdapterError::Malformed)?,
        nanos: i32::try_from(duration.subsec_nanos()).map_err(|_| StageMaterialAdapterError::Malformed)?,
        ..Default::default()
    })
}

fn system_time(timestamp: &Timestamp) -> Result<SystemTime, StageMaterialAdapterError> {
    let seconds = u64::try_from(timestamp.seconds).map_err(|_| StageMaterialAdapterError::Malformed)?;
    let nanos = u32::try_from(timestamp.nanos).map_err(|_| StageMaterialAdapterError::Malformed)?;
    if nanos >= 1_000_000_000 {
        return Err(StageMaterialAdapterError::Malformed);
    }
    UNIX_EPOCH
        .checked_add(std::time::Duration::new(seconds, nanos))
        .ok_or(StageMaterialAdapterError::Malformed)
}

fn encode_stored(sealed: &[u8]) -> Result<SecretString, StageMaterialAdapterError> {
    if sealed.is_empty() {
        return Err(StageMaterialAdapterError::Malformed);
    }
    SecretString::new(STANDARD.encode(sealed)).map_err(|_| StageMaterialAdapterError::Malformed)
}

fn decode_stored(value: &SecretString) -> Result<Vec<u8>, StageMaterialAdapterError> {
    let decoded = STANDARD
        .decode(value.as_str())
        .map_err(|_| StageMaterialAdapterError::Malformed)?;
    if decoded.is_empty() {
        return Err(StageMaterialAdapterError::Malformed);
    }
    Ok(decoded)
}

fn verify_written(expected: &TokenSetRef, written: &TokenSetRef) -> Result<(), StageMaterialAdapterError> {
    if expected == written {
        Ok(())
    } else {
        Err(StageMaterialAdapterError::Integrity)
    }
}

fn matches_staged_store_ref(reference: &TokenSetRef, expected_attempt: &str) -> bool {
    reference.version().get() == STAGED_STORE_VERSION
        && matches!(reference.locator(), TokenSetLocator::Staged { attempt_id, .. }
            if attempt_id.as_str() == expected_attempt)
}

fn map_store_error(error: TokenSetStoreError) -> StageMaterialAdapterError {
    match error {
        TokenSetStoreError::Missing { .. } | TokenSetStoreError::VersionMissing { .. } => {
            StageMaterialAdapterError::Conflict
        }
        TokenSetStoreError::Unreadable { .. } => StageMaterialAdapterError::Integrity,
        TokenSetStoreError::BackendUnavailable { .. } => StageMaterialAdapterError::Unavailable,
    }
}

fn opened_matches(opened: &OpenedTokenSet, expected: &TokenSetPlaintext) -> bool {
    opened.access_token.as_str() == expected.access_token.as_str()
        && opened.refresh_token.as_ref().map(SecretString::as_str)
            == expected.refresh_token.as_ref().map(SecretString::as_str)
        && opened.access_expiry == expected.access_expiry
        && opened.refresh_token_expires_at == expected.refresh_token_expires_at
        && opened.granted_scope == expected.granted_scope
        && opened.bundle_generation == expected.bundle_generation
        && opened.operation_id == expected.operation_id
        && opened.fence == expected.fence
}

fn scope_matches(opened: Option<&[String]>, expected: &[String]) -> bool {
    match opened {
        Some(opened) => opened == expected,
        None => expected.is_empty(),
    }
}

#[derive(Clone)]
pub struct StagePromotionAuthority<X, B> {
    context: X,
    owners: LiveTokenSetOwnerRegistry<B>,
}

impl<X, B> StagePromotionAuthority<X, B> {
    pub fn new(context: X, owners: LiveTokenSetOwnerRegistry<B>) -> Self {
        Self { context, owners }
    }
}

/// `StageMaterial` composition for promotion and staged destruction.
#[derive(Clone)]
pub struct StageMaterialAdapter<C, G, W, D, O, S, X, B> {
    create: C,
    get: G,
    compare_and_set: W,
    destroy: D,
    opener: O,
    sealer: S,
    authority: StagePromotionAuthority<X, B>,
}

impl<C, G, W, D, O, S, X, B> StageMaterialAdapter<C, G, W, D, O, S, X, B> {
    pub fn new(
        create: C,
        get: G,
        compare_and_set: W,
        destroy: D,
        opener: O,
        sealer: S,
        authority: StagePromotionAuthority<X, B>,
    ) -> Self {
        Self {
            create,
            get,
            compare_and_set,
            destroy,
            opener,
            sealer,
            authority,
        }
    }
}

impl<C, G, W, D, O, S, X, B> StageMaterial for StageMaterialAdapter<C, G, W, D, O, S, X, B>
where
    C: SecretStoreCreateTokenSet,
    G: SecretStoreTokenSetGet,
    W: SecretStoreTokenSetCompareAndSet,
    D: SecretStoreCorrelatedStageDestroy,
    O: TokenSetOpener,
    S: TokenSetSealer,
    X: StagePromotionContextSource,
    B: LiveTokenSetOwnerStore,
{
    async fn promote(&self, request: StageMaterialPromotion) -> Result<PromotedStageMaterial, StageError> {
        self.promote_inner(request).await.map_err(Into::into)
    }

    async fn destroy(&self, staged_bundle_ref: &SecretVersionRef) -> Result<(), StageError> {
        self.destroy_inner(staged_bundle_ref).await.map_err(Into::into)
    }
}

impl<C, G, W, D, O, S, X, B> StageMaterialAdapter<C, G, W, D, O, S, X, B>
where
    C: SecretStoreCreateTokenSet,
    G: SecretStoreTokenSetGet,
    W: SecretStoreTokenSetCompareAndSet,
    D: SecretStoreCorrelatedStageDestroy,
    O: TokenSetOpener,
    S: TokenSetSealer,
    X: StagePromotionContextSource,
    B: LiveTokenSetOwnerStore,
{
    async fn promote_inner(
        &self,
        request: StageMaterialPromotion,
    ) -> Result<PromotedStageMaterial, StageMaterialAdapterError> {
        let context = self.authority.context.promotion_context(&request).await?;
        let prepared = PreparedPromotion::new(&request, &context)?;
        let staged = self
            .get
            .get_token_set(&context.staged_store_ref, &context.store_correlation_id)
            .await
            .map_err(map_store_error)?;
        let opened = self.open_staged_for_promotion(staged, &prepared).await?;
        let plaintext = prepared.live_plaintext(opened)?;
        let sealed = self
            .sealer
            .seal(&plaintext, &prepared.live_binding, &context.audit_correlation_id)
            .await?;
        let value = encode_stored(&sealed)?;
        self.reserve_live_owner(&context).await?;
        let written = match &context.live_store_target {
            LiveStoreTarget::Create { expected } => match self
                .create
                .create_token_set(
                    expected.locator(),
                    value,
                    TokenSetCreatePolicy::Live,
                    &context.store_correlation_id,
                )
                .await
            {
                Ok(written) => {
                    verify_written(expected, &written)?;
                    written
                }
                Err(TokenSetCreateError::AlreadyExists | TokenSetCreateError::OutcomeUnknown) => {
                    self.reconcile_live(expected, &prepared, &plaintext).await?
                }
                Err(TokenSetCreateError::Unavailable) => return Err(StageMaterialAdapterError::Unavailable),
                Err(TokenSetCreateError::StoragePolicy { .. }) => return Err(StageMaterialAdapterError::Integrity),
            },
            LiveStoreTarget::CompareAndSet { expected } => match self
                .compare_and_set
                .compare_and_set_token_set(expected, value, &context.store_correlation_id)
                .await
            {
                Ok(written) => verify_successor(expected, &written)?,
                Err(SecretStoreCasError::VersionConflict | SecretStoreCasError::NotWritable) => {
                    let successor = successor(expected)?;
                    self.reconcile_live(&successor, &prepared, &plaintext).await?
                }
                Err(SecretStoreCasError::OutcomeUnknown) => {
                    let successor = successor(expected)?;
                    self.reconcile_live(&successor, &prepared, &plaintext).await?
                }
                Err(SecretStoreCasError::StoragePolicy) => {
                    return Err(StageMaterialAdapterError::Integrity);
                }
                Err(SecretStoreCasError::Unavailable) => {
                    return Err(StageMaterialAdapterError::Unavailable);
                }
            },
        };
        Ok(PromotedStageMaterial {
            live_bundle_ref: SecretVersionRef {
                secret: MessageField::some(request.live_secret_ref),
                version: written.version().get(),
            },
        })
    }

    async fn reserve_live_owner(&self, context: &StagePromotionContext) -> Result<(), StageMaterialAdapterError> {
        let destination = match &context.live_store_target {
            LiveStoreTarget::Create { expected } => expected.clone(),
            LiveStoreTarget::CompareAndSet { expected } => successor(expected)?,
        };
        let reservation = LiveTokenSetOwnerReservation::new(
            context.tenant_id.clone(),
            CredentialResourceParent {
                scope: Some(credential_resource_parent::Scope::Project(Box::new(
                    attempt_project(&context.attempt_ref)?.clone(),
                ))),
            },
            context.live_secret_ref.clone(),
            destination,
        )
        .map_err(|_| StageMaterialAdapterError::Context)?;
        self.authority
            .owners
            .reserve(reservation)
            .await
            .map_err(|error| match error {
                LiveTokenSetOwnerError::Conflict => StageMaterialAdapterError::Conflict,
                LiveTokenSetOwnerError::StoreUnavailable => StageMaterialAdapterError::Unavailable,
                _ => StageMaterialAdapterError::Integrity,
            })?;
        Ok(())
    }

    async fn open_staged_for_promotion(
        &self,
        material: SecretMaterial,
        prepared: &PreparedPromotion,
    ) -> Result<OpenedTokenSet, StageMaterialAdapterError> {
        let value = material.as_plaintext().ok_or(StageMaterialAdapterError::Integrity)?;
        let sealed = decode_stored(value)?;
        self.opener
            .open(&sealed, &prepared.staged_binding, &prepared.audit_correlation_id)
            .await
            .map_err(Into::into)
    }

    async fn reconcile_live(
        &self,
        store_ref: &TokenSetRef,
        prepared: &PreparedPromotion,
        expected_plaintext: &TokenSetPlaintext,
    ) -> Result<TokenSetRef, StageMaterialAdapterError> {
        let material = self
            .get
            .get_token_set(store_ref, &prepared.store_correlation_id)
            .await
            .map_err(map_store_error)?;
        let value = material.as_plaintext().ok_or(StageMaterialAdapterError::Integrity)?;
        let sealed = decode_stored(value)?;
        let opened = self
            .opener
            .open(&sealed, &prepared.live_binding, &prepared.audit_correlation_id)
            .await?;
        if opened_matches(&opened, expected_plaintext) {
            Ok(store_ref.clone())
        } else {
            Err(StageMaterialAdapterError::Conflict)
        }
    }

    async fn destroy_inner(&self, staged_bundle_ref: &SecretVersionRef) -> Result<(), StageMaterialAdapterError> {
        let context = self.authority.context.destroy_context(staged_bundle_ref).await?;
        let attempt_id = context
            .attempt_ref
            .attempt_id
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        let staged_secret_ref = super::staged_secret_ref_for_attempt(attempt_id);
        if staged_secret_ref != context.staged_secret_ref
            || staged_bundle_ref.secret.as_option() != Some(&staged_secret_ref)
            || staged_bundle_ref.version != STAGED_STORE_VERSION
            || !matches_staged_store_ref(&context.staged_store_ref, &attempt_id.value)
        {
            return Err(StageMaterialAdapterError::Context);
        }
        let reason = SecretDestroyReason::new(STAGE_DESTROY_REASON).map_err(|_| StageMaterialAdapterError::Context)?;
        match self
            .destroy
            .destroy_staged_token_set(&context.staged_store_ref, &reason, &context.store_correlation_id)
            .await
        {
            Ok(()) | Err(TokenSetStoreError::Missing { .. }) => Ok(()),
            Err(error) => Err(map_store_error(error)),
        }
    }
}

struct PreparedPromotion {
    staged_binding: TokenSetSealBinding,
    live_binding: TokenSetSealBinding,
    token_type: String,
    issuer: String,
    resource: Option<String>,
    operation_id: String,
    fence: u64,
    staged_bundle_generation: u64,
    expected_access_expiry: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AccessExpiry,
    expected_refresh_token_expires_at: Option<SystemTime>,
    expected_scopes: Vec<String>,
    scope_evidence: Option<ScopeEvidence>,
    audit_correlation_id: AuditCorrelationId,
    store_correlation_id: StoreAuditCorrelationId,
}

impl PreparedPromotion {
    fn new(
        request: &StageMaterialPromotion,
        context: &StagePromotionContext,
    ) -> Result<Self, StageMaterialAdapterError> {
        let attempt_id = context
            .attempt_ref
            .attempt_id
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        let staged_secret_ref = super::staged_secret_ref_for_attempt(attempt_id);
        let request_staged_secret = request
            .staged_bundle_ref
            .secret
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        if request_staged_secret != &staged_secret_ref
            || context.staged_secret_ref != staged_secret_ref
            || request.staged_bundle_ref.version != STAGED_STORE_VERSION
            || !matches_staged_store_ref(&context.staged_store_ref, &attempt_id.value)
            || request.live_secret_ref != context.live_secret_ref
            || request.live_secret_ref == staged_secret_ref
            || request.live_bundle_generation == 0
            || context.live_bundle_generation != request.live_bundle_generation
            || context.staged_bundle_generation != STAGED_BUNDLE_GENERATION
            || context.authorization_generation == 0
        {
            return Err(StageMaterialAdapterError::Context);
        }
        if context.tenant_id.value.is_empty()
            || context.tenant_id.value.contains('.')
            || context.token_type.is_empty()
            || context.issuer.is_empty()
            || context.operation_id.is_empty()
            || context.fence == 0
            || context.audit_correlation_id.value.is_empty()
            || context.store_correlation_id.as_str().is_empty()
        {
            return Err(StageMaterialAdapterError::Context);
        }
        let live_store_ref = match (&context.live_store_target, &request.expected_live_version) {
            (LiveStoreTarget::Create { expected }, None) if expected.version().get() == FIRST_STORE_VERSION => expected,
            (LiveStoreTarget::CompareAndSet { expected }, Some(predecessor))
                if predecessor.secret.as_option() == Some(&request.live_secret_ref)
                    && predecessor.version == expected.version().get() =>
            {
                expected
            }
            _ => return Err(StageMaterialAdapterError::Context),
        };
        if !matches!(live_store_ref.locator(), TokenSetLocator::Live { secret_ref, .. }
            if secret_ref.as_str() == request.live_secret_ref.id)
        {
            return Err(StageMaterialAdapterError::Context);
        }
        let staged_binding = TokenSetSealBinding {
            tenant_id: context.tenant_id.clone(),
            secret_ref: staged_secret_ref.clone(),
            purpose: CredentialPurpose::Staged,
            bundle_generation: context.staged_bundle_generation,
        };
        let bundle_version = request
            .bundle
            .secret_version_ref
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        let bundle_expiry = request
            .bundle
            .access_expiry
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        let authority = request
            .bundle
            .granted_authority
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        if bundle_version != &request.staged_bundle_ref {
            return Err(StageMaterialAdapterError::Context);
        }
        let live_binding = TokenSetSealBinding {
            tenant_id: context.tenant_id.clone(),
            secret_ref: request.live_secret_ref.clone(),
            purpose: CredentialPurpose::Live,
            bundle_generation: request.live_bundle_generation,
        };
        Ok(Self {
            staged_binding,
            live_binding,
            token_type: context.token_type.clone(),
            issuer: context.issuer.clone(),
            resource: context.resource.clone(),
            operation_id: context.operation_id.clone(),
            fence: context.fence,
            staged_bundle_generation: context.staged_bundle_generation,
            expected_access_expiry: bundle_expiry.clone(),
            expected_refresh_token_expires_at: request
                .bundle
                .refresh_token_expires_at
                .as_option()
                .map(system_time)
                .transpose()?,
            expected_scopes: authority.scopes.iter().map(|scope| scope.value.clone()).collect(),
            scope_evidence: authority.evidence.as_known(),
            audit_correlation_id: context.audit_correlation_id.clone(),
            store_correlation_id: context.store_correlation_id.clone(),
        })
    }

    fn live_plaintext(&self, opened: OpenedTokenSet) -> Result<TokenSetPlaintext, StageMaterialAdapterError> {
        let granted_scope = match opened.granted_scope {
            None if self.scope_evidence == Some(ScopeEvidence::DocumentedOmission)
                && !self.expected_scopes.is_empty() =>
            {
                Some(self.expected_scopes.clone())
            }
            scope => scope,
        };
        if opened.bundle_generation != self.staged_bundle_generation
            || opened.operation_id != self.operation_id
            || opened.fence != self.fence
            || opened.access_expiry != self.expected_access_expiry
            || opened.refresh_token_expires_at != self.expected_refresh_token_expires_at
            || !scope_matches(granted_scope.as_deref(), &self.expected_scopes)
        {
            return Err(StageMaterialAdapterError::Integrity);
        }
        Ok(TokenSetPlaintext {
            access_token: opened.access_token,
            refresh_token: opened.refresh_token,
            token_type: self.token_type.clone(),
            access_expiry: opened.access_expiry,
            refresh_token_expires_at: opened.refresh_token_expires_at,
            earliest_refresh_at: opened.earliest_refresh_at,
            granted_scope,
            issuer: self.issuer.clone(),
            resource: self.resource.clone(),
            bundle_generation: self.live_binding.bundle_generation,
            operation_id: self.operation_id.clone(),
            fence: self.fence,
        })
    }
}

fn verify_successor(expected: &TokenSetRef, written: &TokenSetRef) -> Result<TokenSetRef, StageMaterialAdapterError> {
    let expected_successor = successor(expected)?;
    if written == &expected_successor {
        Ok(written.clone())
    } else {
        Err(StageMaterialAdapterError::Integrity)
    }
}

fn successor(expected: &TokenSetRef) -> Result<TokenSetRef, StageMaterialAdapterError> {
    let version = expected
        .version()
        .get()
        .checked_add(1)
        .and_then(|version| CredentialVersion::new(version).ok())
        .ok_or(StageMaterialAdapterError::Integrity)?;
    Ok(TokenSetRef::new(expected.locator().clone(), version))
}

pub mod attempt_dispatch;

pub use attempt_dispatch::{
    AttemptStageHistory, AuthorizationCodeStageDispatcher, HistoryStageWriteContextSource, StageCredentialContext,
    StageCredentialContextSource, StageWriteContextSource, StagedStoreAssignment, StagedStoreAssignmentSource,
};

#[cfg(test)]
mod tests;

mod constants;
use constants::FIRST_STORE_VERSION;
use constants::STAGE_DESTROY_REASON;
use constants::STAGED_BUNDLE_GENERATION;
use constants::STAGED_STORE_VERSION;
