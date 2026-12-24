use trogon_credential_domain::{ConfiguredReleasePolicy, CredentialKey};

/// The release policy for each credential.
///
/// A credential with no policy releases to nobody: absence is never a wildcard.
pub trait ReleasePolicySource: Send + Sync + 'static {
    /// Only explicit static policies may select the independent static store.
    fn is_static(&self, _credential: &CredentialKey) -> bool {
        false
    }

    fn policy(&self, credential: &CredentialKey) -> Option<ConfiguredReleasePolicy>;
}
