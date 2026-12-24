//! Provider key-state reconciliation.
//!
//! A customer managed key's state is observed, not owned. The provider is
//! authoritative, so reconciliation records what a provider observation
//! already showed; it never becomes a control the platform enforces before
//! the fact (ADR#0030 Decision 6). The observation is written only for a
//! KeyRef whose projected index entry and committed registration binding
//! agree on backend, tenant and purpose.

use trogon_key_management::{KeyPurpose, KeyRef, TenantId};

use crate::projection::{AuthoritativeRegistrationReader, KeyCustodyProjection, ProjectedKeyStateObservation};

/// One KeyRef enumerated from the authoritative registration bindings.
///
/// The enumeration never consults the rebuildable projection, so a missing or
/// tampered index cannot add, drop, or retarget an observation candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditedKeyRef {
    pub key_ref: KeyRef,
    pub key_backend_id: String,
    pub tenant: TenantId,
    pub purpose: KeyPurpose,
    pub registration_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyRefEnumerationError {
    #[error("the registration is not committed")]
    NotCommitted,
    #[error("the authoritative registration could not be read")]
    Authoritative,
    #[error("the authoritative registration bindings are inconsistent")]
    Conflict,
    #[error("an authoritative binding contains an invalid key reference, tenant, or purpose")]
    InvalidKeyRef,
}

#[derive(Clone, Debug)]
pub struct KeyStateReconciler<P, A> {
    projection: P,
    authoritative: A,
}

impl<P, A> KeyStateReconciler<P, A> {
    pub fn new(projection: P, authoritative: A) -> Self {
        Self {
            projection,
            authoritative,
        }
    }
}

impl<P, A> KeyStateReconciler<P, A>
where
    A: AuthoritativeRegistrationReader,
{
    /// Enumerates the exact KeyRefs committed to one registration.
    ///
    /// Every map key and binding field is checked against the authoritative
    /// registration identity, so a malformed binding fails the whole
    /// enumeration instead of silently narrowing it.
    pub async fn enumerate_key_refs(&self, key_backend_id: &str) -> Result<Vec<AuditedKeyRef>, KeyRefEnumerationError> {
        let registration = self
            .authoritative
            .registration(key_backend_id)
            .await
            .map_err(|_| KeyRefEnumerationError::Authoritative)?
            .ok_or(KeyRefEnumerationError::NotCommitted)?;
        if registration.key_backend_id != key_backend_id {
            return Err(KeyRefEnumerationError::Conflict);
        }
        let tenant = registration.tenant.as_deref();
        let mut key_refs = Vec::with_capacity(registration.bindings.len());
        for (map_key, binding) in &registration.bindings {
            if map_key != &binding.key_ref
                || binding.key_backend_id != registration.key_backend_id
                || Some(binding.tenant.as_str()) != tenant
            {
                return Err(KeyRefEnumerationError::Conflict);
            }
            key_refs.push(AuditedKeyRef {
                key_ref: KeyRef::new(binding.key_ref.clone()).map_err(|_| KeyRefEnumerationError::InvalidKeyRef)?,
                key_backend_id: binding.key_backend_id.clone(),
                tenant: TenantId::new(binding.tenant.clone()).map_err(|_| KeyRefEnumerationError::InvalidKeyRef)?,
                purpose: KeyPurpose::new(binding.purpose.clone()).map_err(|_| KeyRefEnumerationError::InvalidKeyRef)?,
                registration_revision: registration.revision,
            });
        }
        Ok(key_refs)
    }
}

impl<P, A> KeyStateReconciler<P, A>
where
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    /// Records an observed provider key state for one committed KeyRef.
    ///
    /// A missing or divergent index entry is refused rather than repaired:
    /// reconciliation must not create a route or move a binding.
    pub async fn reconcile(
        &self,
        key_ref: &KeyRef,
        observation: ProjectedKeyStateObservation,
    ) -> Result<(), KeyStateReconciliationError> {
        let projected = self
            .projection
            .binding(key_ref.as_str())
            .await
            .map_err(|_| KeyStateReconciliationError::Projection)?
            .ok_or(KeyStateReconciliationError::NotCommitted)?;
        if projected.key_ref != key_ref.as_str() {
            return Err(KeyStateReconciliationError::Conflict);
        }
        let registration = self
            .authoritative
            .registration(&projected.key_backend_id)
            .await
            .map_err(|_| KeyStateReconciliationError::Authoritative)?
            .ok_or(KeyStateReconciliationError::NotCommitted)?;
        let committed = registration
            .bindings
            .get(key_ref.as_str())
            .ok_or(KeyStateReconciliationError::NotCommitted)?;
        if committed.key_ref != projected.key_ref
            || committed.key_backend_id != projected.key_backend_id
            || committed.tenant != projected.tenant
            || committed.purpose != projected.purpose
            || registration.tenant.as_deref() != Some(projected.tenant.as_str())
        {
            return Err(KeyStateReconciliationError::Conflict);
        }
        self.projection
            .observe_key_state(key_ref.as_str(), observation)
            .await
            .map_err(|_| KeyStateReconciliationError::Projection)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyStateReconciliationError {
    #[error("the key reference is not committed")]
    NotCommitted,
    #[error("the projected binding does not match the committed binding")]
    Conflict,
    #[error("the projection could not be read or updated")]
    Projection,
    #[error("the authoritative registration could not be read")]
    Authoritative,
}

#[cfg(test)]
mod tests;
