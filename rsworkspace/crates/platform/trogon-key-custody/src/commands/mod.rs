//! Pure deciders for the registration stream commands.
//!
//! Dispatch authenticates and authorizes every command before it reaches these
//! deciders, and resolves validation receipts against trusted records. The
//! deciders enforce only the stream's structural and lifecycle invariants.

mod bind_external_key;
mod pause_key_backend;
mod register_key_backend;
mod resume_key_backend;
mod retire_key_backend;
mod validate_key_backend;

pub use bind_external_key::{BindExternalKeyCommand, command_from_proto as bind_external_key_from_proto};
pub use pause_key_backend::{PauseKeyBackendCommand, command_from_proto as pause_key_backend_from_proto};
pub use register_key_backend::{RegisterKeyBackendCommand, command_from_proto as register_key_backend_from_proto};
pub use resume_key_backend::{ResumeKeyBackendCommand, command_from_proto as resume_key_backend_from_proto};
pub use retire_key_backend::{RetireKeyBackendCommand, command_from_proto as retire_key_backend_from_proto};
pub use validate_key_backend::{ValidateKeyBackendCommand, command_from_proto as validate_key_backend_from_proto};

#[cfg(test)]
mod tests;

use buffa::MessageField;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyCustodyDecideError {
    #[error("command is invalid: {0}")]
    Invalid(&'static str),
    #[error("registration identity has already been registered")]
    AlreadyExists,
    #[error("registration has not been registered")]
    NotFound,
    #[error("validation requires a registration pending validation")]
    NotPending,
    #[error("operation requires an active registration")]
    NotActive,
    #[error("registration has been permanently retired")]
    Retired,
    #[error("registration is already paused")]
    AlreadyPaused,
    #[error("resume requires a paused registration")]
    NotPaused,
    #[error("validation revision {validation} does not match current revision {current}")]
    RevisionMismatch { validation: u64, current: u64 },
    #[error("key reference identity has already been used")]
    KeyRefAlreadyBound,
    #[error("the current event contract does not carry the tenant of a platform-owned binding")]
    PlatformOwnedBindingUnsupported,
}

pub(crate) fn required_backend_id(
    field: &MessageField<pb::KeyBackendId, buffa::Inline<pb::KeyBackendId>>,
) -> Result<String, KeyCustodyDecideError> {
    let id = field
        .as_option()
        .ok_or(KeyCustodyDecideError::Invalid("key_backend_id"))?;
    if id.value.is_empty() {
        return Err(KeyCustodyDecideError::Invalid("key_backend_id"));
    }
    Ok(id.value.clone())
}

pub(crate) fn required_validation(
    validation: &pb::KeyBackendValidation,
    current_revision: u64,
) -> Result<(), KeyCustodyDecideError> {
    let receipt = validation
        .receipt
        .as_option()
        .ok_or(KeyCustodyDecideError::Invalid("validation.receipt"))?;
    if receipt.validation_id.is_empty() {
        return Err(KeyCustodyDecideError::Invalid("validation.receipt"));
    }
    let revision = validation
        .revision
        .as_option()
        .ok_or(KeyCustodyDecideError::Invalid("validation.revision"))?;
    if revision.value != current_revision {
        return Err(KeyCustodyDecideError::RevisionMismatch {
            validation: revision.value,
            current: current_revision,
        });
    }
    if validation.observation.as_option().is_none() {
        return Err(KeyCustodyDecideError::Invalid("validation.observation"));
    }
    Ok(())
}

pub(crate) fn backend_id_message(value: String) -> MessageField<pb::KeyBackendId, buffa::Inline<pb::KeyBackendId>> {
    MessageField::some(pb::KeyBackendId { value })
}
