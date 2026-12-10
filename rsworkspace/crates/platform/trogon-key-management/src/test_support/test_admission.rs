#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestAdmission {
    Enabled,
    Paused,
    NotActive,
}

use crate::{AuthenticatedBinding, KeyOperationError, KeyPurpose, KeyUseDenialReason, TenantId};

// The fixtures' shared refusal order: admission before the key lookup, then
// binding, then key state, so the wrapping and signing fakes refuse alike.
pub(super) fn check_admission(admission: TestAdmission) -> Result<(), KeyOperationError> {
    match admission {
        TestAdmission::Enabled => Ok(()),
        TestAdmission::Paused => Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused)),
        TestAdmission::NotActive => Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive)),
    }
}

pub(super) fn check_binding_and_state(
    tenant: &TenantId,
    purpose: &KeyPurpose,
    binding: &AuthenticatedBinding,
    state_permits: bool,
) -> Result<(), KeyOperationError> {
    if tenant != binding.tenant() || purpose != binding.purpose() {
        return Err(KeyOperationError::BindingMismatch);
    }
    if !state_permits {
        return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState));
    }
    Ok(())
}
