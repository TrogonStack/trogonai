#![allow(dead_code)]

mod activate_credential_rotation;
mod complete_credential_destroy;
mod record_credential_destroy_failure;
mod record_credential_rotation_failure;
mod record_credential_write_failure;
mod request_credential_destroy;
mod request_credential_rotation;
mod revoke_credential;
#[cfg(test)]
mod tests;

pub use activate_credential_rotation::ActivateCredentialRotation;
pub use complete_credential_destroy::CompleteCredentialDestroy;
pub use record_credential_destroy_failure::RecordCredentialDestroyFailure;
pub use record_credential_rotation_failure::RecordCredentialRotationFailure;
pub use record_credential_write_failure::RecordCredentialWriteFailure;
pub use request_credential_destroy::RequestCredentialDestroy;
pub use request_credential_rotation::RequestCredentialRotation;
pub use revoke_credential::RevokeCredential;
pub(crate) use trogon_credential_aggregate::commands::{CredentialDecideError, snapshot, state};
pub use trogon_credential_aggregate::{ActivateCredentialWrite, RequestCredentialWrite};
