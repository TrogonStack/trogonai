//! Per-attempt `AuthorizationCodeStage` composition.
//!
//! The exchange service is long-lived, but `AuthorizationCodeStageAdapter`
//! deliberately binds one exact `StageWriteContext`. This module resolves that
//! context for every call from real authorization-attempt history plus the
//! custody owner's store assignment and credential context, then delegates the
//! write or metadata-only recovery read to the existing adapter.

use std::future::Future;
use std::sync::Arc;

use trogon_credential_domain::{AuditCorrelationId as StoreAuditCorrelationId, CredentialOwnerId, CredentialVersion};
use trogon_secret_store::{
    SecretMaterial, SecretStoreCreateTokenSet, SecretStoreTokenSetGet, TokenSetCreateError, TokenSetCreatePolicy,
    TokenSetId, TokenSetLocator, TokenSetRef, TokenSetStoreError,
};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef,
};
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;

use super::super::error::StageError;
use super::super::ports::{StageCaller, StageMethod};
use super::{
    AuthorizationCodeStageAdapter, StageCallerIdentity, StageMaterialAdapterError, StageMetadata, StageWriteContext,
};
use crate::TenantAccount;
use crate::authorization_code_custody::{
    AuthorizationAttemptSource, AuthorizationCodeStage, StageAuthorizationCodeRequest, StageFailure,
    StagedAuthorizationCode,
};
use crate::broker_material::{
    OpenedTokenSet, TokenSetOpenError, TokenSetOpener, TokenSetPlaintext, TokenSetSealBinding, TokenSetSealError,
    TokenSetSealer,
};

/// Resolves the exact trusted write context for one attempt.
pub trait StageWriteContextSource: Send + Sync {
    fn write_context(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<StageWriteContext, StageMaterialAdapterError>> + Send;
}

/// The authoritative attempt facts needed to build one stage context.
pub trait AttemptStageHistory: Send + Sync {
    fn attempt(
        &self,
        tenant: &TenantAccount,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<Option<AuthorizationAttempt>, StageMaterialAdapterError>> + Send;
}

impl<A> AttemptStageHistory for A
where
    A: AuthorizationAttemptSource,
{
    async fn attempt(
        &self,
        tenant: &TenantAccount,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<AuthorizationAttempt>, StageMaterialAdapterError> {
        self.load(tenant, attempt_ref)
            .await
            .map_err(|_| StageMaterialAdapterError::Unavailable)
    }
}

/// The custody-owned assignment of one attempt's staged store owner.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedStoreAssignment {
    pub caller: StageCallerIdentity,
    pub attempt_ref: AuthorizationAttemptRef,
    pub owner_id: CredentialOwnerId,
}

/// Owner hook for the durable custody owner of a staged token-set envelope.
///
/// The dispatcher derives the locator from this owner and the exact attempt id;
/// it never accepts a caller-selected locator or derives one from request data.
pub trait StagedStoreAssignmentSource: Send + Sync {
    fn assignment(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<StagedStoreAssignment, StageMaterialAdapterError>> + Send;
}

/// The credential-custody fields missing from authorization-attempt history.
#[derive(Clone, Debug, PartialEq)]
pub struct StageCredentialContext {
    pub caller: StageCallerIdentity,
    pub attempt_ref: AuthorizationAttemptRef,
    pub token_type: String,
    pub fence: u64,
    pub audit_correlation_id: AuditCorrelationId,
    pub store_correlation_id: StoreAuditCorrelationId,
}

/// Owner hook for credential fields the committed attempt schema does not hold.
pub trait StageCredentialContextSource: Send + Sync {
    fn credential_context(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<StageCredentialContext, StageMaterialAdapterError>> + Send;
}

/// Builds exact stage contexts from authoritative attempt history and custody
/// owner sources. Attempt, target connection, and expiry come from the
/// committed attempt; the staged store owner and credential context stay
/// explicit owner inputs.
#[derive(Clone)]
pub struct HistoryStageWriteContextSource<A, U, X> {
    tenant_id: NodeId,
    attempts: A,
    assignments: U,
    credentials: X,
}

impl<A, U, X> HistoryStageWriteContextSource<A, U, X> {
    pub fn new(tenant_id: NodeId, attempts: A, assignments: U, credentials: X) -> Self {
        Self {
            tenant_id,
            attempts,
            assignments,
            credentials,
        }
    }
}

impl<A, U, X> StageWriteContextSource for HistoryStageWriteContextSource<A, U, X>
where
    A: AttemptStageHistory,
    U: StagedStoreAssignmentSource,
    X: StageCredentialContextSource,
{
    async fn write_context(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StageWriteContext, StageMaterialAdapterError> {
        validate_attempt_ref(attempt_ref)?;
        let attempt = self
            .attempts
            .attempt(caller.tenant(), attempt_ref)
            .await?
            .ok_or(StageMaterialAdapterError::Context)?;
        let exact_ref = exact_attempt_ref(&attempt)?;
        if &exact_ref != attempt_ref {
            return Err(StageMaterialAdapterError::Context);
        }
        let target = attempt.target.as_option().ok_or(StageMaterialAdapterError::Context)?;
        if target.resource_parent.as_option() != attempt.resource_parent.as_option() {
            return Err(StageMaterialAdapterError::Context);
        }
        let connection_id = target
            .connection_id
            .as_option()
            .cloned()
            .ok_or(StageMaterialAdapterError::Context)?;
        if connection_id.value.is_empty() {
            return Err(StageMaterialAdapterError::Context);
        }
        let expires_at = attempt
            .expires_at
            .as_option()
            .cloned()
            .ok_or(StageMaterialAdapterError::Context)?;
        let caller_identity = caller_identity(caller);

        let assignment = self.assignments.assignment(caller, attempt_ref).await?;
        if assignment.caller != caller_identity || assignment.attempt_ref != *attempt_ref {
            return Err(StageMaterialAdapterError::Context);
        }
        let credential = self.credentials.credential_context(caller, attempt_ref).await?;
        if credential.caller != caller_identity || credential.attempt_ref != *attempt_ref {
            return Err(StageMaterialAdapterError::Context);
        }

        let context = StageWriteContext {
            tenant_id: self.tenant_id.clone(),
            caller: caller_identity,
            attempt_ref: exact_ref,
            connection_id,
            staged_store_ref: staged_store_ref(assignment.owner_id, attempt_ref)?,
            expires_at,
            token_type: credential.token_type,
            fence: credential.fence,
            audit_correlation_id: credential.audit_correlation_id,
            store_correlation_id: credential.store_correlation_id,
        };
        super::validate_write_context(&context)?;
        Ok(context)
    }
}

/// Long-lived `AuthorizationCodeStage` dispatch. It resolves the exact context
/// per call, then reuses `AuthorizationCodeStageAdapter` for the write or the
/// metadata-only recovery read.
#[derive(Clone)]
pub struct AuthorizationCodeStageDispatcher<X, C, G, O, S, L> {
    contexts: X,
    caller: StageCallerIdentity,
    create: Arc<C>,
    get: Arc<G>,
    opener: Arc<O>,
    sealer: Arc<S>,
    lifecycle: Arc<L>,
}

impl<X, C, G, O, S, L> AuthorizationCodeStageDispatcher<X, C, G, O, S, L> {
    pub fn new(
        contexts: X,
        caller: StageCallerIdentity,
        create: C,
        get: G,
        opener: O,
        sealer: S,
        lifecycle: L,
    ) -> Self {
        Self {
            contexts,
            caller,
            create: Arc::new(create),
            get: Arc::new(get),
            opener: Arc::new(opener),
            sealer: Arc::new(sealer),
            lifecycle: Arc::new(lifecycle),
        }
    }
}

impl<X, C, G, O, S, L> AuthorizationCodeStage for AuthorizationCodeStageDispatcher<X, C, G, O, S, L>
where
    X: StageWriteContextSource,
    C: SecretStoreCreateTokenSet,
    G: SecretStoreTokenSetGet,
    O: TokenSetOpener,
    S: TokenSetSealer,
    L: StageMetadata,
{
    type Error = StageMaterialAdapterError;

    async fn stage(&self, request: StageAuthorizationCodeRequest) -> Result<StagedAuthorizationCode, Self::Error> {
        let context = self.resolve_context(&request.attempt_ref).await?;
        self.adapter(context).stage(request).await
    }

    async fn staged(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<StagedAuthorizationCode>, Self::Error> {
        let context = self.resolve_context(attempt_ref).await?;
        self.adapter(context).staged(attempt_ref).await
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

impl<X, C, G, O, S, L> AuthorizationCodeStageDispatcher<X, C, G, O, S, L>
where
    X: StageWriteContextSource,
{
    async fn resolve_context(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StageWriteContext, StageMaterialAdapterError> {
        validate_attempt_ref(attempt_ref)?;
        let caller = self.caller.caller(StageMethod::GetStagedTokenBundle)?;
        let context = self.contexts.write_context(&caller, attempt_ref).await?;
        if context.caller != self.caller || &context.attempt_ref != attempt_ref {
            return Err(StageMaterialAdapterError::Context);
        }
        super::validate_write_context(&context)?;
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        if !super::matches_staged_store_ref(&context.staged_store_ref, &attempt_id.value) {
            return Err(StageMaterialAdapterError::Context);
        }
        Ok(context)
    }

    fn adapter(&self, context: StageWriteContext) -> SharedStageAdapter<C, G, O, S, L> {
        AuthorizationCodeStageAdapter::new(
            Shared(self.create.clone()),
            Shared(self.get.clone()),
            Shared(self.opener.clone()),
            Shared(self.sealer.clone()),
            Shared(self.lifecycle.clone()),
            context,
        )
    }
}

fn validate_attempt_ref(attempt_ref: &AuthorizationAttemptRef) -> Result<(), StageMaterialAdapterError> {
    if attempt_ref
        .attempt_id
        .as_option()
        .is_none_or(|attempt_id| attempt_id.value.is_empty())
        || attempt_ref.resource_parent.as_option().is_none()
    {
        return Err(StageMaterialAdapterError::Context);
    }
    Ok(())
}

fn exact_attempt_ref(attempt: &AuthorizationAttempt) -> Result<AuthorizationAttemptRef, StageMaterialAdapterError> {
    let attempt_id = attempt
        .attempt_id
        .as_option()
        .cloned()
        .ok_or(StageMaterialAdapterError::Context)?;
    if attempt_id.value.is_empty() {
        return Err(StageMaterialAdapterError::Context);
    }
    let resource_parent = attempt
        .resource_parent
        .as_option()
        .cloned()
        .ok_or(StageMaterialAdapterError::Context)?;
    Ok(AuthorizationAttemptRef {
        attempt_id: attempt_id.into(),
        resource_parent: resource_parent.into(),
    })
}

fn caller_identity(caller: &StageCaller) -> StageCallerIdentity {
    StageCallerIdentity {
        tenant: caller.tenant().clone(),
        service: caller.service().clone(),
    }
}

fn staged_store_ref(
    owner_id: CredentialOwnerId,
    attempt_ref: &AuthorizationAttemptRef,
) -> Result<TokenSetRef, StageMaterialAdapterError> {
    let attempt_id = attempt_ref
        .attempt_id
        .as_option()
        .ok_or(StageMaterialAdapterError::Context)?;
    let attempt_id = TokenSetId::new(attempt_id.value.clone()).map_err(|_| StageMaterialAdapterError::Context)?;
    Ok(TokenSetRef::new(
        TokenSetLocator::Staged { owner_id, attempt_id },
        CredentialVersion::initial(),
    ))
}

struct Shared<T>(Arc<T>);

type SharedStageAdapter<C, G, O, S, L> =
    AuthorizationCodeStageAdapter<Shared<C>, Shared<G>, Shared<O>, Shared<S>, Shared<L>>;

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> SecretStoreCreateTokenSet for Shared<T>
where
    T: SecretStoreCreateTokenSet,
{
    async fn create_token_set(
        &self,
        locator: &TokenSetLocator,
        value: trogon_std::SecretString,
        policy: TokenSetCreatePolicy,
        correlation_id: &StoreAuditCorrelationId,
    ) -> Result<TokenSetRef, TokenSetCreateError> {
        self.0.create_token_set(locator, value, policy, correlation_id).await
    }
}

impl<T> SecretStoreTokenSetGet for Shared<T>
where
    T: SecretStoreTokenSetGet,
{
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        correlation_id: &StoreAuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        self.0.get_token_set(token_set, correlation_id).await
    }
}

impl<T> TokenSetOpener for Shared<T>
where
    T: TokenSetOpener,
{
    async fn open(
        &self,
        sealed: &[u8],
        binding: &TokenSetSealBinding,
        correlation_id: &AuditCorrelationId,
    ) -> Result<OpenedTokenSet, TokenSetOpenError> {
        self.0.open(sealed, binding, correlation_id).await
    }
}

impl<T> TokenSetSealer for Shared<T>
where
    T: TokenSetSealer,
{
    async fn seal(
        &self,
        plaintext: &TokenSetPlaintext,
        binding: &TokenSetSealBinding,
        correlation_id: &AuditCorrelationId,
    ) -> Result<Vec<u8>, TokenSetSealError> {
        self.0.seal(plaintext, binding, correlation_id).await
    }
}

impl<T> StageMetadata for Shared<T>
where
    T: StageMetadata,
{
    async fn stage_token_bundle(
        &self,
        command: trogonai_secrets_credentials_proto::v1alpha1::StageTokenBundle,
    ) -> Result<super::super::service::StageReceipt, StageError> {
        self.0.stage_token_bundle(command).await
    }

    async fn staged_metadata(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<super::super::service::StagedBundleMetadata>, StageError> {
        self.0.staged_metadata(caller, attempt_ref).await
    }
}

#[cfg(test)]
mod tests;
