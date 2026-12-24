use std::error::Error;
use std::future::Future;

use trogon_credential_domain::{
    AuditCorrelationId, CredentialIdentity, CredentialKey, CredentialMetadata, CredentialRef, CredentialVersion,
};
use trogon_std::SecretString;

use super::{
    SecretDestroyReason, SecretMaterial, SecretStoreCreateError, SecretStoreError, TokenSetCreateError,
    TokenSetCreatePolicy, TokenSetLocator, TokenSetRef, TokenSetStoreError,
};

/// Create-only custody for static secrets. Keys here are independent of ingress
/// credentials and token sets. A conflict never confirms which material is stored.
pub trait StaticSecretStore: Clone + Send + Sync + 'static {
    fn create_static(
        &self,
        key: &CredentialKey,
        value: SecretString,
        correlation: &AuditCorrelationId,
    ) -> impl Future<Output = Result<CredentialVersion, SecretStoreCreateError>> + Send;

    /// Confirm the active version using metadata alone.
    fn static_version(
        &self,
        key: &CredentialKey,
    ) -> impl Future<Output = Result<CredentialVersion, SecretStoreError>> + Send;
}

/// Read an exact active static version on behalf of an audited release.
/// Read access alone cannot enroll new material.
pub trait StaticSecretRead: Send + Sync + 'static {
    fn get_static(
        &self,
        key: &CredentialKey,
        version: CredentialVersion,
        correlation: &AuditCorrelationId,
    ) -> impl Future<Output = Result<SecretString, SecretStoreError>> + Send;
}

pub trait SecretStorePut: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;

    fn put(
        &self,
        identity: CredentialIdentity,
        value: SecretString,
    ) -> impl Future<Output = Result<CredentialRef, Self::Error>> + Send;
}

pub trait SecretStoreGet: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;

    fn get(&self, credential: &CredentialRef) -> impl Future<Output = Result<SecretMaterial, Self::Error>> + Send;
}

/// Reads a credential on behalf of one audited release.
///
/// The correlation id joins the release's own audit record to the one the
/// backing store writes for the read, per ADR#0023 Decision 6, so an adapter
/// passes it to the store rather than dropping it.
pub trait SecretStoreCorrelatedGet: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;

    fn get_correlated(
        &self,
        credential: &CredentialRef,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<SecretMaterial, Self::Error>> + Send;
}

pub trait SecretStoreRotate: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;

    fn rotate(
        &self,
        credential: &CredentialRef,
        value: SecretString,
    ) -> impl Future<Output = Result<CredentialRef, Self::Error>> + Send;
}

pub trait SecretStoreCompareAndSet: Send + Sync + Clone + 'static {
    fn compare_and_set(
        &self,
        expected: &CredentialRef,
        value: SecretString,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<CredentialRef, super::SecretStoreCasError>> + Send;
}

/// Establishes a token-set envelope exactly once.
///
/// `policy` must equal `locator.create_policy()`. The implementation writes
/// with `options.cas = 0` and acknowledges only the exact version 1 write.
/// Before that write it reads the exact token-set metadata:
///
/// - absent metadata is provisioned for `policy` and read back;
/// - existing metadata must already satisfy `policy` and is never rewritten;
/// - a key with any version is `AlreadyExists`;
/// - conflicting metadata is `StoragePolicy`.
///
/// The runtime identity therefore needs `create`, `read`, and `update` on
/// `secret/metadata/trogonai/+/token-sets/*`, which `token-set-runtime` grants.
/// Without that grant an operator must pre-provision the metadata: a staged
/// key needs `max_versions = 1`, and a live key needs `cas_required = true`
/// with `max_versions = 2`. Legacy `credentials/{uuid}` paths are untouched.
pub trait SecretStoreCreateTokenSet: Send + Sync + Clone + 'static {
    fn create_token_set(
        &self,
        locator: &TokenSetLocator,
        value: SecretString,
        policy: TokenSetCreatePolicy,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<TokenSetRef, TokenSetCreateError>> + Send;
}

/// Reads one exact token-set version on behalf of an audited operation.
pub trait SecretStoreTokenSetGet: Send + Sync + Clone + 'static {
    fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<SecretMaterial, TokenSetStoreError>> + Send;
}

/// Advances a live token set from the exact version the caller read.
pub trait SecretStoreTokenSetCompareAndSet: Send + Sync + Clone + 'static {
    fn compare_and_set_token_set(
        &self,
        expected: &TokenSetRef,
        value: SecretString,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<TokenSetRef, super::SecretStoreCasError>> + Send;
}

/// Destroys every version of one token-set envelope.
pub trait SecretStoreTokenSetDestroy: Send + Sync + Clone + 'static {
    fn destroy_token_set(
        &self,
        token_set: &TokenSetRef,
        reason: &SecretDestroyReason,
    ) -> impl Future<Output = Result<(), TokenSetStoreError>> + Send;
}

/// Destroys a staged envelope under the custody operation's audit correlation.
pub trait SecretStoreCorrelatedStageDestroy: Send + Sync + Clone + 'static {
    fn destroy_staged_token_set(
        &self,
        token_set: &TokenSetRef,
        reason: &SecretDestroyReason,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<(), TokenSetStoreError>> + Send;
}

pub trait SecretStoreRevoke: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;

    fn revoke(&self, credential: &CredentialRef) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

pub trait SecretStoreMetadata: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;

    fn metadata(
        &self,
        credential: &CredentialRef,
    ) -> impl Future<Output = Result<CredentialMetadata, Self::Error>> + Send;
}

pub trait SecretStoreDestroy: Send + Sync + Clone + 'static {
    type Error: Error + Send + Sync;

    fn destroy(
        &self,
        credential: &CredentialRef,
        reason: &SecretDestroyReason,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}
