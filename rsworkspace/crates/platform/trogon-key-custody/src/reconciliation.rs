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
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::commands::{BindExternalKeyCommand, RegisterKeyBackendCommand, ValidateKeyBackendCommand};
    use crate::projection::{
        AuthoritativeBinding, AuthoritativeRegistration, InMemoryProjection, ProjectedAdmission, ProjectedLifecycle,
        RepositoryRegistrationReader,
    };
    use crate::repository::{KeyCustodyRepository, apply_events};
    use crate::test_support::{binding_validation, connected_validation, openbao_locator, tenant_configuration};
    use trogon_decider_runtime::InMemoryStore;
    use trogonai_proto::platform::key_custody::v1alpha1 as pb;

    async fn authoritative_fixture() -> (KeyCustodyRepository<InMemoryStore>, InMemoryProjection) {
        let repository = KeyCustodyRepository::new(InMemoryStore::new());
        let projection = InMemoryProjection::new();
        let register = RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("register");
        let registered = repository.register(&register).await.expect("registered");
        apply_events(&projection, &registered.events)
            .await
            .expect("project registration");
        let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("validate");
        let validated = repository
            .execute(&validate, registered.stream_position)
            .await
            .expect("validated");
        apply_events(&projection, &validated.events)
            .await
            .expect("project validation");
        let mut position = validated.stream_position;
        for key_ref in ["key-ref-1", "key-ref-2"] {
            let bind = BindExternalKeyCommand::new(
                "backend-1",
                key_ref,
                "purpose-1",
                openbao_locator(),
                vec![pb::KeyCapability::EnvelopeWrapping],
                binding_validation(),
            )
            .expect("bind");
            let bound = repository.execute(&bind, position).await.expect("bound");
            apply_events(&projection, &bound.events).await.expect("project binding");
            position = bound.stream_position;
        }
        (repository, projection)
    }

    #[tokio::test]
    async fn enumerates_exact_key_refs_from_authoritative_bindings_only() {
        let (repository, _projection) = authoritative_fixture().await;
        // An empty projection proves enumeration does not depend on the
        // rebuildable index.
        let reconciler =
            KeyStateReconciler::new(InMemoryProjection::new(), RepositoryRegistrationReader::new(repository));

        let key_refs = reconciler.enumerate_key_refs("backend-1").await.expect("enumerate");

        assert_eq!(
            key_refs.iter().map(|key| key.key_ref.as_str()).collect::<Vec<_>>(),
            vec!["key-ref-1", "key-ref-2"]
        );
        assert!(key_refs.iter().all(|key| key.key_backend_id == "backend-1"));
        assert!(key_refs.iter().all(|key| key.tenant.as_str() == "tenant-a"));
        assert!(key_refs.iter().all(|key| key.purpose.as_str() == "purpose-1"));
        assert!(key_refs.iter().all(|key| key.registration_revision == 1));
    }

    #[tokio::test]
    async fn enumeration_refuses_a_missing_registration() {
        let reconciler = KeyStateReconciler::new(
            InMemoryProjection::new(),
            RepositoryRegistrationReader::new(KeyCustodyRepository::new(InMemoryStore::new())),
        );

        let error = reconciler
            .enumerate_key_refs("missing")
            .await
            .expect_err("missing registration");

        assert_eq!(error, KeyRefEnumerationError::NotCommitted);
    }

    #[derive(Clone)]
    struct MismatchedReader;

    impl AuthoritativeRegistrationReader for MismatchedReader {
        type Error = std::io::Error;

        async fn registration(&self, _key_backend_id: &str) -> Result<Option<AuthoritativeRegistration>, Self::Error> {
            let mut bindings = BTreeMap::new();
            bindings.insert(
                "key-ref-1".to_string(),
                AuthoritativeBinding {
                    key_ref: "key-ref-other".to_string(),
                    key_backend_id: "backend-1".to_string(),
                    tenant: "tenant-a".to_string(),
                    purpose: "purpose-1".to_string(),
                    validation_id: "validation-1".to_string(),
                    capabilities: Vec::new(),
                },
            );
            Ok(Some(AuthoritativeRegistration {
                key_backend_id: "backend-1".to_string(),
                revision: 1,
                tenant: Some("tenant-a".to_string()),
                lifecycle: ProjectedLifecycle::Active,
                admission: ProjectedAdmission::Enabled,
                bindings,
            }))
        }
    }

    #[tokio::test]
    async fn enumeration_rejects_a_binding_that_disagrees_with_its_map_key() {
        let reconciler = KeyStateReconciler::new(InMemoryProjection::new(), MismatchedReader);

        let error = reconciler
            .enumerate_key_refs("backend-1")
            .await
            .expect_err("mismatched binding");

        assert_eq!(error, KeyRefEnumerationError::Conflict);
    }
}
