//! Tenant key eligibility backed by `trogon-key-management`.
//!
//! The broker rechecks key policy around every material await. This adapter
//! resolves the exact wrapping keys for the requested credential generation
//! and requires each key to remain eligible to unwrap. It checks unwrap because
//! both a read and a refresh open the current envelope; the seal path
//! separately enforces wrap eligibility through `TokenSetSealer`.
//!
//! An existing envelope keeps its wrapping keys after the defaults rotate.

use std::convert::Infallible;
use std::error::Error;
use std::future::Future;

use trogon_key_management::{KeyAdmissionView, KeyOperationError, KeyPurpose, KeyRef, KeyUsage, TenantId};

use crate::broker::ports::{KeyPolicy, KeyPolicyDecision, KeyPolicyRequest};

/// Resolves the exact keys protecting the credential in this acquisition.
pub trait SealingKeyRefs: Send + Sync {
    /// Error raised when the key set cannot be resolved.
    type Error: Error + Send + Sync + 'static;

    /// Returns every required wrapping key for the admitted credential generation.
    fn key_refs(&self, request: &KeyPolicyRequest) -> impl Future<Output = Result<Vec<KeyRef>, Self::Error>> + Send;
}

/// A fixed key set for a deployment with one wrapping configuration.
#[derive(Clone, Debug)]
pub struct StaticSealingKeyRefs {
    keys: Vec<KeyRef>,
}

impl StaticSealingKeyRefs {
    /// Uses exactly `keys` for every request.
    pub fn new(keys: Vec<KeyRef>) -> Self {
        Self { keys }
    }
}

impl SealingKeyRefs for StaticSealingKeyRefs {
    type Error = Infallible;

    async fn key_refs(&self, _request: &KeyPolicyRequest) -> Result<Vec<KeyRef>, Self::Error> {
        Ok(self.keys.clone())
    }
}

/// Why the key policy could not be evaluated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum KeyPolicyError {
    #[error("the tenant key policy is unavailable")]
    Unavailable,
}

/// Rechecks tenant key eligibility through the live admission view.
pub struct KeyManagementKeyPolicy<V, R> {
    view: V,
    keys: R,
}

impl<V, R> KeyManagementKeyPolicy<V, R> {
    /// Uses the live admission view and the configured sealing key set.
    pub fn new(view: V, keys: R) -> Self {
        Self { view, keys }
    }
}

impl<V, R> KeyPolicy for KeyManagementKeyPolicy<V, R>
where
    V: KeyAdmissionView,
    R: SealingKeyRefs,
{
    type Error = KeyPolicyError;

    async fn recheck(&self, request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        let Ok(tenant) = TenantId::new(request.tenant_id.value.clone()) else {
            return Ok(KeyPolicyDecision::Denied);
        };
        let Ok(purpose) = KeyPurpose::new(SEALING_KEY_PURPOSE) else {
            return Ok(KeyPolicyDecision::Denied);
        };
        let keys = self
            .keys
            .key_refs(&request)
            .await
            .map_err(|_| KeyPolicyError::Unavailable)?;
        if keys.is_empty() {
            return Err(KeyPolicyError::Unavailable);
        }

        for key in &keys {
            let admitted = self.view.binding(key).await.and_then(|binding| {
                if binding.key_ref() != key {
                    return Err(KeyOperationError::BindingMismatch);
                }
                binding.authorize(&tenant, &purpose, KeyUsage::Unwrap)
            });
            match admitted {
                Ok(()) => {}
                Err(
                    KeyOperationError::KeyUseDenied(_)
                    | KeyOperationError::BindingMismatch
                    | KeyOperationError::UnsupportedCapability,
                ) => return Ok(KeyPolicyDecision::Denied),
                Err(_) => return Err(KeyPolicyError::Unavailable),
            }
        }
        Ok(KeyPolicyDecision::Eligible)
    }
}

mod constants;
use constants::SEALING_KEY_PURPOSE;
