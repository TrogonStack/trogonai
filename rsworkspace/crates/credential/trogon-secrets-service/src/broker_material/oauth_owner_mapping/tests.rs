use std::convert::Infallible;

use buffa::MessageField;
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_decider_runtime::CommandExecution;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{TokenSetId, TokenSetLocator, TokenSetRef};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, CredentialResourceParent,
    GrantedAuthority, ProjectResourceParent, ScopeEvidence, StagePromotionBinding, StagePromotionProtection,
    access_expiry, credential_resource_parent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialConnectionSubject, CredentialKind, CredentialLifecycle, CredentialPurpose, CredentialSubject,
    PromoteTokenBundle, TokenBundle, credential_subject,
};

use crate::broker_credential_history::{
    CredentialHistoryStore, CredentialHistoryStoreConfig, PromoteTokenSet, credential_history_stream_id,
};

use super::*;
use crate::broker_material::OAuthCredentialStateSource;

fn tenant() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn other_tenant() -> NodeId {
    NodeId {
        value: "other-tenant".to_owned(),
    }
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-1".to_owned(),
        }),
    }
}

fn other_project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-2".to_owned(),
        }),
    }
}

fn parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project()))),
    }
}

fn parent_for(project: ProjectResourceParent) -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project))),
    }
}

fn platform_parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Platform(Box::default())),
    }
}

fn secret() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn other_secret() -> SecretRef {
    SecretRef { id: "b".repeat(43) }
}

fn version_ref(secret: SecretRef, version: u64) -> SecretVersionRef {
    SecretVersionRef {
        secret: MessageField::some(secret),
        version,
    }
}

fn owner(value: &str) -> CredentialOwnerId {
    CredentialOwnerId::new(value).expect("owner")
}

fn live_store_ref(owner_id: CredentialOwnerId, version: u64) -> TokenSetRef {
    live_store_ref_for(secret(), owner_id, version)
}

fn live_store_ref_for(secret_ref: SecretRef, owner_id: CredentialOwnerId, version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(owner_id, TokenSetId::new(secret_ref.id).expect("token-set id")),
        CredentialVersion::new(version).expect("version"),
    )
}

fn reservation(owner_id: CredentialOwnerId, version: u64) -> LiveTokenSetOwnerReservation {
    LiveTokenSetOwnerReservation::new(tenant(), parent(), secret(), live_store_ref(owner_id, version))
        .expect("reservation")
}

#[tokio::test]
async fn jetstream_owner_reservation_has_one_winner_and_cannot_be_recreated_after_delete() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "test_live_token_set_owners".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let store = KvLiveTokenSetOwnerStore::new(bucket.clone());
    let registry = LiveTokenSetOwnerRegistry::new(store.clone());
    let first = reservation(owner("owner-a"), 1);
    let second = reservation(owner("owner-b"), 1);
    let (first_result, second_result) = tokio::join!(registry.reserve(first.clone()), registry.reserve(second.clone()));
    let winner = match (first_result, second_result) {
        (Ok(_), Err(LiveTokenSetOwnerError::Conflict)) => first,
        (Err(LiveTokenSetOwnerError::Conflict), Ok(_)) => second,
        results => panic!("exactly one owner must win: {results:?}"),
    };
    let stored_key = store.key(winner.key());
    let revision = bucket.entry(&stored_key).await.unwrap().unwrap().revision;
    registry
        .reserve(reservation(winner.owner_id().clone(), 2))
        .await
        .unwrap();
    assert_eq!(bucket.entry(&stored_key).await.unwrap().unwrap().revision, revision);

    bucket.delete(&stored_key).await.unwrap();
    assert_eq!(registry.reserve(winner).await, Err(LiveTokenSetOwnerError::Conflict));
}

#[tokio::test]
async fn jetstream_owner_resolution_proves_the_requested_custody_project() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let bucket = "test_project_token_set_owners";
    js.create_key_value(kv::Config {
        bucket: bucket.to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
    let history = CredentialHistoryStore::open(js.clone(), CredentialHistoryStoreConfig::new(parent()))
        .await
        .unwrap();
    let registry = LiveTokenSetOwnerRegistry::open(&js, bucket).await.unwrap();
    let first = request(1);
    let second = request_for(tenant(), parent_for(other_project()), secret(), 2);
    let first_store_ref = live_store_ref(owner("owner-a"), 1);
    let second_store_ref = live_store_ref(owner("owner-b"), 2);
    for (request, store_ref) in [(&first, &first_store_ref), (&second, &second_store_ref)] {
        registry
            .reserve(
                LiveTokenSetOwnerReservation::new(
                    request.tenant_id.clone(),
                    request.resource_parent.clone(),
                    secret(),
                    store_ref.clone(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }
    let resolver = registry.resolver(&history);

    CommandExecution::new(history.inner(), &promotion_for(project(), 1))
        .execute()
        .await
        .unwrap();
    let scoped_history = ScopedCustodyCredentialHistory::new(history.inner().clone());
    let first_state = OAuthCredentialStateSource::load(&scoped_history, &first.resource_parent, &secret())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_state.current_version, first.secret_version);
    assert!(
        OAuthCredentialStateSource::load(&scoped_history, &second.resource_parent, &secret())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(resolver.resolve(&first).await.unwrap(), first_store_ref);
    assert_eq!(
        resolver.resolve(&second).await.unwrap_err(),
        LiveTokenSetOwnerError::NotPromoted
    );

    CommandExecution::new(history.inner(), &promotion_for(other_project(), 2))
        .execute()
        .await
        .unwrap();
    let second_state = OAuthCredentialStateSource::load(&scoped_history, &second.resource_parent, &secret())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_state.current_version, second.secret_version);
    assert_eq!(resolver.resolve(&second).await.unwrap(), second_store_ref);
    assert_eq!(resolver.resolve(&first).await.unwrap(), first_store_ref);
    let mut wrong_version = second.clone();
    wrong_version.secret_version.version = 1;
    assert_eq!(
        resolver.resolve(&wrong_version).await.unwrap_err(),
        LiveTokenSetOwnerError::HistoryMismatch
    );
}

#[tokio::test]
async fn owner_registry_startup_requires_a_provisioned_nonexpiring_bucket() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = "test_expiring_token_set_owners";
    assert!(matches!(
        LiveTokenSetOwnerRegistry::open(&js, bucket).await,
        Err(LiveTokenSetOwnerError::StoreUnavailable)
    ));
    js.create_key_value(kv::Config {
        bucket: bucket.to_owned(),
        max_age: std::time::Duration::from_secs(60),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(matches!(
        LiveTokenSetOwnerRegistry::open(&js, bucket).await,
        Err(LiveTokenSetOwnerError::UnsafeBucket)
    ));
}

fn promotion_for(project: ProjectResourceParent, version: u64) -> PromoteTokenSet {
    let attempt = AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: "attempt-1".to_owned(),
        }),
        resource_parent: MessageField::some(project.clone()),
    };
    let connection = ConnectionId {
        value: "connection-1".to_owned(),
    };
    let parent = parent_for(project);
    PromoteTokenSet {
        stream_id: credential_history_stream_id(&parent, &secret()).unwrap(),
        command: PromoteTokenBundle {
            secret_ref: MessageField::some(secret()),
            connection_id: MessageField::some(connection.clone()),
            attempt_ref: MessageField::some(attempt.clone()),
            staged_secret_ref: MessageField::some(other_secret()),
            bundle_generation: 1,
            bundle: MessageField::some(TokenBundle {
                secret_version_ref: MessageField::some(version_ref(secret(), version)),
                granted_authority: MessageField::some(GrantedAuthority {
                    evidence: ScopeEvidence::ProviderReported.into(),
                    ..Default::default()
                }),
                access_expiry: MessageField::some(AccessExpiry {
                    evidence: Some(access_expiry::Evidence::Unknown(Box::default())),
                }),
                ..Default::default()
            }),
            resource_parent: MessageField::some(parent),
            promotion_protection: MessageField::some(StagePromotionProtection {
                binding: MessageField::some(StagePromotionBinding {
                    attempt_ref: MessageField::some(attempt),
                    staged_bundle_ref: MessageField::some(version_ref(other_secret(), 1)),
                    connection_id: MessageField::some(connection),
                    authorization_generation: 1,
                }),
                stage_stream_revision: 1,
            }),
        },
    }
}

fn request(version: u64) -> TenantBoundSecretVersion {
    request_for(tenant(), parent(), secret(), version)
}

fn request_for(
    tenant_id: NodeId,
    resource_parent: CredentialResourceParent,
    secret_ref: SecretRef,
    version: u64,
) -> TenantBoundSecretVersion {
    TenantBoundSecretVersion {
        tenant_id,
        resource_parent,
        secret_version: version_ref(secret_ref, version),
    }
}

fn connection_subject() -> CredentialSubject {
    CredentialSubject {
        subject: Some(credential_subject::Subject::ConnectionRef(Box::new(
            CredentialConnectionSubject {
                resource_parent: MessageField::some(project()),
                connection_id: MessageField::some(ConnectionId {
                    value: "connection-1".to_owned(),
                }),
            },
        ))),
    }
}

fn credential(version: u64) -> Credential {
    Credential {
        secret_ref: MessageField::some(secret()),
        kind: CredentialKind::OauthTokenSet.into(),
        purpose: CredentialPurpose::Live.into(),
        lifecycle: CredentialLifecycle::Active.into(),
        current_version: MessageField::some(version_ref(secret(), version)),
        bundle: MessageField::some(TokenBundle {
            secret_version_ref: MessageField::some(version_ref(secret(), version)),
            ..Default::default()
        }),
        subject: MessageField::some(connection_subject()),
        resource_parent: MessageField::some(parent()),
        bundle_generation: Some(1),
        last_fence: Some(0),
        ..Default::default()
    }
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("history unavailable")]
struct HistoryUnavailableError;

#[derive(Clone)]
struct FakeHistory {
    snapshot: Result<Option<Credential>, HistoryUnavailableError>,
}

impl CustodyCredentialHistory for FakeHistory {
    type Error = HistoryUnavailableError;

    async fn load(
        &self,
        _parent: &CredentialResourceParent,
        _secret_ref: &SecretRef,
    ) -> Result<Option<Credential>, Self::Error> {
        self.snapshot.clone()
    }
}

#[derive(Clone, Copy)]
struct UnavailableStore;

impl LiveTokenSetOwnerStore for UnavailableStore {
    async fn get(&self, _key: &LiveTokenSetOwnerKey) -> Result<Option<Vec<u8>>, LiveTokenSetOwnerStoreError> {
        Err(LiveTokenSetOwnerStoreError::Unavailable)
    }

    async fn create(&self, _key: &LiveTokenSetOwnerKey, _value: Vec<u8>) -> Result<(), LiveTokenSetOwnerStoreError> {
        Err(LiveTokenSetOwnerStoreError::Unavailable)
    }
}

fn resolver_with(credential: Credential) -> LiveTokenSetOwnerResolver<InMemoryLiveTokenSetOwnerStore, FakeHistory> {
    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 1))).expect("reserve");
    LiveTokenSetOwnerResolver::new(
        registry,
        FakeHistory {
            snapshot: Ok(Some(credential)),
        },
    )
}

fn assert_history_mismatch(credential: Credential) {
    let resolver = resolver_with(credential);
    assert_eq!(
        futures::executor::block_on(resolver.resolve(&request(1))).unwrap_err(),
        LiveTokenSetOwnerError::HistoryMismatch
    );
}

#[test]
fn the_same_reservation_is_an_idempotent_write_once_retry() {
    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    let reservation = reservation(owner("owner-a"), 1);

    let first = futures::executor::block_on(registry.reserve(reservation.clone())).expect("first");
    let retry = futures::executor::block_on(registry.reserve(reservation)).expect("retry");

    assert_eq!(first, retry);
    assert_eq!(first.owner_id(), &owner("owner-a"));
}

#[test]
fn a_different_owner_for_the_same_live_secret_is_a_conflict() {
    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 1))).expect("reserve");

    assert_eq!(
        futures::executor::block_on(registry.reserve(reservation(owner("owner-b"), 1))).unwrap_err(),
        LiveTokenSetOwnerError::Conflict
    );
}

#[test]
fn the_same_owner_can_be_reserved_again_for_a_later_live_version() {
    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 1))).expect("first");

    let retry = futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 2))).expect("later version");

    assert_eq!(retry.owner_id(), &owner("owner-a"));
}

#[test]
fn owner_mappings_are_scoped_by_tenant_project_and_secret() {
    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 1))).expect("base");

    let other_project = LiveTokenSetOwnerReservation::new(
        tenant(),
        parent_for(other_project()),
        secret(),
        live_store_ref(owner("owner-b"), 1),
    )
    .expect("other project reservation");
    let other_tenant =
        LiveTokenSetOwnerReservation::new(other_tenant(), parent(), secret(), live_store_ref(owner("owner-b"), 1))
            .expect("other tenant reservation");
    let other_secret = LiveTokenSetOwnerReservation::new(
        tenant(),
        parent(),
        other_secret(),
        live_store_ref_for(other_secret(), owner("owner-b"), 1),
    )
    .expect("other secret reservation");

    assert!(futures::executor::block_on(registry.reserve(other_project)).is_ok());
    assert!(futures::executor::block_on(registry.reserve(other_tenant)).is_ok());
    assert!(futures::executor::block_on(registry.reserve(other_secret)).is_ok());
}

#[test]
fn a_reservation_requires_the_exact_live_locator() {
    let staged = TokenSetRef::new(
        TokenSetLocator::staged(owner("owner-a"), TokenSetId::new("attempt-1").expect("attempt id")),
        CredentialVersion::initial(),
    );
    assert_eq!(
        LiveTokenSetOwnerReservation::new(tenant(), parent(), secret(), staged).unwrap_err(),
        LiveTokenSetOwnerError::InvalidReservation
    );

    let wrong_secret = live_store_ref_for(other_secret(), owner("owner-a"), 1);
    assert_eq!(
        LiveTokenSetOwnerReservation::new(tenant(), parent(), secret(), wrong_secret).unwrap_err(),
        LiveTokenSetOwnerError::InvalidReservation
    );

    assert_eq!(
        LiveTokenSetOwnerReservation::new(
            tenant(),
            platform_parent(),
            secret(),
            live_store_ref(owner("owner-a"), 1)
        )
        .unwrap_err(),
        LiveTokenSetOwnerError::InvalidReservation
    );

    assert_eq!(
        LiveTokenSetOwnerKey::new(NodeId { value: String::new() }, parent(), secret()).unwrap_err(),
        LiveTokenSetOwnerError::InvalidRequest
    );
}

#[test]
fn a_reservation_is_inert_until_live_history_proves_promotion() {
    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 1))).expect("reserve");
    let resolver = LiveTokenSetOwnerResolver::new(registry, FakeHistory { snapshot: Ok(None) });

    assert_eq!(
        futures::executor::block_on(resolver.resolve(&request(1))).unwrap_err(),
        LiveTokenSetOwnerError::NotPromoted
    );
}

#[test]
fn resolution_requires_an_existing_owner_mapping() {
    let resolver = LiveTokenSetOwnerResolver::new(
        LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default()),
        FakeHistory {
            snapshot: Ok(Some(credential(1))),
        },
    );

    assert_eq!(
        futures::executor::block_on(resolver.resolve(&request(1))).unwrap_err(),
        LiveTokenSetOwnerError::NotRecorded
    );
}

#[test]
fn resolution_returns_the_exact_live_locator_after_promotion() {
    let resolver = resolver_with(credential(1));

    let resolved = futures::executor::block_on(resolver.resolve(&request(1))).expect("resolve");

    assert_eq!(
        resolved,
        TokenSetRef::new(
            TokenSetLocator::live(owner("owner-a"), TokenSetId::new(secret().id).expect("token-set id")),
            CredentialVersion::initial()
        )
    );
}

#[test]
fn resolution_uses_the_requested_current_version_for_the_same_owner() {
    let resolver = resolver_with(credential(2));

    let resolved = futures::executor::block_on(resolver.resolve(&request(2))).expect("resolve");

    assert_eq!(resolved.version().get(), 2);
    assert_eq!(resolved.locator().owner_id(), &owner("owner-a"));
}

#[test]
fn resolution_rejects_a_request_that_is_not_the_live_current_version() {
    let resolver = resolver_with(credential(2));

    assert_eq!(
        futures::executor::block_on(resolver.resolve(&request(1))).unwrap_err(),
        LiveTokenSetOwnerError::HistoryMismatch
    );
}

#[test]
fn resolution_is_bound_to_tenant_project_and_secret() {
    let resolver = resolver_with(credential(1));

    let wrong_tenant = request_for(other_tenant(), parent(), secret(), 1);
    let wrong_project = request_for(tenant(), parent_for(other_project()), secret(), 1);
    let wrong_secret = request_for(tenant(), parent(), other_secret(), 1);

    assert_eq!(
        futures::executor::block_on(resolver.resolve(&wrong_tenant)).unwrap_err(),
        LiveTokenSetOwnerError::NotRecorded
    );
    assert_eq!(
        futures::executor::block_on(resolver.resolve(&wrong_project)).unwrap_err(),
        LiveTokenSetOwnerError::NotRecorded
    );
    assert_eq!(
        futures::executor::block_on(resolver.resolve(&wrong_secret)).unwrap_err(),
        LiveTokenSetOwnerError::NotRecorded
    );
}

#[test]
fn resolution_rejects_history_that_is_not_a_live_promoted_token_set() {
    let mut wrong_secret = credential(1);
    wrong_secret.secret_ref = MessageField::some(other_secret());
    assert_history_mismatch(wrong_secret);

    let mut wrong_parent = credential(1);
    wrong_parent.resource_parent = MessageField::some(parent_for(other_project()));
    assert_history_mismatch(wrong_parent);

    let mut wrong_kind = credential(1);
    wrong_kind.kind = CredentialKind::ClientSecret.into();
    assert_history_mismatch(wrong_kind);

    let mut wrong_purpose = credential(1);
    wrong_purpose.purpose = CredentialPurpose::Staged.into();
    assert_history_mismatch(wrong_purpose);

    let mut revoked = credential(1);
    revoked.lifecycle = CredentialLifecycle::Revoked.into();
    assert_history_mismatch(revoked);

    let mut wrong_version = credential(1);
    wrong_version.current_version = MessageField::some(version_ref(secret(), 2));
    assert_history_mismatch(wrong_version);

    let mut no_bundle = credential(1);
    no_bundle.bundle = MessageField::none();
    assert_history_mismatch(no_bundle);

    let mut wrong_bundle = credential(1);
    wrong_bundle.bundle = MessageField::some(TokenBundle {
        secret_version_ref: MessageField::some(version_ref(other_secret(), 1)),
        ..Default::default()
    });
    assert_history_mismatch(wrong_bundle);

    let mut no_generation = credential(1);
    no_generation.bundle_generation = Some(0);
    assert_history_mismatch(no_generation);

    let mut no_subject = credential(1);
    no_subject.subject = MessageField::some(CredentialSubject { subject: None });
    assert_history_mismatch(no_subject);
}

#[test]
fn resolution_allows_the_same_unusable_lifecycle_as_authoritative_oauth_selection() {
    let mut unusable = credential(1);
    unusable.lifecycle = CredentialLifecycle::Unusable.into();
    let resolver = resolver_with(unusable);

    assert!(futures::executor::block_on(resolver.resolve(&request(1))).is_ok());
}

#[test]
fn store_and_history_failures_fail_closed() {
    let resolver = LiveTokenSetOwnerResolver::new(
        LiveTokenSetOwnerRegistry::new(UnavailableStore),
        FakeHistory {
            snapshot: Ok(Some(credential(1))),
        },
    );
    assert_eq!(
        futures::executor::block_on(resolver.resolve(&request(1))).unwrap_err(),
        LiveTokenSetOwnerError::StoreUnavailable
    );

    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 1))).expect("reserve");
    let resolver = LiveTokenSetOwnerResolver::new(
        registry,
        FakeHistory {
            snapshot: Err(HistoryUnavailableError),
        },
    );
    assert_eq!(
        futures::executor::block_on(resolver.resolve(&request(1))).unwrap_err(),
        LiveTokenSetOwnerError::HistoryUnavailable
    );
}

#[test]
fn a_malformed_or_substituted_owner_record_is_rejected() {
    let store = InMemoryLiveTokenSetOwnerStore::default();
    let key = reservation(owner("owner-a"), 1).key().clone();
    futures::executor::block_on(store.create(&key, b"not-json".to_vec())).expect("seed");
    let registry = LiveTokenSetOwnerRegistry::new(store);
    assert_eq!(
        futures::executor::block_on(registry.load(&key)).unwrap_err(),
        LiveTokenSetOwnerError::Malformed
    );

    let substituted = LiveTokenSetOwnerRecord {
        schema_version: LIVE_TOKEN_SET_OWNER_SCHEMA_VERSION,
        tenant_id: other_tenant().value,
        project_id: project()
            .project_id
            .as_option()
            .map(|project_id| project_id.value.clone())
            .unwrap_or_default(),
        secret_ref: secret().id,
        owner_id: owner("owner-a").as_str().to_owned(),
    };
    let key = LiveTokenSetOwnerKey::new(tenant(), parent(), secret()).expect("key");
    let store = InMemoryLiveTokenSetOwnerStore::default();
    futures::executor::block_on(store.create(&key, serde_json::to_vec(&substituted).expect("json"))).expect("seed");
    let registry = LiveTokenSetOwnerRegistry::new(store);
    assert_eq!(
        futures::executor::block_on(registry.load(&key)).unwrap_err(),
        LiveTokenSetOwnerError::Malformed
    );
}

#[test]
fn the_oauth_store_ref_source_adapter_uses_the_same_resolution() {
    let store = InMemoryLiveTokenSetOwnerStore::default();
    let registry = LiveTokenSetOwnerRegistry::new(store);
    futures::executor::block_on(registry.reserve(reservation(owner("owner-a"), 1))).expect("reserve");
    let resolver = LiveTokenSetOwnerResolver::new(
        registry,
        FakeHistory {
            snapshot: Ok(Some(credential(1))),
        },
    );

    let resolved = futures::executor::block_on(OAuthStoreRefSource::resolve(&resolver, &request(1))).expect("resolve");

    assert_eq!(resolved.locator().owner_id(), &owner("owner-a"));
}

#[test]
fn debug_output_does_not_expose_the_owner() {
    let reservation = reservation(owner("owner-a"), 1);
    assert!(!format!("{reservation:?}").contains("owner-a"));

    let registry = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    let owner = futures::executor::block_on(registry.reserve(reservation)).expect("reserve");
    assert!(!format!("{owner:?}").contains("owner-a"));
}

#[test]
fn an_infallible_history_adapter_can_use_the_resolver() {
    struct InfallibleHistory;

    impl CustodyCredentialHistory for InfallibleHistory {
        type Error = Infallible;

        async fn load(
            &self,
            _parent: &CredentialResourceParent,
            _secret_ref: &SecretRef,
        ) -> Result<Option<Credential>, Self::Error> {
            Ok(None)
        }
    }

    let resolver = LiveTokenSetOwnerResolver::new(
        LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default()),
        InfallibleHistory,
    );
    assert_eq!(
        futures::executor::block_on(resolver.resolve(&request(1))).unwrap_err(),
        LiveTokenSetOwnerError::NotRecorded
    );
}
