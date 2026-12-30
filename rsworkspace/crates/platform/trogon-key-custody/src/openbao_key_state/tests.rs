use super::*;
use crate::commands::{
    BindExternalKeyCommand, PauseKeyBackendCommand, RegisterKeyBackendCommand, RetireKeyBackendCommand,
    ValidateKeyBackendCommand,
};
use crate::openbao_binding_validation::{
    BindingLocatorRecord, InMemoryProtectedBindingRecords, ProtectedBindingRecordKey, RECORD_SCHEMA_VERSION,
};
use crate::repository::apply_events;
use crate::test_support::{
    binding_validation, connected_validation, openbao_access, openbao_locator, tenant_configuration,
};
use crate::{InMemoryProjection, KeyCustodyRepository, RepositoryRegistrationReader, StaticOpenBaoToken};
use buffa::{Message as _, MessageField};
use serde_json::json;
use std::sync::{Arc, Mutex};
use trogon_decider_runtime::InMemoryStore;
use trogon_key_management_openbao::no_redirect_client;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY_REF: &str = "key-ref-1";
const KEY_PATH: &str = "customer-key";

#[derive(Clone, Debug, Default)]
struct ManualTime {
    now: Arc<Mutex<Option<ObservedAt>>>,
}

impl ManualTime {
    fn set(&self, seconds: i64) {
        *self.now.lock().expect("clock") = ObservedAt::new(seconds, 0);
    }
}

impl ObservationTime for ManualTime {
    fn observed_at(&self) -> Option<ObservedAt> {
        *self.now.lock().expect("clock")
    }
}

struct Fixture {
    repository: KeyCustodyRepository<InMemoryStore>,
    projection: InMemoryProjection,
    records: InMemoryProtectedBindingRecords,
    clock: ManualTime,
    key_ref: KeyRef,
}

async fn fixture(endpoint: &str) -> Fixture {
    let repository = KeyCustodyRepository::new(InMemoryStore::new());
    let projection = InMemoryProjection::new();
    let mut access = openbao_access();
    if let Some(pb::key_backend_access::Provider::OpenBaoTransit(openbao)) = access.provider.as_mut() {
        openbao.endpoint = MessageField::some(pb::OpenBaoEndpoint {
            base_url: endpoint.to_string(),
        });
        openbao.namespace = MessageField::some(pb::OpenBaoNamespace {
            value: "ns-1".to_string(),
        });
    }
    let mut configuration = tenant_configuration("tenant-a");
    configuration.access = MessageField::some(access);
    let register = RegisterKeyBackendCommand::new("backend-1", configuration).expect("register");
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

    let key_ref = KeyRef::new(KEY_REF).expect("key ref");
    let locator = openbao_locator();
    let bind = BindExternalKeyCommand::new(
        "backend-1",
        KEY_REF,
        "purpose-1",
        locator.clone(),
        vec![pb::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("bind");
    let bound = repository
        .execute(&bind, validated.stream_position())
        .await
        .expect("bound");
    apply_events(&projection, bound.events())
        .await
        .expect("project binding");

    let records = InMemoryProtectedBindingRecords::default();
    write_locator(&records, &key_ref, &locator, "tenant-a").await;
    Fixture {
        repository,
        projection,
        records,
        clock: ManualTime::default(),
        key_ref,
    }
}

async fn write_locator(
    records: &InMemoryProtectedBindingRecords,
    key_ref: &KeyRef,
    locator: &pb::ProviderKeyLocator,
    tenant: &str,
) {
    let record = BindingLocatorRecord {
        schema_version: RECORD_SCHEMA_VERSION,
        key_ref: key_ref.as_str().to_string(),
        key_backend_id: "backend-1".to_string(),
        tenant: tenant.to_string(),
        purpose: "purpose-1".to_string(),
        locator: locator.encode_to_vec(),
    };
    records
        .create(
            &ProtectedBindingRecordKey::binding_locator(key_ref),
            serde_json::to_vec(&record).expect("locator json"),
        )
        .await
        .expect("locator record");
}

async fn bind_additional_key(fixture: &Fixture, key_ref: &str) {
    let position = fixture
        .repository
        .load("backend-1")
        .await
        .expect("load")
        .position
        .expect("position");
    let bind = BindExternalKeyCommand::new(
        "backend-1",
        key_ref,
        "purpose-1",
        openbao_locator(),
        vec![pb::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("bind");
    let bound = fixture.repository.execute(&bind, position).await.expect("bound");
    apply_events(&fixture.projection, bound.events())
        .await
        .expect("project binding");
    let key_ref = KeyRef::new(key_ref).expect("key ref");
    write_locator(&fixture.records, &key_ref, &openbao_locator(), "tenant-a").await;
}

type TestObserver = OpenBaoKeyStateObserver<
    KeyCustodyRepository<InMemoryStore>,
    InMemoryProjection,
    RepositoryRegistrationReader<InMemoryStore>,
    InMemoryProtectedBindingRecords,
    reqwest::Client,
    StaticOpenBaoToken,
    ManualTime,
>;

fn observer(fixture: &Fixture) -> TestObserver {
    OpenBaoKeyStateObserver::new(
        fixture.repository.clone(),
        fixture.projection.clone(),
        RepositoryRegistrationReader::new(fixture.repository.clone()),
        fixture.records.clone(),
        no_redirect_client().expect("http client"),
        StaticOpenBaoToken::new("fixture-token"),
        Duration::from_secs(2),
    )
    .with_clock(fixture.clock.clone())
}

fn metadata(data: serde_json::Value) -> serde_json::Value {
    json!({ "data": data })
}

fn active_metadata() -> serde_json::Value {
    metadata(json!({
        "name": KEY_PATH,
        "type": "aes256-gcm96",
        "supports_encryption": true,
        "supports_decryption": true,
        "derived": false,
        "latest_version": 1,
        "min_decryption_version": 1,
        "min_encryption_version": 0,
        "soft_deleted": false
    }))
}

async fn mount_metadata(server: &MockServer, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/v1/transit/keys/customer-key"))
        .and(header("X-Vault-Token", "fixture-token"))
        .and(header("X-Vault-Namespace", "ns-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn projected_state(fixture: &Fixture) -> ProjectedKeyState {
    fixture
        .projection
        .binding(KEY_REF)
        .await
        .expect("binding")
        .expect("present")
        .state
}

#[tokio::test]
async fn observes_active_key_metadata() {
    let server = MockServer::start().await;
    mount_metadata(&server, active_metadata()).await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);

    let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

    assert_eq!(report.state, ProjectedKeyState::Active);
    assert_eq!(report.observed_at, ObservedAt::new(10, 0).expect("time"));
    assert_eq!(report.key_backend_id, "backend-1");
    assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
}

#[tokio::test]
async fn a_soft_deleted_key_is_a_veto_that_stale_and_tied_observations_cannot_release() {
    let server = MockServer::start().await;
    let mut deleted = active_metadata();
    deleted["data"]["soft_deleted"] = json!(true);
    mount_metadata(&server, deleted).await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);
    let report = observer(&fixture).observe(&fixture.key_ref).await.expect("soft delete");
    assert_eq!(report.state, ProjectedKeyState::Disabled);

    server.reset().await;
    mount_metadata(&server, active_metadata()).await;

    fixture.clock.set(9);
    observer(&fixture).observe(&fixture.key_ref).await.expect("stale");
    assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Disabled);

    fixture.clock.set(10);
    observer(&fixture).observe(&fixture.key_ref).await.expect("tied");
    assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Disabled);

    fixture.clock.set(11);
    let report = observer(&fixture).observe(&fixture.key_ref).await.expect("newer");
    assert_eq!(report.state, ProjectedKeyState::Active);
    assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
}

#[tokio::test]
async fn a_missing_key_is_observed_as_destroyed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/transit/keys/customer-key"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);

    let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

    assert_eq!(report.state, ProjectedKeyState::Destroyed);
}

#[tokio::test]
async fn revoked_access_is_observed_as_a_reversible_veto() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/transit/keys/customer-key"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);

    let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

    assert_eq!(report.state, ProjectedKeyState::Disabled);
}

#[tokio::test]
async fn a_key_that_cannot_encrypt_is_observed_as_decrypt_only() {
    for data in [
        json!({
            "name": KEY_PATH,
            "type": "aes256-gcm96",
            "supports_encryption": false,
            "supports_decryption": true,
            "latest_version": 1,
            "min_decryption_version": 1,
            "min_encryption_version": 0
        }),
        json!({
            "name": KEY_PATH,
            "type": "aes256-gcm96",
            "supports_encryption": true,
            "supports_decryption": true,
            "latest_version": 1,
            "min_decryption_version": 1,
            "min_encryption_version": 2
        }),
    ] {
        let server = MockServer::start().await;
        mount_metadata(&server, metadata(data)).await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);

        let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

        assert_eq!(report.state, ProjectedKeyState::DecryptOnly);
    }
}

#[tokio::test]
async fn a_key_that_cannot_decrypt_fails_closed() {
    let server = MockServer::start().await;
    mount_metadata(
        &server,
        metadata(json!({
            "name": KEY_PATH,
            "type": "aes256-gcm96",
            "supports_encryption": true,
            "supports_decryption": true,
            "latest_version": 1,
            "min_decryption_version": 2,
            "min_encryption_version": 0
        })),
    )
    .await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);

    let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

    assert_eq!(report.state, ProjectedKeyState::Disabled);
}

#[tokio::test]
async fn provider_failures_do_not_record_an_observation() {
    for (status, expected) in [
        (503, KeyOperationError::ProviderUnavailable),
        (429, KeyOperationError::ProviderThrottled),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/transit/keys/customer-key"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let fixture = fixture(&server.uri()).await;
        fixture.clock.set(10);

        let error = observer(&fixture)
            .observe(&fixture.key_ref)
            .await
            .expect_err("provider failure");

        assert!(matches!(
            error,
            OpenBaoKeyStateObservationError::Provider(actual) if actual == expected
        ));
        assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
    }
}

#[tokio::test]
async fn invalid_metadata_does_not_record_an_observation() {
    let server = MockServer::start().await;
    let mut body = active_metadata();
    body["data"]["name"] = json!("other-key");
    mount_metadata(&server, body).await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);

    let error = observer(&fixture)
        .observe(&fixture.key_ref)
        .await
        .expect_err("invalid metadata");

    assert!(matches!(error, OpenBaoKeyStateObservationError::InvalidMetadata));
    assert_eq!(projected_state(&fixture).await, ProjectedKeyState::Active);
}

#[tokio::test]
async fn a_paused_registration_is_not_polled() {
    let server = MockServer::start().await;
    let fixture = fixture(&server.uri()).await;
    let position = fixture
        .repository
        .load("backend-1")
        .await
        .expect("load")
        .position
        .expect("position");
    let pause = PauseKeyBackendCommand::new("backend-1").expect("pause");
    let paused = fixture.repository.execute(&pause, position).await.expect("paused");
    apply_events(&fixture.projection, paused.events())
        .await
        .expect("project pause");
    fixture.clock.set(10);

    let error = observer(&fixture).observe(&fixture.key_ref).await.expect_err("paused");

    assert!(matches!(error, OpenBaoKeyStateObservationError::Paused));
    assert!(server.received_requests().await.expect("requests").is_empty());
}

#[tokio::test]
async fn a_retired_registration_is_not_polled() {
    let server = MockServer::start().await;
    let fixture = fixture(&server.uri()).await;
    let position = fixture
        .repository
        .load("backend-1")
        .await
        .expect("load")
        .position
        .expect("position");
    let retire = RetireKeyBackendCommand::new("backend-1").expect("retire");
    let retired = fixture.repository.execute(&retire, position).await.expect("retired");
    apply_events(&fixture.projection, retired.events())
        .await
        .expect("project retirement");
    fixture.clock.set(10);

    let error = observer(&fixture).observe(&fixture.key_ref).await.expect_err("retired");

    assert!(matches!(error, OpenBaoKeyStateObservationError::NotActive));
    assert!(server.received_requests().await.expect("requests").is_empty());
}

#[tokio::test]
async fn an_unbound_key_ref_is_refused_without_a_provider_call() {
    let server = MockServer::start().await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);
    let missing = KeyRef::new("missing").expect("key ref");

    let error = observer(&fixture).observe(&missing).await.expect_err("missing");

    assert!(matches!(error, OpenBaoKeyStateObservationError::NotCommitted));
    assert!(server.received_requests().await.expect("requests").is_empty());
}

#[tokio::test]
async fn a_locator_record_that_does_not_match_the_committed_binding_is_refused() {
    let server = MockServer::start().await;
    let mut fixture = fixture(&server.uri()).await;
    let records = InMemoryProtectedBindingRecords::default();
    write_locator(&records, &fixture.key_ref, &openbao_locator(), "tenant-b").await;
    fixture.records = records;
    fixture.clock.set(10);

    let error = observer(&fixture)
        .observe(&fixture.key_ref)
        .await
        .expect_err("locator mismatch");

    assert!(matches!(error, OpenBaoKeyStateObservationError::LocatorMismatch));
    assert!(server.received_requests().await.expect("requests").is_empty());
}

#[tokio::test]
async fn observation_uses_the_registered_base_path_and_namespace() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/proxy/team%20bao/v1/transit/keys/customer-key"))
        .and(header("X-Vault-Token", "fixture-token"))
        .and(header("X-Vault-Namespace", "ns-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(active_metadata()))
        .expect(1)
        .mount(&server)
        .await;
    let fixture = fixture(&format!("{}/proxy/team%20bao", server.uri())).await;
    fixture.clock.set(10);

    let report = observer(&fixture).observe(&fixture.key_ref).await.expect("observe");

    assert_eq!(report.state, ProjectedKeyState::Active);
}

#[derive(Clone)]
struct AdvanceOnExecute {
    inner: reqwest::Client,
    clock: ManualTime,
    to: i64,
}

impl ExecuteHttp for AdvanceOnExecute {
    type Error = reqwest::Error;

    async fn execute(&self, request: reqwest::Request) -> Result<reqwest::Response, Self::Error> {
        self.clock.set(self.to);
        self.inner.execute(request).await
    }
}

#[tokio::test]
async fn the_observation_timestamp_is_sampled_before_provider_io() {
    let server = MockServer::start().await;
    mount_metadata(&server, active_metadata()).await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(5);
    let observer = OpenBaoKeyStateObserver::new(
        fixture.repository.clone(),
        fixture.projection.clone(),
        RepositoryRegistrationReader::new(fixture.repository.clone()),
        fixture.records.clone(),
        AdvanceOnExecute {
            inner: no_redirect_client().expect("client"),
            clock: fixture.clock.clone(),
            to: 50,
        },
        StaticOpenBaoToken::new("fixture-token"),
        Duration::from_secs(2),
    )
    .with_clock(fixture.clock.clone());

    let report = observer.observe(&fixture.key_ref).await.expect("observe");

    assert_eq!(report.observed_at, ObservedAt::new(5, 0).expect("time"));
    assert_eq!(fixture.clock.observed_at(), ObservedAt::new(50, 0));
}

#[test]
fn a_schedule_requires_at_least_one_key_per_pass() {
    assert!(KeyStateObservationSchedule::new(0).is_err());
    assert_eq!(
        KeyStateObservationSchedule::new(3)
            .expect("schedule")
            .max_keys_per_pass(),
        3
    );
}

#[tokio::test]
async fn a_batch_observes_only_its_bound_and_defers_the_rest() {
    let server = MockServer::start().await;
    mount_metadata(&server, active_metadata()).await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);
    let schedule = KeyStateObservationSchedule::new(2).expect("schedule");
    let key_refs = vec![
        fixture.key_ref.clone(),
        fixture.key_ref.clone(),
        fixture.key_ref.clone(),
    ];

    let pass = observer(&fixture).observe_batch(key_refs, schedule, None).await;

    assert_eq!(pass.attempted, 2);
    assert_eq!(pass.deferred, 1);
    assert_eq!(pass.resume_after, Some(fixture.key_ref.clone()));
    assert_eq!(pass.observed.len(), 2);
    assert!(pass.failures.is_empty());
    assert_eq!(server.received_requests().await.expect("requests").len(), 2);
}

#[tokio::test]
async fn a_batch_continues_after_a_key_failure() {
    let server = MockServer::start().await;
    mount_metadata(&server, active_metadata()).await;
    let fixture = fixture(&server.uri()).await;
    fixture.clock.set(10);
    let missing = KeyRef::new("missing").expect("key ref");
    let schedule = KeyStateObservationSchedule::new(2).expect("schedule");

    let pass = observer(&fixture)
        .observe_batch(vec![missing.clone(), fixture.key_ref.clone()], schedule, None)
        .await;

    assert_eq!(pass.attempted, 2);
    assert_eq!(pass.deferred, 0);
    assert_eq!(pass.observed.len(), 1);
    assert_eq!(pass.failures.len(), 1);
    assert_eq!(pass.failures[0].key_ref, missing);
    assert!(matches!(
        pass.failures[0].error,
        OpenBaoKeyStateObservationError::NotCommitted
    ));
    assert_eq!(server.received_requests().await.expect("requests").len(), 1);
}

#[tokio::test]
async fn a_batch_resumes_after_the_last_attempted_key() {
    let server = MockServer::start().await;
    mount_metadata(&server, active_metadata()).await;
    let fixture = fixture(&server.uri()).await;
    bind_additional_key(&fixture, "key-ref-2").await;
    bind_additional_key(&fixture, "key-ref-3").await;
    fixture.clock.set(10);
    let schedule = KeyStateObservationSchedule::new(2).expect("schedule");
    let key_refs = vec![
        KeyRef::new("key-ref-1").expect("key ref"),
        KeyRef::new("key-ref-2").expect("key ref"),
        KeyRef::new("key-ref-3").expect("key ref"),
    ];

    let first = observer(&fixture).observe_batch(key_refs.clone(), schedule, None).await;

    assert_eq!(first.attempted, 2);
    assert_eq!(first.deferred, 1);
    assert_eq!(first.resume_after, Some(KeyRef::new("key-ref-2").expect("key ref")));
    assert_eq!(first.observed.len(), 2);

    let second = observer(&fixture)
        .observe_batch(key_refs, schedule, first.resume_after.as_ref())
        .await;

    assert_eq!(second.attempted, 1);
    assert_eq!(second.deferred, 0);
    assert_eq!(second.resume_after, None);
    assert_eq!(second.observed.len(), 1);
    assert_eq!(second.observed[0].key_ref, KeyRef::new("key-ref-3").expect("key ref"));
    assert_eq!(server.received_requests().await.expect("requests").len(), 3);
}
