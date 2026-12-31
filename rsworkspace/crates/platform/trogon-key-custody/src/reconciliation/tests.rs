use std::collections::BTreeMap;

use super::*;
use crate::commands::{BindExternalKeyCommand, RegisterKeyBackendCommand, ValidateKeyBackendCommand};
use crate::projection::{
    AuthoritativeBinding, AuthoritativeRegistration, InMemoryProjection, ProjectedAdmission, ProjectedLifecycle,
};
use crate::repository::{KeyCustodyRepository, RepositoryRegistrationReader, apply_events};
use crate::test_support::{binding_validation, connected_validation, openbao_locator, tenant_configuration};
use trogon_decider_runtime::InMemoryStore;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

async fn authoritative_fixture() -> (KeyCustodyRepository<InMemoryStore>, InMemoryProjection) {
    let repository = KeyCustodyRepository::new(InMemoryStore::new());
    let projection = InMemoryProjection::new();
    let register = RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("register");
    let registered = repository.register(&register).await.expect("registered");
    apply_events(&projection, registered.events())
        .await
        .expect("project registration");
    let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("validate");
    let validated = repository
        .execute(&validate, registered.stream_position())
        .await
        .expect("validated");
    apply_events(&projection, validated.events())
        .await
        .expect("project validation");
    let mut position = validated.stream_position();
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
        apply_events(&projection, bound.events())
            .await
            .expect("project binding");
        position = bound.stream_position();
    }
    (repository, projection)
}

#[tokio::test]
async fn enumerates_exact_key_refs_from_authoritative_bindings_only() {
    let (repository, _projection) = authoritative_fixture().await;
    // An empty projection proves enumeration does not depend on the
    // rebuildable index.
    let reconciler = KeyStateReconciler::new(InMemoryProjection::new(), RepositoryRegistrationReader::new(repository));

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
