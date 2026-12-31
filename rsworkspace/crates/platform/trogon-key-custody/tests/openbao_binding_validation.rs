#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::convert::Infallible;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::MessageField;
use serde_json::json;
use testcontainers_modules::testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_decider_nats::ensure_bucket;
use trogon_decider_runtime::{CommandId, InMemoryStore};
use trogon_key_management::{KeyCapability, KeyPurpose, KeyRef, KeyState, TenantId};
use trogon_key_management_openbao::{ClientIdentity, MountError, no_redirect_client};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_nats::test_support::{published_port, start_tied};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use trogon_key_custody::openbao_binding_validation::{
    OpenBaoAuthTransport, OpenBaoRegistrationTokenError, OpenBaoRegistrationTokenSource, OpenBaoTokenScope,
    PreflightError, StaticJwtCredential,
};
use trogon_key_custody::registration_dispatch::{
    AuthenticatedTenant, BindExternalKeyError, BindExternalKeyRequest, BindingValidation, BindingValidationRequest,
    KeyRefClaim, KeyRefClaims, RegistrationDispatch, ServiceKeyRefMinter,
};
use trogon_key_custody::test_support::{connected_validation, openbao_access, openbao_locator, tenant_configuration};
use trogon_key_custody::{
    AdmissionView, BindExternalKeyCommand, InMemoryProjection, InMemoryProtectedBindingRecords, KeyCustodyRepository,
    KvProtectedBindingRecords, KvProtectedBindingRecordsError, OpenBaoBindingValidation, OpenBaoBindingValidationError,
    OpenBaoTokenSource, PauseKeyBackendCommand, ProtectedBindingRecordKey, ProtectedBindingRecords,
    RegisterKeyBackendCommand, RepositoryRegistrationReader, StaticOpenBaoToken, ValidateKeyBackendCommand,
    apply_events,
};

type TestAdmission = AdmissionView<InMemoryProjection, RepositoryRegistrationReader<InMemoryStore>>;
type TestValidator = OpenBaoBindingValidation<
    KeyCustodyRepository<InMemoryStore>,
    TestAdmission,
    reqwest::Client,
    StaticOpenBaoToken,
    InMemoryProtectedBindingRecords,
>;

struct Fixture {
    repository: KeyCustodyRepository<InMemoryStore>,
    admission: TestAdmission,
}

async fn active_fixture(endpoint: &str) -> Fixture {
    let repository = KeyCustodyRepository::new(InMemoryStore::new());
    let projection = InMemoryProjection::new();

    let mut access = openbao_access();
    if let Some(pb::key_backend_access::Provider::OpenBaoTransit(openbao)) = access.provider.as_mut() {
        openbao.endpoint = MessageField::some(pb::OpenBaoEndpoint {
            base_url: endpoint.to_string(),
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

    let admission = AdmissionView::new(projection, RepositoryRegistrationReader::new(repository.clone()));
    Fixture { repository, admission }
}

fn validator(fixture: &Fixture, records: InMemoryProtectedBindingRecords) -> TestValidator {
    OpenBaoBindingValidation::new(
        fixture.repository.clone(),
        fixture.admission.clone(),
        no_redirect_client().expect("http client"),
        StaticOpenBaoToken::new("fixture-token"),
        Duration::from_secs(2),
        records,
    )
}

fn tenant() -> TenantId {
    TenantId::new("tenant-a").expect("tenant")
}

fn purpose() -> KeyPurpose {
    KeyPurpose::new("purpose-1").expect("purpose")
}

fn validation_request<'a>(
    key_ref: &'a KeyRef,
    tenant: &'a TenantId,
    purpose: &'a KeyPurpose,
    locator: &'a pb::ProviderKeyLocator,
) -> BindingValidationRequest<'a> {
    BindingValidationRequest {
        key_ref,
        key_backend_id: "backend-1",
        registration_revision: 1,
        tenant,
        purpose,
        locator,
        required_capabilities: &[KeyCapability::EnvelopeWrapping],
    }
}

#[derive(Clone)]
struct FixtureTransport {
    client: reqwest::Client,
}

impl FixtureTransport {
    fn new() -> Self {
        Self {
            client: no_redirect_client().expect("http client"),
        }
    }
}

impl OpenBaoAuthTransport for FixtureTransport {
    type Http = reqwest::Client;
    type Error = Infallible;

    async fn transport(
        &self,
        _access: &pb::OpenBaoTransitAccess,
        identity: Option<ClientIdentity>,
    ) -> Result<Self::Http, Self::Error> {
        let _ = identity;
        Ok(self.client.clone())
    }
}

fn access_with_method(endpoint: &str, method: pb::open_bao_authentication::Method) -> pb::OpenBaoTransitAccess {
    let access = openbao_access();
    let mut openbao = match access.provider {
        Some(pb::key_backend_access::Provider::OpenBaoTransit(openbao)) => *openbao,
        _ => panic!("OpenBao fixture access"),
    };
    openbao.endpoint = MessageField::some(pb::OpenBaoEndpoint {
        base_url: endpoint.to_string(),
    });
    openbao.authentication = MessageField::some(pb::OpenBaoAuthentication { method: Some(method) });
    openbao
}

fn jwt_method() -> pb::open_bao_authentication::Method {
    pb::open_bao_authentication::Method::Jwt(Box::new(pb::OpenBaoJwtAuthentication {
        role: MessageField::some(pb::OpenBaoAuthRole {
            value: "key-custody".to_string(),
        }),
    }))
}

#[derive(Default)]
struct ChallengeState {
    plaintext: Mutex<Option<String>>,
    associated_data: Mutex<Vec<String>>,
}

struct EncryptChallenge(Arc<ChallengeState>);

impl Respond for EncryptChallenge {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("encrypt json");
        *self.0.plaintext.lock().expect("plaintext") = body["plaintext"].as_str().map(str::to_owned);
        self.0
            .associated_data
            .lock()
            .expect("associated data")
            .push(body["associated_data"].as_str().expect("aad").to_owned());
        ResponseTemplate::new(200).set_body_json(json!({"data": {"ciphertext": "vault:v1:challenge"}}))
    }
}

struct DecryptChallenge(Arc<ChallengeState>);

impl Respond for DecryptChallenge {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("decrypt json");
        self.0
            .associated_data
            .lock()
            .expect("associated data")
            .push(body["associated_data"].as_str().expect("aad").to_owned());
        match self.0.plaintext.lock().expect("plaintext").clone() {
            Some(plaintext) => ResponseTemplate::new(200).set_body_json(json!({"data": {"plaintext": plaintext}})),
            None => ResponseTemplate::new(400),
        }
    }
}

async fn mount_successful_validation(
    server: &MockServer,
    challenge: Arc<ChallengeState>,
    cluster_id: &str,
    prefix: &str,
) {
    Mock::given(method("GET"))
        .and(path(format!("{prefix}/v1/sys/health")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "2.6.2",
            "cluster_id": cluster_id,
            "cluster_name": "fixture",
            "sealed": false,
            "standby": false
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{prefix}/v1/transit/config/keys")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"disable_upsert": true}})))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{prefix}/v1/transit/keys/customer-key")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "name": "customer-key",
                "type": "aes256-gcm96",
                "supports_encryption": true,
                "supports_decryption": true,
                "derived": false,
                "exportable": false,
                "latest_version": 1
            }
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{prefix}/v1/transit/encrypt/customer-key")))
        .respond_with(EncryptChallenge(challenge.clone()))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{prefix}/v1/transit/decrypt/customer-key")))
        .respond_with(DecryptChallenge(challenge))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn retains_the_registered_base_path_for_every_provider_request() {
    for path in ["/proxy/team%20bao", "/proxy/team%20bao/"] {
        let server = MockServer::start().await;
        mount_successful_validation(
            &server,
            Arc::new(ChallengeState::default()),
            "cluster-1",
            "/proxy/team%20bao",
        )
        .await;
        let fixture = active_fixture(&format!("{}{path}", server.uri())).await;
        let validator = validator(&fixture, InMemoryProtectedBindingRecords::default());
        let key_ref = KeyRef::new("key-ref-1").expect("key ref");
        validator
            .validate(&validation_request(&key_ref, &tenant(), &purpose(), &openbao_locator()))
            .await
            .expect("validation through the registered base path");
    }
}

#[tokio::test]
async fn validates_authenticates_and_reads_back_only_for_the_owner() {
    let server = MockServer::start().await;
    let challenge = Arc::new(ChallengeState::default());
    mount_successful_validation(&server, challenge.clone(), "cluster-1", "").await;
    let fixture = active_fixture(&server.uri()).await;
    let records = InMemoryProtectedBindingRecords::default();
    let validator = validator(&fixture, records.clone());
    let key_ref = KeyRef::new("key-ref-1").expect("key ref");
    let locator = openbao_locator();
    let tenant = tenant();
    let purpose = purpose();
    let request = validation_request(&key_ref, &tenant, &purpose, &locator);

    let receipt = validator.validate(&request).await.expect("validation");
    assert!(receipt.validation_id.starts_with("kbv1_"));
    let authenticated = validator
        .authenticate(&receipt, &request)
        .await
        .expect("authenticated receipt");
    assert_eq!(authenticated.receipt(), &receipt);
    assert_eq!(authenticated.key_state(), KeyState::Active);
    assert_eq!(authenticated.capabilities(), &[KeyCapability::EnvelopeWrapping]);

    let associated_data = challenge.associated_data.lock().expect("associated data").clone();
    assert_eq!(associated_data.len(), 2);
    assert_eq!(associated_data[0], associated_data[1]);
    assert!(!associated_data[0].is_empty());

    let owner = AuthenticatedTenant::new(tenant);
    assert!(
        validator
            .owner_locator(&owner, &key_ref)
            .await
            .expect("owner read")
            .is_none()
    );
    assert!(
        validator
            .read_receipt(&owner, &receipt)
            .await
            .expect("receipt read")
            .is_none()
    );

    let registration = fixture.repository.load("backend-1").await.expect("registration");
    let command = BindExternalKeyCommand::new(
        "backend-1",
        key_ref.as_str(),
        purpose.as_str(),
        locator.clone(),
        vec![pb::KeyCapability::EnvelopeWrapping],
        receipt.clone(),
    )
    .expect("bind command");
    let bound = fixture
        .repository
        .execute(&command, registration.position.expect("position"))
        .await
        .expect("commit binding");
    apply_events(fixture.admission.projection(), bound.events())
        .await
        .expect("project binding");

    let stored_receipt = validator
        .read_receipt(&owner, &receipt)
        .await
        .expect("owner receipt")
        .expect("committed receipt");
    assert_eq!(stored_receipt.validation_id, receipt.validation_id);

    let orphan = pb::KeyBindingValidationRef {
        validation_id: "kbv1_uncommitted".to_owned(),
    };
    let stored_record = records
        .get(&ProtectedBindingRecordKey::validation_receipt(&receipt.validation_id))
        .await
        .expect("read the fixture receipt record")
        .expect("fixture receipt record");
    let mut orphan_record: serde_json::Value = serde_json::from_slice(&stored_record).expect("receipt JSON");
    orphan_record["validation_id"] = json!(orphan.validation_id);
    records
        .create(
            &ProtectedBindingRecordKey::validation_receipt(&orphan.validation_id),
            serde_json::to_vec(&orphan_record).expect("orphan JSON"),
        )
        .await
        .expect("store uncommitted receipt for the same key");
    assert!(
        validator
            .read_receipt(&owner, &orphan)
            .await
            .expect("orphan read")
            .is_none()
    );

    assert_eq!(
        validator.owner_locator(&owner, &key_ref).await.expect("owner read"),
        Some(locator)
    );
    let other = AuthenticatedTenant::new(TenantId::new("tenant-b").expect("tenant"));
    assert_eq!(
        validator.owner_locator(&other, &key_ref).await.expect("other read"),
        None
    );
    assert!(
        validator
            .read_receipt(&other, &receipt)
            .await
            .expect("other receipt")
            .is_none()
    );

    assert!(
        records
            .get(&ProtectedBindingRecordKey::validation_receipt(&receipt.validation_id))
            .await
            .expect("receipt record")
            .is_some()
    );
    assert!(
        records
            .get(&ProtectedBindingRecordKey::binding_locator(&key_ref))
            .await
            .expect("locator record")
            .is_some()
    );
}

#[tokio::test]
async fn receipt_authentication_rejects_a_different_locator() {
    let server = MockServer::start().await;
    mount_successful_validation(&server, Arc::new(ChallengeState::default()), "cluster-1", "").await;
    let fixture = active_fixture(&server.uri()).await;
    let validator = validator(&fixture, InMemoryProtectedBindingRecords::default());
    let key_ref = KeyRef::new("key-ref-1").expect("key ref");
    let locator = openbao_locator();
    let tenant = tenant();
    let purpose = purpose();
    let request = validation_request(&key_ref, &tenant, &purpose, &locator);
    let receipt = validator.validate(&request).await.expect("validation");

    let mut other_locator = openbao_locator();
    if let Some(pb::provider_key_locator::Provider::OpenBaoTransit(openbao)) = other_locator.provider.as_mut() {
        openbao.key_path = MessageField::some(pb::OpenBaoTransitKeyPath {
            value: "other-key".to_string(),
        });
    }
    let other_request = validation_request(&key_ref, &tenant, &purpose, &other_locator);
    assert!(matches!(
        validator.authenticate(&receipt, &other_request).await,
        Err(OpenBaoBindingValidationError::ReceiptMismatch)
    ));
}

#[tokio::test]
async fn backend_identity_is_continuous_for_the_registration() {
    let server = MockServer::start().await;
    mount_successful_validation(&server, Arc::new(ChallengeState::default()), "cluster-1", "").await;
    let fixture = active_fixture(&server.uri()).await;
    let validator = validator(&fixture, InMemoryProtectedBindingRecords::default());
    let tenant = tenant();
    let purpose = purpose();
    let locator = openbao_locator();

    let first_key = KeyRef::new("key-ref-1").expect("key ref");
    let first_request = validation_request(&first_key, &tenant, &purpose, &locator);
    validator.validate(&first_request).await.expect("first validation");

    server.reset().await;
    mount_successful_validation(&server, Arc::new(ChallengeState::default()), "cluster-2", "").await;
    let second_key = KeyRef::new("key-ref-2").expect("key ref");
    let second_request = validation_request(&second_key, &tenant, &purpose, &locator);
    assert!(matches!(
        validator.validate(&second_request).await,
        Err(OpenBaoBindingValidationError::BackendIdentityChanged)
    ));
}

#[tokio::test]
async fn protected_kv_records_are_idempotent_and_immutable() {
    let server = JetStreamTestServer::start().await;
    let jetstream = server.jetstream().await;
    let bucket = ensure_bucket(
        &jetstream,
        async_nats::jetstream::kv::Config {
            bucket: "binding_validation_test".to_string(),
            history: 1,
            ..Default::default()
        },
    )
    .await
    .expect("bucket");
    let records = KvProtectedBindingRecords::new(bucket);
    let key = ProtectedBindingRecordKey::backend_identity("backend-1");

    records.create(&key, b"first".to_vec()).await.expect("create");
    assert_eq!(records.get(&key).await.expect("read"), Some(b"first".to_vec()));
    records
        .create(&key, b"first".to_vec())
        .await
        .expect("idempotent replay");
    assert!(matches!(
        records.create(&key, b"second".to_vec()).await,
        Err(KvProtectedBindingRecordsError::Conflict)
    ));
}

#[tokio::test]
async fn mount_validation_requires_disable_upsert() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/sys/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "2.6.2",
            "cluster_id": "cluster-1",
            "sealed": false
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transit/config/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"disable_upsert": false}})))
        .mount(&server)
        .await;
    let fixture = active_fixture(&server.uri()).await;
    let validator = validator(&fixture, InMemoryProtectedBindingRecords::default());
    let key_ref = KeyRef::new("key-ref-1").expect("key ref");
    let tenant = tenant();
    let purpose = purpose();
    let locator = openbao_locator();
    let request = validation_request(&key_ref, &tenant, &purpose, &locator);

    assert!(matches!(
        validator.validate(&request).await,
        Err(OpenBaoBindingValidationError::Mount(MountError::UpsertNotDisabled))
    ));
}

#[tokio::test]
async fn exact_native_key_path_is_verified_before_the_challenge() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/sys/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "2.6.2",
            "cluster_id": "cluster-1",
            "sealed": false
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transit/config/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"disable_upsert": true}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transit/keys/customer-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "name": "other-key",
                "type": "aes256-gcm96",
                "supports_encryption": true,
                "supports_decryption": true,
                "derived": false,
                "latest_version": 1
            }
        })))
        .mount(&server)
        .await;
    let fixture = active_fixture(&server.uri()).await;
    let validator = validator(&fixture, InMemoryProtectedBindingRecords::default());
    let key_ref = KeyRef::new("key-ref-1").expect("key ref");
    let tenant = tenant();
    let purpose = purpose();
    let locator = openbao_locator();
    let request = validation_request(&key_ref, &tenant, &purpose, &locator);

    assert!(matches!(
        validator.validate(&request).await,
        Err(OpenBaoBindingValidationError::Probe(PreflightError::KeyPathMismatch))
    ));
}

#[derive(Clone, Default)]
struct TestClaims {
    claims: Arc<Mutex<HashMap<String, KeyRefClaim>>>,
}

impl KeyRefClaims for TestClaims {
    type Error = Infallible;

    async fn claim(&self, key_ref: &KeyRef, claim: &KeyRefClaim) -> Result<bool, Self::Error> {
        let mut claims = self.claims.lock().expect("claims");
        match claims.get(key_ref.as_str()) {
            Some(existing) => Ok(existing == claim),
            None => {
                claims.insert(key_ref.as_str().to_string(), claim.clone());
                Ok(true)
            }
        }
    }
}

#[tokio::test]
async fn dispatch_pause_prevents_any_openbao_validation_call() {
    let server = MockServer::start().await;
    let fixture = active_fixture(&server.uri()).await;
    let pause = PauseKeyBackendCommand::new("backend-1").expect("pause");
    let position = fixture
        .repository
        .load("backend-1")
        .await
        .expect("load")
        .position
        .expect("position");
    fixture
        .repository
        .execute(&pause, position)
        .await
        .expect("pause commits");

    let validator = validator(&fixture, InMemoryProtectedBindingRecords::default());
    let dispatch = RegistrationDispatch::new(
        fixture.repository.clone(),
        fixture.admission.clone(),
        ServiceKeyRefMinter,
        validator,
        TestClaims::default(),
    );
    let request = BindExternalKeyRequest::new(
        CommandId::from_str("00000000-0000-0000-0000-000000000001").expect("command id"),
        "backend-1",
        1,
        purpose(),
        openbao_locator(),
        vec![KeyCapability::EnvelopeWrapping],
    )
    .expect("bind request");

    let error = dispatch
        .bind_external_key(&AuthenticatedTenant::new(tenant()), request)
        .await
        .expect_err("paused registration");
    assert!(matches!(error, BindExternalKeyError::Paused));
    assert!(server.received_requests().await.expect("requests").is_empty());
}

#[tokio::test]
async fn real_openbao_validation_uses_the_exact_native_key() -> Result<(), Box<dyn std::error::Error>> {
    let container = start_tied(|| {
        GenericImage::new("openbao/openbao", "2.6.2")
            .with_exposed_port(8200.tcp())
            .with_wait_for(WaitFor::message_on_stdout("Root Token:"))
            .with_env_var("BAO_DEV_ROOT_TOKEN_ID", "fixture-token")
            .with_cmd(["server", "-dev", "-dev-listen-address=0.0.0.0:8200"])
    })
    .await?;
    let endpoint = format!(
        "http://{}:{}",
        container.get_host().await?,
        published_port(&container, 8200).await
    );
    let client = no_redirect_client()?;
    client
        .post(format!("{endpoint}/v1/sys/mounts/transit"))
        .header("X-Vault-Token", "fixture-token")
        .json(&json!({"type": "transit"}))
        .send()
        .await?
        .error_for_status()?;
    client
        .post(format!("{endpoint}/v1/transit/config/keys"))
        .header("X-Vault-Token", "fixture-token")
        .json(&json!({"disable_upsert": true}))
        .send()
        .await?
        .error_for_status()?;
    client
        .post(format!("{endpoint}/v1/transit/keys/customer-key"))
        .header("X-Vault-Token", "fixture-token")
        .json(&json!({"type": "aes256-gcm96"}))
        .send()
        .await?
        .error_for_status()?;

    let fixture = active_fixture(&endpoint).await;
    let validator = validator(&fixture, InMemoryProtectedBindingRecords::default());
    let key_ref = KeyRef::new("key-ref-1")?;
    let locator = openbao_locator();
    let tenant = tenant();
    let purpose = purpose();
    let request = validation_request(&key_ref, &tenant, &purpose, &locator);

    let receipt = validator.validate(&request).await?;
    let authenticated = validator.authenticate(&receipt, &request).await?;
    assert_eq!(authenticated.key_state(), KeyState::Active);

    let mut missing_locator = openbao_locator();
    if let Some(pb::provider_key_locator::Provider::OpenBaoTransit(openbao)) = missing_locator.provider.as_mut() {
        openbao.key_path = MessageField::some(pb::OpenBaoTransitKeyPath {
            value: "missing-key".to_string(),
        });
    }
    let missing_request = validation_request(&key_ref, &tenant, &purpose, &missing_locator);
    assert!(matches!(
        validator.validate(&missing_request).await,
        Err(OpenBaoBindingValidationError::Probe(PreflightError::Provider(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn jwt_token_source_logs_in_once_and_caches_the_leased_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .and(wiremock::matchers::header("X-Vault-Namespace", "team-a"))
        .and(wiremock::matchers::body_json(
            json!({"role": "key-custody", "jwt": "header.payload.signature"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "token", "lease_duration": 300, "renewable": true}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let source = OpenBaoRegistrationTokenSource::data_plane(
        StaticJwtCredential::new("header.payload.signature"),
        FixtureTransport::new(),
        Duration::from_secs(1),
    )
    .with_max_lease(Duration::from_secs(300));
    let mut access = access_with_method(&server.uri(), jwt_method());
    access.namespace = MessageField::some(pb::OpenBaoNamespace {
        value: "team-a".to_string(),
    });

    assert_eq!(source.scope(), OpenBaoTokenScope::DataPlane);
    assert_eq!(source.token(&access).await.expect("token").as_str(), "token");
    assert_eq!(source.token(&access).await.expect("cached token").as_str(), "token");
}

#[tokio::test]
async fn data_plane_credentials_cannot_run_binding_validation() {
    let server = MockServer::start().await;
    let fixture = active_fixture(&server.uri()).await;
    let tokens = OpenBaoRegistrationTokenSource::data_plane(
        StaticJwtCredential::new("header.payload.signature"),
        FixtureTransport::new(),
        Duration::from_secs(1),
    );
    let validator = OpenBaoBindingValidation::new(
        fixture.repository.clone(),
        fixture.admission.clone(),
        no_redirect_client().expect("http client"),
        tokens,
        Duration::from_secs(2),
        InMemoryProtectedBindingRecords::default(),
    );
    let key_ref = KeyRef::new("key-ref-1").expect("key ref");
    let locator = openbao_locator();
    let tenant = tenant();
    let purpose = purpose();
    let request = validation_request(&key_ref, &tenant, &purpose, &locator);

    assert!(matches!(
        validator.validate(&request).await,
        Err(OpenBaoBindingValidationError::WrongCredentialScope)
    ));
    assert!(server.received_requests().await.expect("requests").is_empty());
}

#[tokio::test]
async fn token_source_rejects_a_lease_above_the_configured_maximum() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "token", "lease_duration": 300, "renewable": true}
        })))
        .mount(&server)
        .await;
    let source = OpenBaoRegistrationTokenSource::data_plane(
        StaticJwtCredential::new("header.payload.signature"),
        FixtureTransport::new(),
        Duration::from_secs(1),
    )
    .with_max_lease(Duration::from_secs(60));
    let access = access_with_method(&server.uri(), jwt_method());

    assert!(matches!(
        source.token(&access).await,
        Err(OpenBaoRegistrationTokenError::LeaseTooLong { .. })
    ));
}
