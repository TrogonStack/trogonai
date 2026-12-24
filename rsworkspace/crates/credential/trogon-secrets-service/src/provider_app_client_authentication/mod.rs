//! Purpose-bound ProviderApp client authentication.
//!
//! The adapter resolves the exact client credential named by the authoritative
//! ProviderApp, checks its app subject and storage parent, binds the immutable
//! `SecretRef` to the service-selected store reference, and checks the
//! credential's own key policy before and after the correlated read. It never
//! accepts a caller-selected store path, key, or provider endpoint.

mod adapter;
mod code_exchange;
mod credentials;

#[cfg(test)]
mod tests;

pub use adapter::{
    ClientAssertionSigningError, ClientAssertionSigningRequest, PrivateKeyJwtSigner, ProviderAppClientAuthentication,
    UnavailablePrivateKeyJwtSigner,
};
pub use code_exchange::{
    CodeExchangeAuthenticationContextError, CodeExchangeAuthenticationContextSource, ProviderAppCodeExchangeProfiles,
    UnavailableCodeExchangeAuthenticationContext,
};
pub use credentials::{
    AuthoritativeProviderAppCredentials, ProviderAppCredential, ProviderAppCredentialSource, ProviderAppStoreBinding,
    ProviderAppStoreBindingRequest, ProviderAppStoreBindingSource,
};
