use std::future::Future;

use trogonai_proto::connections::types::v1alpha1::{ConnectionGrantRef, Digest, ProxyBindingId};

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
    #[error("the request names a binding this relay does not serve for the grant")]
    BindingMismatch,
    #[error("the relay has no attested confirmation key for the grant")]
    ConfirmationKeyUnavailable,
    #[error("the grant history could not be read")]
    LookupFailed,
}

/// Resolves the grant named by a request's signed context.
///
/// The relay no longer holds one grant. Each request names its grant in
/// `ProxyRequestContext.binding_ref.grant_ref`, and this port loads the
/// matching grant and confirmation key before the signature is verified.
pub trait HttpGrantResolver: Send + Sync {
    fn resolve(
        &self,
        grant_ref: &ConnectionGrantRef,
        binding_id: &ProxyBindingId,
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
    async fn resolve(
        &self,
        grant_ref: &ConnectionGrantRef,
        binding_id: &ProxyBindingId,
    ) -> Result<ResolvedHttpGrant, HttpGrantError> {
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
