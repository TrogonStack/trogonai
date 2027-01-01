use base64::{Engine as _, engine::general_purpose::STANDARD};
use buffa::MessageField;
use trogon_credential_domain::CredentialVersion;
use trogon_secret_store::{SecretStoreCasError, SecretStoreTokenSetCompareAndSet, TokenSetRef};
use trogon_std::SecretString;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;

use super::{
    BrokerMaterialError, RotatedTokenSet, RotationError, TokenSetRotation, TokenSetRotationStore, is_live_token_set_for,
};

/// Stores the sealed token-set protobuf as base64 in the string-valued
/// secret store, using the exact store reference selected by custody.
pub struct SecretStoreTokenSetRotation<S>(S);

impl<S> SecretStoreTokenSetRotation<S> {
    pub fn new(store: S) -> Self {
        Self(store)
    }
}

impl<S: SecretStoreTokenSetCompareAndSet> TokenSetRotationStore for SecretStoreTokenSetRotation<S> {
    async fn compare_and_set(&self, rotation: TokenSetRotation) -> Result<RotatedTokenSet, RotationError> {
        let expected = &rotation.expected_store_ref;
        if !is_live_token_set_for(expected, &rotation.secret_ref) {
            return Err(RotationError::Integrity);
        }
        let successor = expected
            .version()
            .get()
            .checked_add(1)
            .ok_or(RotationError::Integrity)?;
        let successor = CredentialVersion::new(successor).map_err(|_| RotationError::Integrity)?;
        let expected_successor = TokenSetRef::new(expected.locator().clone(), successor);
        let value = SecretString::new(STANDARD.encode(&rotation.sealed_value)).map_err(|_| RotationError::Integrity)?;
        let written = self
            .0
            .compare_and_set_token_set(expected, value, &rotation.correlation_id)
            .await
            .map_err(|error| match error {
                SecretStoreCasError::VersionConflict | SecretStoreCasError::NotWritable => RotationError::Conflict,
                SecretStoreCasError::StoragePolicy => RotationError::Integrity,
                SecretStoreCasError::Unavailable | SecretStoreCasError::OutcomeUnknown => RotationError::Unavailable,
            })?;
        if written != expected_successor {
            return Err(RotationError::Integrity);
        }
        Ok(RotatedTokenSet {
            secret_version_ref: SecretVersionRef {
                secret: MessageField::some(rotation.secret_ref),
                version: successor.get(),
            },
        })
    }
}

pub(crate) fn decode_stored_token_set(stored: &SecretString) -> Result<Vec<u8>, BrokerMaterialError> {
    let bytes = STANDARD
        .decode(stored.as_str())
        .map_err(|_| BrokerMaterialError::MalformedMaterial)?;
    if bytes.is_empty() {
        return Err(BrokerMaterialError::MalformedMaterial);
    }
    Ok(bytes)
}
