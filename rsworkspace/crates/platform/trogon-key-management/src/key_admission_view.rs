use std::future::Future;

use crate::{AuthenticatedBinding, KeyBinding, KeyOperationError, KeyRef, KeyUsage};

/// Resolves custody facts under the registration's live-admission policy.
/// An unavailable or stale view refuses the key use.
pub trait KeyAdmissionView: Send + Sync + 'static {
    fn binding(&self, key: &KeyRef) -> impl Future<Output = Result<KeyBinding, KeyOperationError>> + Send;
}

/// Checks the exact key and authenticated binding against current custody facts.
pub async fn authorize_key_use(
    view: &impl KeyAdmissionView,
    key: &KeyRef,
    binding: &AuthenticatedBinding,
    usage: KeyUsage,
) -> Result<(), KeyOperationError> {
    let current = view.binding(key).await?;
    if current.key_ref() != key {
        return Err(KeyOperationError::BindingMismatch);
    }
    current.authorize(binding.tenant(), binding.purpose(), usage)
}

#[cfg(test)]
mod tests;
