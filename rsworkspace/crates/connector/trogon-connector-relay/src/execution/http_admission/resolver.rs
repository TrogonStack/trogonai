use std::future::Future;
use std::pin::Pin;

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::Digest;
use trogonai_connections_proto::access::v1alpha1::ProxyRequestContext;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadPrincipal;

use super::super::journaled_http::AdmittedHttpBinding;
use super::attested_key::{AttestedConfirmationKey, AttestedKeyError};

/// The grant state one signed request resolved to.
#[derive(Clone, Debug)]
pub struct ResolvedHttpGrant {
    binding: AdmittedHttpBinding,
    confirmation_key: AttestedConfirmationKey,
}

impl ResolvedHttpGrant {
    #[must_use]
    pub const fn new(binding: AdmittedHttpBinding, confirmation_key: AttestedConfirmationKey) -> Self {
        Self {
            binding,
            confirmation_key,
        }
    }

    #[must_use]
    pub const fn binding(&self) -> &AdmittedHttpBinding {
        &self.binding
    }

    #[must_use]
    pub const fn confirmation_key(&self) -> &AttestedConfirmationKey {
        &self.confirmation_key
    }
}

/// Why the grant named by a request context could not be used.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum HttpGrantError {
    #[error("the request names an unknown grant")]
    UnknownGrant,
    #[error("the request's grant is not active")]
    GrantUnavailable,
    #[error("the request's grant holder is not served by this relay")]
    UnsupportedHolder,
    #[error("the workload grant's purpose is not admitted")]
    PurposeMismatch,
    #[error("the request's provider account does not match the grant")]
    ProviderAccountMismatch,
    #[error("a workload request must name its file import")]
    FileImportRequired,
    #[error("the relay has no attested workload key authority")]
    WorkloadKeyAuthorityUnavailable,
    #[error("the request names a binding this relay does not serve for the grant")]
    BindingMismatch,
    #[error("the relay has no attested confirmation key for the grant")]
    ConfirmationKeyUnavailable,
    #[error("the grant history could not be read")]
    LookupFailed,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum WorkloadConfirmationKeyError {
    #[error("the workload registration has no confirmation key")]
    NotFound,
    #[error("the attested workload registration could not be read")]
    Unavailable,
}

pub type WorkloadConfirmationKeyFuture<'a> =
    Pin<Box<dyn Future<Output = Result<AttestedConfirmationKey, WorkloadConfirmationKeyError>> + Send + 'a>>;

/// Reads a workload replica's confirmation key from its attested registration.
///
/// The caller must verify the returned key's thumbprint against the grant.
pub trait WorkloadConfirmationKeySource: Send + Sync {
    fn key_for<'a>(
        &'a self,
        principal: &'a WorkloadPrincipal,
        thumbprint: &'a Digest,
    ) -> WorkloadConfirmationKeyFuture<'a>;
}

/// Resolves the grant named by a request's signed context.
///
/// The relay no longer holds one grant. Each request names its grant in
/// `ProxyRequestContext.binding_ref.grant_ref`, and this port loads the
/// matching grant and confirmation key before the signature is verified.
pub trait HttpGrantResolver: Send + Sync {
    fn resolve(
        &self,
        context: &ProxyRequestContext,
    ) -> impl Future<Output = Result<ResolvedHttpGrant, HttpGrantError>> + Send;
}

/// A resolver for one configured grant, used by tests and single-grant
/// embeddings of the admission boundary.
#[derive(Clone, Debug)]
pub struct StaticHttpGrantResolver {
    binding: AdmittedHttpBinding,
    confirmation_key: AttestedConfirmationKey,
    grant_thumbprint: Digest,
}

impl StaticHttpGrantResolver {
    pub fn new(
        binding: AdmittedHttpBinding,
        confirmation_key: AttestedConfirmationKey,
        grant_thumbprint: Digest,
    ) -> Result<Self, AttestedKeyError> {
        confirmation_key.require_grant_thumbprint(&grant_thumbprint)?;
        Ok(Self {
            binding,
            confirmation_key,
            grant_thumbprint,
        })
    }
}

impl HttpGrantResolver for StaticHttpGrantResolver {
    async fn resolve(&self, context: &ProxyRequestContext) -> Result<ResolvedHttpGrant, HttpGrantError> {
        if context.file_import_id.is_set() || context.provider_account.is_set() {
            return Err(HttpGrantError::UnsupportedHolder);
        }
        let grant_ref = context
            .binding_ref
            .as_option()
            .and_then(|binding| binding.grant_ref.as_option())
            .ok_or(HttpGrantError::UnknownGrant)?;
        let binding_id = context
            .binding_ref
            .as_option()
            .and_then(|binding| binding.binding_id.as_option())
            .ok_or(HttpGrantError::BindingMismatch)?;
        if grant_ref != self.binding.grant() {
            return Err(HttpGrantError::UnknownGrant);
        }
        if binding_id != self.binding.binding_id() {
            return Err(HttpGrantError::BindingMismatch);
        }
        self.confirmation_key
            .require_grant_thumbprint(&self.grant_thumbprint)
            .map_err(|_| HttpGrantError::ConfirmationKeyUnavailable)?;
        Ok(ResolvedHttpGrant::new(
            self.binding.clone(),
            self.confirmation_key.clone(),
        ))
    }
}
