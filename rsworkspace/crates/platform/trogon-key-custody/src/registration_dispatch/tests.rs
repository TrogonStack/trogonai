use std::collections::HashMap;
use std::convert::Infallible;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use buffa::MessageField;
use trogon_decider_runtime::{CommandId, InMemoryStore, StreamPosition};
use trogon_key_management::{KeyCapability, KeyPurpose, KeyRef, KeyState, TenantId};
use trogonai_proto::platform::key_custody::v1alpha1 as pb;

use super::*;
use crate::event_codec::KeyBackendEvent;
use crate::projection::{InMemoryProjection, InMemoryProjectionError, ProjectedBinding, ProjectedKeyStateObservation};
use crate::repository::KeyCustodyRepository;
use crate::test_support::{binding_validation, connected_validation, openbao_locator, tenant_configuration};
use crate::{
    AdmissionView, KeyCustodyProjection, PauseKeyBackendCommand, RegisterKeyBackendCommand,
    RepositoryRegistrationReader, ValidateKeyBackendCommand, apply_events,
};

#[derive(Clone)]
struct FixedMinter(KeyRef);

impl KeyRefMinter for FixedMinter {
    fn mint(&self, _command_id: &CommandId) -> Result<KeyRef, KeyRefMintError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone, Default)]
struct TestClaims {
    claims: Arc<Mutex<HashMap<String, KeyRefClaim>>>,
}

impl KeyRefClaims for TestClaims {
    type Error = Infallible;

    async fn claim(&self, key_ref: &KeyRef, claim: &KeyRefClaim) -> Result<bool, Self::Error> {
        let mut claims = self.claims.lock().expect("claims lock");
        match claims.get(key_ref.as_str()) {
            Some(existing) => Ok(existing == claim),
            None => {
                claims.insert(key_ref.as_str().to_string(), claim.clone());
                Ok(true)
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum TestValidationError {
    #[error("provider validation failed")]
    Failed,
    #[error("receipt was not authenticated")]
    Receipt,
}

#[derive(Clone)]
struct TestValidation {
    calls: Arc<Mutex<Vec<String>>>,
    fail_validate: bool,
    fail_authenticate: bool,
    state: KeyState,
    capabilities: Vec<KeyCapability>,
}

impl Default for TestValidation {
    fn default() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_validate: false,
            fail_authenticate: false,
            state: KeyState::Active,
            capabilities: vec![KeyCapability::EnvelopeWrapping],
        }
    }
}

impl TestValidation {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("validation calls").clone()
    }
}

impl BindingValidation for TestValidation {
    type Error = TestValidationError;

    async fn validate(
        &self,
        request: &BindingValidationRequest<'_>,
    ) -> Result<pb::KeyBindingValidationRef, Self::Error> {
        self.calls
            .lock()
            .expect("validation calls")
            .push(format!("validate:{}", request.key_backend_id));
        if self.fail_validate {
            return Err(TestValidationError::Failed);
        }
        Ok(binding_validation())
    }

    async fn authenticate(
        &self,
        receipt: &pb::KeyBindingValidationRef,
        _request: &BindingValidationRequest<'_>,
    ) -> Result<AuthenticatedBindingValidation, Self::Error> {
        self.calls
            .lock()
            .expect("validation calls")
            .push("authenticate".to_string());
        if self.fail_authenticate {
            return Err(TestValidationError::Receipt);
        }
        Ok(AuthenticatedBindingValidation::new(
            receipt.clone(),
            self.state,
            self.capabilities.clone(),
        ))
    }
}

struct Fixture {
    repository: KeyCustodyRepository<InMemoryStore>,
    projection: InMemoryProjection,
    position: StreamPosition,
    events: Vec<KeyBackendEvent>,
}

async fn active_fixture() -> Fixture {
    let repository = KeyCustodyRepository::new(InMemoryStore::new());
    let projection = InMemoryProjection::new();
    let mut events = Vec::new();

    let register = RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("register");
    let registered = repository.register(&register).await.expect("registered");
    apply_events(&projection, &registered.events)
        .await
        .expect("project registration");
    events.extend(registered.events.iter().cloned());

    let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("validate");
    let validated = repository
        .execute(&validate, registered.stream_position)
        .await
        .expect("validated");
    apply_events(&projection, &validated.events)
        .await
        .expect("project validation");
    events.extend(validated.events.iter().cloned());

    Fixture {
        repository,
        projection,
        position: validated.stream_position,
        events,
    }
}

async fn register_backend(fixture: &mut Fixture, key_backend_id: &str) {
    let register = RegisterKeyBackendCommand::new(key_backend_id, tenant_configuration("tenant-a")).expect("register");
    let registered = fixture.repository.register(&register).await.expect("registered");
    apply_events(&fixture.projection, &registered.events)
        .await
        .expect("project registration");
    let validate = ValidateKeyBackendCommand::new(key_backend_id, connected_validation(1)).expect("validate");
    let validated = fixture
        .repository
        .execute(&validate, registered.stream_position)
        .await
        .expect("validated");
    apply_events(&fixture.projection, &validated.events)
        .await
        .expect("project validation");
}

type TestDispatch = RegistrationDispatch<
    InMemoryStore,
    InMemoryProjection,
    RepositoryRegistrationReader<InMemoryStore>,
    FixedMinter,
    TestValidation,
    TestClaims,
>;

fn dispatch(fixture: &Fixture, minter: FixedMinter, validation: TestValidation, claims: TestClaims) -> TestDispatch {
    RegistrationDispatch::new(
        fixture.repository.clone(),
        AdmissionView::new(
            fixture.projection.clone(),
            RepositoryRegistrationReader::new(fixture.repository.clone()),
        ),
        minter,
        validation,
        claims,
    )
}

fn command_id(value: u128) -> CommandId {
    CommandId::from_str(&format!("00000000-0000-0000-0000-{value:012x}")).expect("command id")
}

fn caller(tenant: &str) -> AuthenticatedTenant {
    AuthenticatedTenant::new(TenantId::new(tenant).expect("tenant"))
}

fn key_ref(value: &str) -> KeyRef {
    KeyRef::new(value).expect("key ref")
}

fn bind_request(command: u128) -> BindExternalKeyRequest {
    BindExternalKeyRequest::new(
        command_id(command),
        "backend-1",
        1,
        KeyPurpose::new("purpose-1").expect("purpose"),
        openbao_locator(),
        vec![KeyCapability::EnvelopeWrapping],
    )
    .expect("bind request")
}

fn external_bound_event(key_backend_id: &str, key_ref: &str) -> KeyBackendEvent {
    KeyBackendEvent::from_event(pb::key_backend_event::Event::ExternalKeyBound(Box::new(
        pb::ExternalKeyBound {
            key_backend_id: MessageField::some(pb::KeyBackendId {
                value: key_backend_id.to_string(),
            }),
            key_ref: MessageField::some(pb::KeyRef {
                value: key_ref.to_string(),
            }),
            purpose: MessageField::some(pb::KeyPurpose {
                value: "purpose-1".to_string(),
            }),
            required_capabilities: vec![pb::KeyCapability::EnvelopeWrapping.into()],
            validation: MessageField::some(binding_validation()),
        },
    )))
}

#[test]
fn service_key_ref_minter_is_stable_and_distinct_per_command() {
    let minter = ServiceKeyRefMinter;
    let first = minter.mint(&command_id(1)).expect("first");
    let retry = minter.mint(&command_id(1)).expect("retry");
    let other = minter.mint(&command_id(2)).expect("other");
    assert_eq!(first, retry);
    assert_ne!(first, other);
}

#[tokio::test]
async fn bind_mints_appends_then_projects() {
    let fixture = active_fixture().await;
    let validation = TestValidation::default();
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation.clone(),
        TestClaims::default(),
    );

    let result = dispatch
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect("bind");

    assert!(!result.already_committed);
    assert_eq!(result.key_ref, key_ref("key-ref-1"));
    assert_eq!(
        validation.calls(),
        vec!["validate:backend-1".to_string(), "authenticate".to_string()]
    );
    let projected = fixture
        .projection
        .binding("key-ref-1")
        .await
        .expect("projection read")
        .expect("projected binding");
    assert_eq!(projected.key_backend_id, "backend-1");
    assert_eq!(projected.tenant, "tenant-a");
    let loaded = fixture.repository.load("backend-1").await.expect("load");
    assert!(loaded.state.binding("key-ref-1").is_some());
}

#[tokio::test]
async fn wrong_tenant_is_rejected_before_validation() {
    let fixture = active_fixture().await;
    let validation = TestValidation::default();
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation.clone(),
        TestClaims::default(),
    );

    let error = dispatch
        .bind_external_key(&caller("tenant-b"), bind_request(1))
        .await
        .expect_err("wrong tenant");

    assert!(matches!(error, BindExternalKeyError::NotOwner));
    assert!(validation.calls().is_empty());
}

#[tokio::test]
async fn stale_registration_revision_is_rejected_before_validation() {
    let fixture = active_fixture().await;
    let validation = TestValidation::default();
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation.clone(),
        TestClaims::default(),
    );
    let mut request = bind_request(1);
    request.expected_revision = 2;

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), request)
        .await
        .expect_err("stale revision");

    assert!(matches!(
        error,
        BindExternalKeyError::RevisionMismatch { expected: 2, actual: 1 }
    ));
    assert!(validation.calls().is_empty());
}

#[tokio::test]
async fn committed_pause_denies_before_provider_validation_even_with_stale_projection() {
    let fixture = active_fixture().await;
    let pause = PauseKeyBackendCommand::new("backend-1").expect("pause");
    fixture
        .repository
        .execute(&pause, fixture.position)
        .await
        .expect("pause commits");
    // Deliberately leave the projection showing ENABLED.
    let validation = TestValidation::default();
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation.clone(),
        TestClaims::default(),
    );

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect_err("paused");

    assert!(matches!(error, BindExternalKeyError::Paused));
    assert!(validation.calls().is_empty());
}

#[tokio::test]
async fn validation_failure_does_not_append_or_project() {
    let fixture = active_fixture().await;
    let validation = TestValidation {
        fail_validate: true,
        ..TestValidation::default()
    };
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation,
        TestClaims::default(),
    );

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect_err("validation fails");

    assert!(matches!(
        error,
        BindExternalKeyError::Validation(TestValidationError::Failed)
    ));
    let loaded = fixture.repository.load("backend-1").await.expect("load");
    assert_eq!(loaded.position, Some(fixture.position));
    assert!(loaded.state.binding("key-ref-1").is_none());
    assert!(
        fixture
            .projection
            .binding("key-ref-1")
            .await
            .expect("projection read")
            .is_none()
    );
}

#[tokio::test]
async fn receipt_authentication_failure_does_not_append() {
    let fixture = active_fixture().await;
    let validation = TestValidation {
        fail_authenticate: true,
        ..TestValidation::default()
    };
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation,
        TestClaims::default(),
    );

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect_err("receipt rejected");

    assert!(matches!(
        error,
        BindExternalKeyError::Validation(TestValidationError::Receipt)
    ));
    let loaded = fixture.repository.load("backend-1").await.expect("load");
    assert_eq!(loaded.position, Some(fixture.position));
    assert!(loaded.state.binding("key-ref-1").is_none());
}

#[tokio::test]
async fn unsupported_capability_does_not_append() {
    let fixture = active_fixture().await;
    let validation = TestValidation {
        capabilities: Vec::new(),
        ..TestValidation::default()
    };
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation,
        TestClaims::default(),
    );

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect_err("capability missing");

    assert!(matches!(error, BindExternalKeyError::UnsupportedCapability));
    let loaded = fixture.repository.load("backend-1").await.expect("load");
    assert_eq!(loaded.position, Some(fixture.position));
}

#[tokio::test]
async fn non_active_provider_key_state_does_not_append() {
    let fixture = active_fixture().await;
    let validation = TestValidation {
        state: KeyState::Disabled,
        ..TestValidation::default()
    };
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation,
        TestClaims::default(),
    );

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect_err("key state denies bind");

    assert!(matches!(error, BindExternalKeyError::KeyState));
    let loaded = fixture.repository.load("backend-1").await.expect("load");
    assert_eq!(loaded.position, Some(fixture.position));
}

#[tokio::test]
async fn an_existing_global_route_is_rejected_before_validation_or_append() {
    let mut fixture = active_fixture().await;
    register_backend(&mut fixture, "backend-2").await;
    // Simulate a route that predates the claim store: it exists in the derived
    // index but not in backend-1's authoritative stream.
    fixture
        .projection
        .apply(&external_bound_event("backend-2", "key-ref-1"))
        .await
        .expect("seed conflicting route");
    let validation = TestValidation::default();
    let dispatch = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        validation.clone(),
        TestClaims::default(),
    );

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect_err("route already exists");

    assert!(matches!(error, BindExternalKeyError::KeyRefAlreadyBound));
    assert!(validation.calls().is_empty());
    let loaded = fixture.repository.load("backend-1").await.expect("load");
    assert_eq!(loaded.position, Some(fixture.position));
    assert!(loaded.state.binding("key-ref-1").is_none());
}

#[derive(Clone)]
struct ConflictProjection {
    inner: InMemoryProjection,
    conflict: KeyBackendEvent,
}

impl KeyCustodyProjection for ConflictProjection {
    type Error = InMemoryProjectionError;

    async fn apply(&self, event: &KeyBackendEvent) -> Result<(), Self::Error> {
        self.inner.apply(&self.conflict).await?;
        self.inner.apply(event).await
    }

    async fn registration(
        &self,
        key_backend_id: &str,
    ) -> Result<Option<crate::projection::ProjectedRegistration>, Self::Error> {
        self.inner.registration(key_backend_id).await
    }

    async fn binding(&self, key_ref: &str) -> Result<Option<ProjectedBinding>, Self::Error> {
        self.inner.binding(key_ref).await
    }

    async fn observe_key_state(
        &self,
        key_ref: &str,
        observation: ProjectedKeyStateObservation,
    ) -> Result<(), Self::Error> {
        self.inner.observe_key_state(key_ref, observation).await
    }
}

#[tokio::test]
async fn a_projection_conflict_after_append_preserves_the_original_route() {
    let mut fixture = active_fixture().await;
    register_backend(&mut fixture, "backend-2").await;
    let conflict_projection = ConflictProjection {
        inner: fixture.projection.clone(),
        conflict: external_bound_event("backend-1", "key-ref-1"),
    };
    let dispatch = RegistrationDispatch::new(
        fixture.repository.clone(),
        AdmissionView::new(
            conflict_projection.clone(),
            RepositoryRegistrationReader::new(fixture.repository.clone()),
        ),
        FixedMinter(key_ref("key-ref-1")),
        TestValidation::default(),
        TestClaims::default(),
    );
    let mut request = bind_request(1);
    request.key_backend_id = "backend-2".to_string();

    let error = dispatch
        .bind_external_key(&caller("tenant-a"), request)
        .await
        .expect_err("projection conflict");

    match error {
        BindExternalKeyError::ProjectionConflict { committed } => {
            assert_eq!(committed.key_backend_id, "backend-2");
        }
        other => panic!("expected projection conflict, got {other:?}"),
    }
    // The append is durable even though the derived index refused to replace
    // the original route.
    let loaded = fixture.repository.load("backend-2").await.expect("load");
    assert!(loaded.state.binding("key-ref-1").is_some());
    let projected = conflict_projection
        .binding("key-ref-1")
        .await
        .expect("projection read")
        .expect("original route");
    assert_eq!(projected.key_backend_id, "backend-1");
}

#[tokio::test]
async fn a_retry_after_append_repairs_projection_without_a_second_event() {
    let fixture = active_fixture().await;
    let claims = TestClaims::default();
    let first = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        TestValidation::default(),
        claims.clone(),
    );
    let committed = first
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect("first bind");

    // Rebuild the derived index only up to the registration events, as if the
    // process stopped after the append but before projection.
    let repair_projection = InMemoryProjection::new();
    for event in &fixture.events {
        repair_projection.apply(event).await.expect("replay registration");
    }
    let validation = TestValidation::default();
    let retry = RegistrationDispatch::new(
        fixture.repository.clone(),
        AdmissionView::new(
            repair_projection.clone(),
            RepositoryRegistrationReader::new(fixture.repository.clone()),
        ),
        FixedMinter(key_ref("key-ref-1")),
        validation.clone(),
        claims,
    );

    let replayed = retry
        .bind_external_key(&caller("tenant-a"), bind_request(1))
        .await
        .expect("retry repairs projection");

    assert!(replayed.already_committed);
    assert_eq!(replayed.stream_position, committed.stream_position);
    assert!(validation.calls().is_empty());
    assert!(
        repair_projection
            .binding("key-ref-1")
            .await
            .expect("projection read")
            .is_some()
    );
}

#[tokio::test]
async fn concurrent_duplicate_key_refs_commit_only_one_backend() {
    let mut fixture = active_fixture().await;
    register_backend(&mut fixture, "backend-2").await;
    let claims = TestClaims::default();
    let first = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        TestValidation::default(),
        claims.clone(),
    );
    let second = dispatch(
        &fixture,
        FixedMinter(key_ref("key-ref-1")),
        TestValidation::default(),
        claims,
    );
    let mut second_request = bind_request(2);
    second_request.key_backend_id = "backend-2".to_string();

    let first_caller = caller("tenant-a");
    let second_caller = caller("tenant-a");
    let first_request = bind_request(1);
    let (first_result, second_result) = tokio::join!(
        first.bind_external_key(&first_caller, first_request),
        second.bind_external_key(&second_caller, second_request)
    );

    assert!(matches!(
        (&first_result, &second_result),
        (Ok(_), Err(BindExternalKeyError::KeyRefClaimConflict))
            | (Err(BindExternalKeyError::KeyRefClaimConflict), Ok(_))
    ));
    let first_bound = fixture
        .repository
        .load("backend-1")
        .await
        .expect("load first")
        .state
        .binding("key-ref-1")
        .is_some();
    let second_bound = fixture
        .repository
        .load("backend-2")
        .await
        .expect("load second")
        .state
        .binding("key-ref-1")
        .is_some();
    assert_ne!(first_bound, second_bound);
}

#[tokio::test]
async fn kv_claims_allow_only_one_concurrent_claimant() {
    use async_nats::jetstream::kv;
    use trogon_decider_nats::ensure_bucket;
    use trogon_nats::test_support::JetStreamTestServer;

    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = ensure_bucket(
        &js,
        kv::Config {
            bucket: "key_ref_claims_test".to_string(),
            history: 1,
            ..Default::default()
        },
    )
    .await
    .expect("claims bucket");
    let claims = KvKeyRefClaims::new(bucket);
    let owner = VerifiedRegistrationOwner {
        tenant: TenantId::new("tenant-a").expect("tenant"),
        key_backend_id: "backend-1".to_string(),
        revision: 1,
    };
    let first_claim = KeyRefClaim::from_request(&owner, &bind_request(1));
    let second_claim = KeyRefClaim::from_request(&owner, &bind_request(2));
    let key_ref = key_ref("key-ref-1");

    let (first, second) = tokio::join!(
        claims.claim(&key_ref, &first_claim),
        claims.claim(&key_ref, &second_claim)
    );
    let first = first.expect("first claim");
    let second = second.expect("second claim");

    assert_ne!(first, second);
    let winner = if first { &first_claim } else { &second_claim };
    assert!(claims.claim(&key_ref, winner).await.expect("idempotent replay"));
}
