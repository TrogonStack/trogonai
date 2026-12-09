use crate::{AuthenticatedBinding, KeyRef, VerificationKey};
use std::future::Future;

/// Lists the public key of every version of a signing key that the provider
/// still holds, oldest first.
pub trait ReadVerificationKeys {
    type Error: std::error::Error + Send + Sync + 'static;

    fn verification_keys(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
    ) -> impl Future<Output = Result<Vec<VerificationKey>, Self::Error>> + Send;
}
