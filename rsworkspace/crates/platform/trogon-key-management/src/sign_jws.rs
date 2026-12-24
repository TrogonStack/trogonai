use crate::{AuthenticatedBinding, JwsSignature, KeyRef, KeyVersion, SigningInput};
use std::future::Future;

/// Signs JWS signing input with one named version of a key. The caller
/// chooses the version, so a newly created version can be published to
/// verifiers before anything is signed with it.
pub trait SignJws {
    type Error: std::error::Error + Send + Sync + 'static;

    fn sign_jws(
        &self,
        key: &KeyRef,
        version: KeyVersion,
        input: &SigningInput,
        binding: &AuthenticatedBinding,
    ) -> impl Future<Output = Result<JwsSignature, Self::Error>> + Send;
}
