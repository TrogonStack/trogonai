use trogon_credential_domain::CredentialVersion;
use trogon_std::SecretString;

use super::{RequesterXkey, SealError, SealedValue};

/// Seals a credential value to the requester's xkey.
pub trait Sealer: Send + Sync + 'static {
    fn seal(&self, value: &SecretString, recipient: &RequesterXkey) -> Result<SealedValue, SealError>;

    /// Seals the version in the same authenticated frame as the value.
    fn seal_static_version(
        &self,
        _value: &SecretString,
        _version: CredentialVersion,
        _recipient: &RequesterXkey,
    ) -> Result<SealedValue, SealError> {
        Err(SealError::new("static credential version sealing is unsupported"))
    }
}
