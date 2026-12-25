use std::net::SocketAddr;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use testcontainers_modules::testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use trogon_credential_domain::{CredentialKind, CredentialOwnerId, CredentialScope, SourceIntegrationId, SourceKind};
use trogon_nats::test_support::{published_port, start_tied};
use trogon_std::env::{ReadEnv, SystemEnv};

use super::*;
use crate::openbao_harness::ScriptedOpenBao;
use crate::openbao_secret_store_config_error::MAX_OPENBAO_CA_BUNDLE_BYTES;

const OPENBAO_IMAGE: &str = "openbao/openbao";
const OPENBAO_IMAGE_TAG: &str = "2.5.5";
const OPENBAO_DEV_ROOT_TOKEN: &str = "dev-only-token";
const OPENBAO_PORT: u16 = 8200;
const TEST_INPUT: &str = "copy-this-value-in-and-out";

#[test]
fn the_default_openbao_client_keeps_public_webpki_roots() {
    assert!(http_client(Duration::from_secs(1), None).is_ok());
}

#[test]
fn a_private_ca_bundle_extends_the_openbao_client_roots() {
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::new(vec!["openbao.internal".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();

    assert!(http_client(Duration::from_secs(1), Some(certificate.pem().as_bytes())).is_ok());
}

#[test]
fn an_empty_invalid_or_oversized_openbao_ca_bundle_is_refused() {
    assert!(matches!(
        http_client(Duration::from_secs(1), Some(b"")),
        Err(OpenBaoSecretStoreConfigError::EmptyCaBundle)
    ));
    assert!(matches!(
        http_client(
            Duration::from_secs(1),
            Some(b"-----BEGIN CERTIFICATE-----\nnot-a-certificate\n-----END CERTIFICATE-----")
        ),
        Err(OpenBaoSecretStoreConfigError::InvalidCaBundle(_))
    ));
    assert!(matches!(
        http_client(
            Duration::from_secs(1),
            Some(&vec![b'x'; MAX_OPENBAO_CA_BUNDLE_BYTES + 1])
        ),
        Err(OpenBaoSecretStoreConfigError::CaBundleTooLarge)
    ));
}

#[test]
fn encodes_openbao_path_segments() {
    assert_eq!(
        encode_path_segment("openbao:tenant-1:github/primary:webhook_secret"),
        "openbao%3Atenant-1%3Agithub%2Fprimary%3Awebhook_secret"
    );
}

#[test]
fn default_mount_is_secret() {
    assert_eq!(OpenBaoMount::default().as_str(), "secret");
}

#[test]
fn rotated_credential_ref_preserves_integration_scope() {
    let scope = CredentialScope::integration(
        CredentialOwnerId::new("tenant-1").unwrap(),
        SourceKind::GitHub,
        SourceIntegrationId::new("primary").unwrap(),
    );
    let credential = CredentialRef::new(
        CredentialIdentity::derive(scope, CredentialKind::WebhookSecret),
        CredentialVersion::initial(),
    );

    let rotated = credential.with_version(CredentialVersion::new(2).unwrap());

    assert_eq!(rotated.scope_key(), "github/primary");
    assert_eq!(rotated.id(), credential.id());
    assert_eq!(rotated.kind(), CredentialKind::WebhookSecret);
    assert_eq!(rotated.version().get(), 2);
}

#[derive(Clone)]
struct FakeOpenBao {
    address: SocketAddr,
    metadata: Option<Value>,
    metadata_failure: Option<(StatusCode, &'static str)>,
    metadata_after_config: Option<Value>,
    metadata_after_data_write: Option<Value>,
    metadata_write_failure: Option<(StatusCode, &'static str)>,
    read_response: Option<Value>,
    write_response: Option<Value>,
    write_failure: Option<(StatusCode, &'static str)>,
    custom_metadata_failure: Option<StatusCode>,
    metadata_config_written: Arc<Mutex<bool>>,
    data_write_seen: Arc<Mutex<bool>>,
    requests: Arc<Mutex<Vec<FakeOpenBaoRequest>>>,
}

struct FakeOpenBaoRequest {
    method: Method,
    path: String,
    query: Option<String>,
    headers: HeaderMap,
    body: Value,
}

impl FakeOpenBao {
    async fn start(metadata: Option<Value>) -> Self {
        Self::start_with(metadata, None, None, None).await
    }

    async fn start_answering_writes_with(write_response: Value) -> Self {
        Self::start_with(None, None, Some(write_response), None).await
    }

    async fn start_failing_writes(metadata: Value, status: StatusCode, body: &'static str) -> Self {
        Self::start_with(Some(metadata), None, None, Some((status, body))).await
    }

    async fn start_failing_metadata(status: StatusCode, body: &'static str) -> Self {
        Self::start_with(None, Some((status, body)), None, None).await
    }

    async fn start_rejecting_custom_metadata(metadata: Option<Value>, write_response: Value) -> Self {
        Self::serve(Self {
            custom_metadata_failure: Some(StatusCode::SERVICE_UNAVAILABLE),
            ..Self::start_with(metadata, None, Some(write_response), None).await
        })
        .await
    }

    async fn start_for_token_set(
        metadata: Option<Value>,
        metadata_after_config: Option<Value>,
        metadata_after_data_write: Option<Value>,
        write_response: Option<Value>,
        write_failure: Option<(StatusCode, &'static str)>,
        metadata_write_failure: Option<(StatusCode, &'static str)>,
        read_response: Option<Value>,
    ) -> Self {
        Self::serve(Self {
            address: SocketAddr::from(([127, 0, 0, 1], 0)),
            metadata,
            metadata_failure: None,
            metadata_after_config,
            metadata_after_data_write,
            metadata_write_failure,
            read_response,
            write_response,
            write_failure,
            custom_metadata_failure: None,
            metadata_config_written: Arc::default(),
            data_write_seen: Arc::default(),
            requests: Arc::default(),
        })
        .await
    }

    async fn start_with(
        metadata: Option<Value>,
        metadata_failure: Option<(StatusCode, &'static str)>,
        write_response: Option<Value>,
        write_failure: Option<(StatusCode, &'static str)>,
    ) -> Self {
        Self::serve(Self {
            address: SocketAddr::from(([127, 0, 0, 1], 0)),
            metadata,
            metadata_failure,
            metadata_after_config: None,
            metadata_after_data_write: None,
            metadata_write_failure: None,
            read_response: None,
            write_response,
            write_failure,
            custom_metadata_failure: None,
            metadata_config_written: Arc::default(),
            data_write_seen: Arc::default(),
            requests: Arc::default(),
        })
        .await
    }

    async fn serve(openbao: Self) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let openbao = Self {
            address: listener.local_addr().unwrap(),
            ..openbao
        };
        let app = Router::new().fallback(answer_as_openbao).with_state(openbao.clone());
        tokio::spawn(axum::serve(listener, app).into_future());
        openbao
    }

    fn store(&self) -> OpenBaoSecretStore {
        OpenBaoSecretStore::new(
            format!("http://{}", self.address),
            OPENBAO_DEV_ROOT_TOKEN,
            OpenBaoTransport::PlaintextAllowed,
        )
        .unwrap()
    }

    async fn posted_to(&self, endpoint: OpenBaoEndpoint) -> Vec<Value> {
        let prefix = format!("/v1/secret/{}/", endpoint.as_str());
        self.requests
            .lock()
            .await
            .iter()
            .filter(|request| request.method == Method::POST && request.path.starts_with(&prefix))
            .map(|request| request.body.clone())
            .collect()
    }

    async fn requests_to(&self, prefix: &str) -> Vec<(Method, Value)> {
        self.requests
            .lock()
            .await
            .iter()
            .filter(|request| request.method == Method::POST && request.path.starts_with(prefix))
            .map(|request| (request.method.clone(), request.body.clone()))
            .collect()
    }

    async fn get_requests_to(&self, prefix: &str) -> Vec<Value> {
        self.requests
            .lock()
            .await
            .iter()
            .filter(|request| request.method == Method::GET && request.path.starts_with(prefix))
            .map(|request| request.body.clone())
            .collect()
    }
}

async fn answer_as_openbao(
    State(openbao): State<FakeOpenBao>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let metadata_path = uri.path().starts_with("/v1/secret/metadata/");
    let data_path = uri.path().starts_with("/v1/secret/data/");
    let response = match (&method, &openbao.metadata) {
        (&Method::GET, _) if openbao.metadata_failure.is_some() => {
            let (status, body) = openbao.metadata_failure.unwrap();
            (status, body).into_response()
        }
        (&Method::GET, _) if data_path && openbao.read_response.is_some() => {
            Json(json!({ "data": { "data": openbao.read_response.clone().unwrap() } })).into_response()
        }
        (&Method::GET, _) if *openbao.data_write_seen.lock().await && openbao.metadata_after_data_write.is_some() => {
            Json(json!({ "data": openbao.metadata_after_data_write.clone().unwrap() })).into_response()
        }
        (&Method::GET, _)
            if *openbao.metadata_config_written.lock().await && openbao.metadata_after_config.is_some() =>
        {
            Json(json!({ "data": openbao.metadata_after_config.clone().unwrap() })).into_response()
        }
        (&Method::GET, Some(metadata)) => Json(json!({ "data": metadata })).into_response(),
        (&Method::GET, None) => (StatusCode::NOT_FOUND, Json(json!({ "errors": [] }))).into_response(),
        (&Method::POST, _) if metadata_path && openbao.custom_metadata_failure.is_some() => {
            openbao.custom_metadata_failure.unwrap().into_response()
        }
        (&Method::POST, _) if metadata_path && openbao.metadata_write_failure.is_some() => {
            let (status, body) = openbao.metadata_write_failure.unwrap();
            (status, body).into_response()
        }
        (&Method::POST, _) if metadata_path => {
            *openbao.metadata_config_written.lock().await = true;
            StatusCode::NO_CONTENT.into_response()
        }
        _ if openbao.write_failure.is_some() => {
            if data_path {
                *openbao.data_write_seen.lock().await = true;
            }
            let (status, body) = openbao.write_failure.unwrap();
            (status, body).into_response()
        }
        (&Method::POST, _) if data_path && openbao.write_response.is_some() => {
            *openbao.data_write_seen.lock().await = true;
            Json(json!({ "data": openbao.write_response.clone().unwrap() })).into_response()
        }
        _ => StatusCode::NO_CONTENT.into_response(),
    };
    openbao.requests.lock().await.push(FakeOpenBaoRequest {
        method,
        path: uri.path().to_string(),
        query: uri.query().map(str::to_owned),
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    response
}

fn discord_bot_token(version: CredentialVersion) -> CredentialRef {
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    CredentialRef::new(CredentialIdentity::derive(scope, CredentialKind::BotToken), version)
}

#[tokio::test]
async fn destroy_of_unknown_credential_returns_missing() {
    let openbao = FakeOpenBao::start(None).await;
    let credential = discord_bot_token(CredentialVersion::initial());

    let error = openbao
        .store()
        .destroy(&credential, &SecretDestroyReason::new("operator request").unwrap())
        .await
        .unwrap_err();

    assert!(matches!(error, SecretStoreError::Missing { credential: missing } if missing == credential));
    assert!(openbao.posted_to(OpenBaoEndpoint::Destroy).await.is_empty());
}

#[tokio::test]
async fn metadata_failure_mentioning_404_is_a_backend_outage() {
    let openbao = FakeOpenBao::start_failing_metadata(StatusCode::INTERNAL_SERVER_ERROR, "upstream 404 on path").await;
    let credential = discord_bot_token(CredentialVersion::initial());

    let error = openbao.store().metadata(&credential).await.unwrap_err();

    assert!(matches!(error, SecretStoreError::BackendUnavailable { .. }));
}

#[tokio::test]
async fn metadata_of_unknown_credential_is_missing() {
    let openbao = FakeOpenBao::start(None).await;
    let credential = discord_bot_token(CredentialVersion::initial());

    let error = openbao.store().metadata(&credential).await.unwrap_err();

    assert!(matches!(error, SecretStoreError::Missing { credential: missing } if missing == credential));
}

fn metadata_with_destroyed_first_version() -> Value {
    json!({
        "current_version": 2,
        "versions": {
            "1": { "deletion_time": "", "destroyed": true },
            "2": { "deletion_time": "", "destroyed": false },
        },
    })
}

#[tokio::test]
async fn revoke_through_destroyed_version_is_unwritable_without_posting_delete() {
    let openbao = FakeOpenBao::start(Some(metadata_with_destroyed_first_version())).await;
    let credential = discord_bot_token(CredentialVersion::initial());

    let error = openbao.store().revoke(&credential).await.unwrap_err();

    assert!(matches!(
        error,
        SecretStoreError::Unwritable { credential: unwritable, status: CredentialStatus::Destroyed }
            if unwritable == credential
    ));
    assert!(openbao.posted_to(OpenBaoEndpoint::Delete).await.is_empty());
}

#[tokio::test]
async fn revoke_of_version_absent_from_metadata_is_missing_without_posting_delete() {
    let openbao = FakeOpenBao::start(Some(metadata_with_destroyed_first_version())).await;
    let credential = discord_bot_token(CredentialVersion::new(3).unwrap());

    let error = openbao.store().revoke(&credential).await.unwrap_err();

    assert!(matches!(error, SecretStoreError::Missing { credential: missing } if missing == credential));
    assert!(openbao.posted_to(OpenBaoEndpoint::Delete).await.is_empty());
}

#[tokio::test]
async fn revoke_posts_delete_for_every_version() {
    let openbao = FakeOpenBao::start(Some(metadata_with_destroyed_first_version())).await;

    openbao
        .store()
        .revoke(&discord_bot_token(CredentialVersion::new(2).unwrap()))
        .await
        .unwrap();

    assert_eq!(
        openbao.posted_to(OpenBaoEndpoint::Delete).await,
        vec![json!({ "versions": [1, 2] })]
    );
}

#[tokio::test]
async fn destroy_of_version_absent_from_metadata_is_missing_without_posting_destroy() {
    let openbao = FakeOpenBao::start(Some(metadata_with_destroyed_first_version())).await;
    let credential = discord_bot_token(CredentialVersion::new(3).unwrap());

    let error = openbao
        .store()
        .destroy(&credential, &SecretDestroyReason::new("operator request").unwrap())
        .await
        .unwrap_err();

    assert!(matches!(error, SecretStoreError::Missing { credential: missing } if missing == credential));
    assert!(openbao.posted_to(OpenBaoEndpoint::Destroy).await.is_empty());
}

#[tokio::test]
async fn destroy_posts_destroy_for_every_version() {
    let openbao = FakeOpenBao::start(Some(metadata_with_destroyed_first_version())).await;

    openbao
        .store()
        .destroy(
            &discord_bot_token(CredentialVersion::new(2).unwrap()),
            &SecretDestroyReason::new("operator request").unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        openbao.posted_to(OpenBaoEndpoint::Destroy).await,
        vec![json!({ "versions": [1, 2] })]
    );
}

#[tokio::test]
async fn metadata_fingerprints_the_metadata_path_and_version() {
    let openbao = FakeOpenBao::start(Some(json!({
        "current_version": 2,
        "versions": { "2": { "deletion_time": "", "destroyed": false } },
    })))
    .await;
    let scope = CredentialScope::integration(
        CredentialOwnerId::new("tenant-compose-smoke").unwrap(),
        SourceKind::GitHub,
        SourceIntegrationId::new("compose-smoke").unwrap(),
    );
    let credential = CredentialRef::new(
        CredentialIdentity::derive(scope, CredentialKind::WebhookSecret),
        CredentialVersion::new(2).unwrap(),
    );

    let metadata = openbao.store().metadata(&credential).await.unwrap();

    assert_eq!(
        metadata.fingerprint().as_str(),
        "openbao:de18d0194bc3076f6dfb2582d884390d7927e48935f25e4a4464ec5204840f01"
    );
}

#[test]
fn mount_accepts_its_allowed_alphabet() {
    let mount = OpenBaoMount::new("kv-v2_team.a").unwrap();

    assert_eq!(mount.as_str(), "kv-v2_team.a");
    assert_eq!(mount.to_string(), "kv-v2_team.a");
}

#[test]
fn mount_rejects_empty_value() {
    assert_eq!(OpenBaoMount::new(""), Err(OpenBaoMountError::Empty));
}

#[test]
fn mount_rejects_path_separators() {
    assert_eq!(OpenBaoMount::new("a/b"), Err(OpenBaoMountError::InvalidCharacter('/')));
}

#[test]
fn tls_required_transport_rejects_a_plaintext_address() {
    let error = OpenBaoSecretStore::new(
        "http://openbao.example:8200",
        OPENBAO_DEV_ROOT_TOKEN,
        OpenBaoTransport::TlsRequired,
    )
    .unwrap_err();

    assert!(matches!(error, OpenBaoSecretStoreConfigError::PlaintextAddress));
}

#[test]
fn tls_required_transport_accepts_an_https_address() {
    assert!(
        OpenBaoSecretStore::new(
            "https://openbao.example:8200",
            OPENBAO_DEV_ROOT_TOKEN,
            OpenBaoTransport::TlsRequired,
        )
        .is_ok()
    );
}

#[test]
fn debug_redacts_the_token() {
    let store = OpenBaoSecretStore::new(
        "http://openbao.example:8200",
        "s3cr3t-root-token",
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();

    let debug = format!("{store:?}");

    assert!(debug.contains("OpenBaoSecretStore"));
    assert!(debug.contains("openbao.example"));
    assert!(debug.contains("***"));
    assert!(!debug.contains("s3cr3t-root-token"));
}

#[tokio::test]
async fn address_that_cannot_be_a_base_is_a_backend_outage() {
    let store = OpenBaoSecretStore::new(
        "mailto:ops@example.com",
        OPENBAO_DEV_ROOT_TOKEN,
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();

    let error = store
        .metadata(&discord_bot_token(CredentialVersion::initial()))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        SecretStoreError::BackendUnavailable { message }
            if message.starts_with("failed to build endpoint url")
    ));
}

#[tokio::test]
async fn static_create_posts_cas_zero_with_correlation_without_reading_material() {
    let openbao = FakeOpenBao::start_answering_writes_with(json!({ "version": 1 })).await;
    let store = openbao.store();
    let key = discord_bot_token(CredentialVersion::initial()).key();
    let audit = AuditCorrelationId::new("fixture-create").unwrap();
    let created = store
        .create_static(&key, SecretString::new(TEST_INPUT).unwrap(), &audit)
        .await
        .unwrap();
    assert_eq!(created, CredentialVersion::initial());
    let requests = openbao.requests.lock().await;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(
        request.headers.get(crate::constants::CORRELATION_ID_HEADER).unwrap(),
        audit.as_str()
    );
    assert_eq!(
        request.path,
        format!(
            "/v1/secret/data/trogonai/tenant-1/static-secrets/{}",
            key.credential_id()
        )
    );
    assert_eq!(request.body["options"]["cas"], 0);
}

#[tokio::test]
async fn static_create_requires_a_confirmed_first_version() {
    let key = discord_bot_token(CredentialVersion::initial()).key();
    let audit = AuditCorrelationId::new("fixture-create").unwrap();
    for response in [json!({ "version": 0 }), json!({ "version": 2 }), json!({})] {
        let openbao = FakeOpenBao::start_answering_writes_with(response).await;
        let result = openbao
            .store()
            .create_static(&key, SecretString::new(TEST_INPUT).unwrap(), &audit)
            .await;
        assert_eq!(result, Err(SecretStoreCreateError::Unavailable));
        assert_eq!(openbao.requests.lock().await.len(), 1);
    }
}

#[tokio::test]
async fn static_create_distinguishes_cas_conflict_from_other_refusals() {
    let key = discord_bot_token(CredentialVersion::initial()).key();
    let audit = AuditCorrelationId::new("fixture-create").unwrap();
    for (status, body, error) in [
        (
            StatusCode::BAD_REQUEST,
            r#"{"errors":["check-and-set parameter did not match the current version"]}"#,
            SecretStoreCreateError::AlreadyExists,
        ),
        (
            StatusCode::BAD_REQUEST,
            r#"{"errors":["invalid request"]}"#,
            SecretStoreCreateError::Unavailable,
        ),
        (StatusCode::FORBIDDEN, "denied", SecretStoreCreateError::Unavailable),
    ] {
        let openbao = FakeOpenBao::start_failing_writes(json!({}), status, body).await;
        let result = openbao
            .store()
            .create_static(&key, SecretString::new(TEST_INPUT).unwrap(), &audit)
            .await;
        assert_eq!(result, Err(error));
        assert_eq!(openbao.requests.lock().await.len(), 1);
    }
}

#[tokio::test]
async fn put_with_an_unparseable_write_response_is_a_backend_outage() {
    let openbao = FakeOpenBao::start(None).await;
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);

    let error = openbao
        .store()
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, SecretStoreError::BackendUnavailable { .. }));
}

#[tokio::test]
async fn put_rejects_a_zero_version_from_the_backend() {
    let openbao = FakeOpenBao::start_answering_writes_with(json!({ "version": 0 })).await;
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);

    let error = openbao
        .store()
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, SecretStoreError::BackendUnavailable { .. }));
}

#[tokio::test]
async fn rotate_of_a_destroyed_version_is_unwritable() {
    let openbao = FakeOpenBao::start(Some(metadata_with_destroyed_first_version())).await;
    let credential = discord_bot_token(CredentialVersion::initial());

    let error = openbao
        .store()
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        SecretStoreError::Unwritable { credential: unwritable, status: CredentialStatus::Destroyed }
            if unwritable == credential
    ));
    assert!(openbao.posted_to(OpenBaoEndpoint::Data).await.is_empty());
}

fn metadata_with_previous_and_revoked_versions() -> Value {
    json!({
        "current_version": 3,
        "versions": {
            "1": { "deletion_time": "", "destroyed": false },
            "2": { "deletion_time": "2026-01-01T00:00:00Z", "destroyed": false },
            "3": { "deletion_time": "", "destroyed": false },
        },
    })
}

#[tokio::test]
async fn rotate_of_a_previous_version_reports_previous() {
    let openbao = FakeOpenBao::start(Some(metadata_with_previous_and_revoked_versions())).await;
    let credential = discord_bot_token(CredentialVersion::initial());

    let error = openbao
        .store()
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        SecretStoreError::Unwritable {
            status: CredentialStatus::Previous,
            ..
        }
    ));
}

#[tokio::test]
async fn metadata_maps_a_deleted_version_to_revoked() {
    let openbao = FakeOpenBao::start(Some(metadata_with_previous_and_revoked_versions())).await;

    let metadata = openbao
        .store()
        .metadata(&discord_bot_token(CredentialVersion::new(2).unwrap()))
        .await
        .unwrap();

    assert_eq!(metadata.status(), CredentialStatus::Revoked);
}

#[tokio::test]
async fn get_of_a_revoked_version_is_unreadable() {
    let openbao = FakeOpenBao::start(Some(metadata_with_previous_and_revoked_versions())).await;

    let error = openbao
        .store()
        .get(&discord_bot_token(CredentialVersion::new(2).unwrap()))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        SecretStoreError::Unreadable {
            status: CredentialStatus::Revoked,
            ..
        }
    ));
}

#[tokio::test]
async fn metadata_of_a_version_absent_from_the_backend_is_missing() {
    let openbao = FakeOpenBao::start(Some(metadata_with_previous_and_revoked_versions())).await;
    let credential = discord_bot_token(CredentialVersion::new(9).unwrap());

    let error = openbao.store().metadata(&credential).await.unwrap_err();

    assert!(matches!(error, SecretStoreError::Missing { credential: missing } if missing == credential));
}

#[tokio::test]
async fn revoke_reports_a_backend_that_rejects_the_delete() {
    let openbao = FakeOpenBao::start_failing_writes(
        metadata_with_previous_and_revoked_versions(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "sealed",
    )
    .await;

    let error = openbao
        .store()
        .revoke(&discord_bot_token(CredentialVersion::new(3).unwrap()))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        SecretStoreError::BackendUnavailable { message }
            if message.contains("500") && message.contains("sealed")
    ));
}

struct OpenBaoServer {
    _container: ContainerAsync<GenericImage>,
    address: String,
}

impl OpenBaoServer {
    async fn start() -> Self {
        let container = start_tied(|| {
            GenericImage::new(OPENBAO_IMAGE, OPENBAO_IMAGE_TAG)
                .with_wait_for(WaitFor::message_on_stdout(
                    "Development mode should NOT be used in production",
                ))
                .with_exposed_port(OPENBAO_PORT.tcp())
                .with_cmd(vec![
                    "server",
                    "-dev",
                    "-dev-root-token-id=dev-only-token",
                    "-dev-listen-address=0.0.0.0:8200",
                ])
        })
        .await
        .expect("start OpenBao testcontainer");
        let host = container.get_host().await.expect("get OpenBao testcontainer host");
        let port = published_port(&container, OPENBAO_PORT).await;
        Self {
            _container: container,
            address: format!("http://{host}:{port}"),
        }
    }

    fn store(&self) -> OpenBaoSecretStore {
        OpenBaoSecretStore::new(
            &self.address,
            OPENBAO_DEV_ROOT_TOKEN,
            OpenBaoTransport::PlaintextAllowed,
        )
        .unwrap()
    }
}

async fn assert_roundtrip(store: &OpenBaoSecretStore) -> CredentialRef {
    let scope = CredentialScope::integration(
        CredentialOwnerId::new("tenant-e2e").unwrap(),
        SourceKind::GitHub,
        SourceIntegrationId::new("copy-in-out").unwrap(),
    );

    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::WebhookSecret),
            SecretString::new(TEST_INPUT).unwrap(),
        )
        .await
        .unwrap();
    let material = store.get(&credential).await.unwrap();
    let output = material.as_plaintext().unwrap().as_str();
    let metadata = store.metadata(&credential).await.unwrap();

    assert_eq!(output, TEST_INPUT);
    assert_eq!(metadata.status(), CredentialStatus::Active);
    assert_custom_metadata(store, &credential).await;
    credential
}

async fn assert_custom_metadata(store: &OpenBaoSecretStore, credential: &CredentialRef) {
    let response = store.openbao_metadata(credential).await.unwrap();
    let custom_metadata = response
        .data
        .custom_metadata
        .expect("custom metadata to be populated on write");

    let expected_version = credential.version().get().to_string();
    let expected_id = credential.id().to_string();
    assert_eq!(
        custom_metadata.get("owner_id").map(String::as_str),
        Some(credential.owner_id().as_str())
    );
    assert_eq!(
        custom_metadata.get("credential_id").map(String::as_str),
        Some(expected_id.as_str())
    );
    assert_eq!(
        custom_metadata.get("credential_kind").map(String::as_str),
        Some(credential.kind().as_str())
    );
    assert_eq!(
        custom_metadata.get("current_version").map(String::as_str),
        Some(expected_version.as_str())
    );

    let created_at = custom_metadata.get("created_at").cloned().unwrap_or_default();
    assert!(!created_at.is_empty());
    assert!(chrono::DateTime::parse_from_rfc3339(&created_at).is_ok());
}

#[tokio::test]
async fn openbao_testcontainer_roundtrips_precise_value() {
    let server = OpenBaoServer::start().await;
    let store = server.store();
    let credential = assert_roundtrip(&store).await;

    assert_eq!(
        store.data_path(&credential.key()),
        format!("secret/data/trogonai/tenant-e2e/credentials/{}", credential.id())
    );
    assert_eq!(
        store.metadata_path(&credential.key()),
        format!("secret/metadata/trogonai/tenant-e2e/credentials/{}", credential.id())
    );
}

#[tokio::test]
async fn static_create_in_openbao_allows_one_writer_and_preserves_its_material() {
    let server = OpenBaoServer::start().await;
    let store = server.store();
    let expected = discord_bot_token(CredentialVersion::initial());
    let key = expected.key();
    let ingress = store
        .put(expected.identity().clone(), SecretString::new(TEST_INPUT).unwrap())
        .await
        .unwrap();
    assert!(store.static_version(&key).await.is_err());
    let audit = AuditCorrelationId::new("fixture-create").unwrap();
    let first = SecretString::new("first").unwrap();
    let second = SecretString::new("second").unwrap();
    let results = tokio::join!(
        store.create_static(&key, first.clone(), &audit),
        store.create_static(&key, second.clone(), &audit),
    );
    let (created, winner) = match results {
        (Ok(created), Err(SecretStoreCreateError::AlreadyExists)) => (created, first),
        (Err(SecretStoreCreateError::AlreadyExists), Ok(created)) => (created, second),
        _ => panic!("expected exactly one create and one conflict"),
    };
    assert_eq!(created, CredentialVersion::initial());
    assert_eq!(store.static_version(&key).await.unwrap(), created);
    assert!(store.get_static(&key, created, &audit).await.unwrap().as_str() == winner.as_str());
    assert!(store.get(&ingress).await.unwrap().as_plaintext().unwrap().as_str() == TEST_INPUT);
    store.revoke(&ingress).await.unwrap();
    assert!(store.get_static(&key, created, &audit).await.unwrap().as_str() == winner.as_str());
}

#[tokio::test]
async fn a_deleted_or_destroyed_static_version_is_retired_and_never_read() {
    let key = discord_bot_token(CredentialVersion::initial()).key();
    let audit = AuditCorrelationId::new("fixture-retired").unwrap();
    for version in [
        json!({ "deletion_time": "2020-01-01T00:00:00Z", "destroyed": false }),
        json!({ "deletion_time": "", "destroyed": true }),
    ] {
        let openbao = FakeOpenBao::start(Some(json!({ "current_version": 1, "versions": { "1": version } }))).await;
        let store = openbao.store();

        assert_eq!(
            store.static_version(&key).await,
            Err(SecretStoreError::StaticVersionRetired)
        );
        assert!(matches!(
            store.get_static(&key, CredentialVersion::initial(), &audit).await,
            Err(SecretStoreError::StaticVersionRetired)
        ));
        assert!(openbao.get_requests_to("/v1/secret/data/").await.is_empty());
    }
}

#[tokio::test]
async fn a_static_version_openbao_cannot_describe_stays_unavailable() {
    let key = discord_bot_token(CredentialVersion::initial()).key();
    for openbao in [
        FakeOpenBao::start(None).await,
        FakeOpenBao::start(Some(json!({ "current_version": 1, "versions": {} }))).await,
        FakeOpenBao::start_failing_metadata(StatusCode::SERVICE_UNAVAILABLE, "sealed").await,
    ] {
        assert!(matches!(
            openbao.store().static_version(&key).await,
            Err(SecretStoreError::BackendUnavailable { .. })
        ));
    }
}

#[tokio::test]
async fn openbao_version_compare_and_set_allows_only_one_writer() {
    let server = OpenBaoServer::start().await;
    let store = server.store();
    let original = assert_roundtrip(&store).await;
    let audit = AuditCorrelationId::new("fixture-cas").unwrap();
    assert_eq!(
        store
            .compare_and_set(&original, SecretString::new("initial check").unwrap(), &audit)
            .await,
        Err(SecretStoreCasError::StoragePolicy)
    );

    let endpoint = store.endpoint(OpenBaoEndpoint::Metadata, &original.key()).unwrap();
    let caller = store.caller().await.unwrap();
    send_empty(caller.authorize(store.http.post(endpoint)).json(&json!({
        "cas_required": true,
        "max_versions": 2
    })))
    .await
    .unwrap();

    let (first, second) = tokio::join!(
        store.compare_and_set(&original, SecretString::new("candidate one").unwrap(), &audit),
        store.compare_and_set(&original, SecretString::new("candidate two").unwrap(), &audit),
    );
    let current = match (first, second) {
        (Ok(current), Err(SecretStoreCasError::VersionConflict))
        | (Err(SecretStoreCasError::VersionConflict), Ok(current)) => current,
        _ => panic!("expected one conditional write and one version conflict"),
    };
    assert_eq!(current.version().get(), 2);
    assert_eq!(
        store.metadata(&current).await.unwrap().status(),
        CredentialStatus::Active
    );
}

async fn write_create_only(client: &reqwest::Client, url: &str, value: &str) -> reqwest::Response {
    client
        .post(url)
        .header("X-Vault-Token", OPENBAO_DEV_ROOT_TOKEN)
        .json(&json!({
            "options": { "cas": 0 },
            "data": { "value": value },
        }))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn openbao_token_set_storage_is_create_only_and_retains_two_versions() {
    let server = OpenBaoServer::start().await;
    let store = server.store();
    let scope = CredentialScope::integration(
        CredentialOwnerId::new("tenant-e2e").unwrap(),
        SourceKind::GitHub,
        SourceIntegrationId::new("token-set").unwrap(),
    );
    let identity = CredentialIdentity::derive(scope, CredentialKind::SecretToken);
    let client = reqwest::Client::new();

    let metadata_url = format!("{}/v1/{}", server.address, store.metadata_path(&identity.key()));
    let configured = client
        .post(metadata_url)
        .header("X-Vault-Token", OPENBAO_DEV_ROOT_TOKEN)
        .json(&json!({ "cas_required": true, "max_versions": 2 }))
        .send()
        .await
        .unwrap();
    assert!(configured.status().is_success());

    let data_url = format!("{}/v1/{}", server.address, store.data_path(&identity.key()));
    assert!(
        write_create_only(&client, &data_url, "first")
            .await
            .status()
            .is_success()
    );
    assert_eq!(
        write_create_only(&client, &data_url, "second").await.status(),
        StatusCode::BAD_REQUEST,
        "a create-only write must not replace the existing value"
    );

    let original = CredentialRef::new(identity, CredentialVersion::initial());
    let audit = AuditCorrelationId::new("fixture-cas").unwrap();
    let current = store
        .compare_and_set(&original, SecretString::new("second").unwrap(), &audit)
        .await
        .unwrap();
    assert_eq!(current.version().get(), 2);
    assert_eq!(
        store.get(&original).await.unwrap().as_plaintext().unwrap().as_str(),
        "first"
    );
    assert_eq!(
        store.get(&current).await.unwrap().as_plaintext().unwrap().as_str(),
        "second"
    );
    assert_custom_metadata(&store, &current).await;

    let third = store
        .compare_and_set(&current, SecretString::new("third").unwrap(), &audit)
        .await
        .unwrap();
    assert_eq!(third.version().get(), 3);
    assert!(
        store.get(&original).await.is_err(),
        "max_versions=2 must prune the oldest version"
    );
}

#[tokio::test]
async fn openbao_compare_and_set_sends_the_audit_correlation_header() {
    let openbao = FakeOpenBao::start_with(
        Some(json!({
            "current_version": 1,
            "cas_required": true,
            "max_versions": 2,
            "versions": {
                "1": { "deletion_time": "", "destroyed": false },
            },
        })),
        None,
        Some(json!({ "version": 2 })),
        None,
    )
    .await;
    let credential = discord_bot_token(CredentialVersion::initial());
    let audit = AuditCorrelationId::new("fixture-cas").unwrap();

    let written = openbao
        .store()
        .compare_and_set(&credential, SecretString::new("next").unwrap(), &audit)
        .await
        .unwrap();

    assert_eq!(written.version().get(), 2);
    let requests = openbao.requests.lock().await;
    let write = requests
        .iter()
        .find(|request| request.method == Method::POST && request.path.starts_with("/v1/secret/data/"))
        .expect("conditional data write");
    assert_eq!(
        write
            .headers
            .get(super::super::constants::CORRELATION_ID_HEADER)
            .expect("correlation header"),
        "fixture-cas"
    );
}

#[tokio::test]
async fn openbao_testcontainer_destroys_credential_version() {
    let server = OpenBaoServer::start().await;
    let store = server.store();
    let credential = assert_roundtrip(&store).await;

    store
        .destroy(
            &credential,
            &SecretDestroyReason::new("integration test cleanup").unwrap(),
        )
        .await
        .unwrap();

    assert!(matches!(
        store.get(&credential).await,
        Err(SecretStoreError::Unreadable {
            status: CredentialStatus::Destroyed,
            ..
        })
    ));
    assert_eq!(
        store.metadata(&credential).await.unwrap().status(),
        CredentialStatus::Destroyed
    );

    store
        .destroy(
            &credential,
            &SecretDestroyReason::new("integration test cleanup").unwrap(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn openbao_testcontainer_rotate_advances_custom_metadata_version() {
    let server = OpenBaoServer::start().await;
    let store = server.store();
    let credential = assert_roundtrip(&store).await;

    let rotated = store
        .rotate(&credential, SecretString::new("rotated-value").unwrap())
        .await
        .unwrap();

    assert_eq!(rotated.version().get(), credential.version().get() + 1);
    assert_custom_metadata(&store, &rotated).await;
}

#[tokio::test]
#[ignore = "requires dev OpenBao from devops/docker/compose"]
async fn openbao_dev_server_roundtrips_precise_value() {
    let address = SystemEnv
        .var("OPENBAO_ADDR")
        .unwrap_or_else(|_| "http://openbao.trogonai.orb.local:8200".to_string());
    let token = SystemEnv
        .var("OPENBAO_TOKEN")
        .unwrap_or_else(|_| "local-dev-root-token".to_string());
    let store = OpenBaoSecretStore::new(address, token, OpenBaoTransport::PlaintextAllowed).unwrap();
    let credential = assert_roundtrip(&store).await;
    println!(
        "{}",
        json!({
            "credential_ref": credential.to_string(),
            "input": TEST_INPUT,
            "output": TEST_INPUT,
            "data_path": store.data_path(&credential.key()),
            "metadata_path": store.metadata_path(&credential.key()),
        })
    );
}

#[tokio::test]
async fn metadata_treats_a_scheduled_deletion_as_not_yet_revoked() {
    let openbao = FakeOpenBao::start(Some(json!({
        "current_version": 1,
        "versions": {
            "1": { "deletion_time": "2999-01-01T00:00:00Z", "destroyed": false },
        },
    })))
    .await;

    let metadata = openbao
        .store()
        .metadata(&discord_bot_token(CredentialVersion::initial()))
        .await
        .unwrap();

    assert_eq!(metadata.status(), CredentialStatus::Active);
}

#[tokio::test]
async fn metadata_with_an_unparseable_deletion_time_is_a_backend_outage() {
    let openbao = FakeOpenBao::start(Some(json!({
        "current_version": 1,
        "versions": {
            "1": { "deletion_time": "yesterday", "destroyed": false },
        },
    })))
    .await;

    let error = openbao
        .store()
        .metadata(&discord_bot_token(CredentialVersion::initial()))
        .await
        .unwrap_err();

    assert!(matches!(error, SecretStoreError::BackendUnavailable { .. }));
}

#[tokio::test]
async fn redirects_are_not_followed_so_the_token_stays_with_openbao() {
    let elsewhere = FakeOpenBao::start(Some(metadata_with_previous_and_revoked_versions())).await;
    let location = format!("http://{}/v1/secret/metadata/stolen", elsewhere.address);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirector = listener.local_addr().unwrap();
    let app = Router::new().fallback(move || {
        let location = location.clone();
        async move {
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(axum::http::header::LOCATION, location)],
            )
                .into_response()
        }
    });
    tokio::spawn(axum::serve(listener, app).into_future());
    let store = OpenBaoSecretStore::new(
        format!("http://{redirector}"),
        OPENBAO_DEV_ROOT_TOKEN,
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();

    let error = store
        .metadata(&discord_bot_token(CredentialVersion::initial()))
        .await
        .unwrap_err();

    assert!(matches!(error, SecretStoreError::BackendUnavailable { .. }));
    assert!(elsewhere.requests.lock().await.is_empty());
}

#[tokio::test]
async fn put_returns_the_stored_version_when_custom_metadata_cannot_be_recorded() {
    let openbao = FakeOpenBao::start_rejecting_custom_metadata(None, json!({ "version": 1 })).await;
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);

    let credential = openbao
        .store()
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(credential, discord_bot_token(CredentialVersion::initial()));
    assert_eq!(openbao.posted_to(OpenBaoEndpoint::Data).await.len(), 1);
    assert_eq!(openbao.posted_to(OpenBaoEndpoint::Metadata).await.len(), 1);
}

#[tokio::test]
async fn rotate_returns_the_stored_version_when_custom_metadata_cannot_be_recorded() {
    let openbao =
        FakeOpenBao::start_rejecting_custom_metadata(Some(metadata_with_one_active_version()), json!({ "version": 2 }))
            .await;
    let credential = discord_bot_token(CredentialVersion::initial());

    let rotated = openbao
        .store()
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap();

    assert_eq!(rotated.version().get(), 2);
    assert_eq!(openbao.posted_to(OpenBaoEndpoint::Data).await.len(), 1);
    assert_eq!(openbao.posted_to(OpenBaoEndpoint::Metadata).await.len(), 1);
}

#[test]
fn mount_rejects_dot_path_segments() {
    assert_eq!(OpenBaoMount::new("."), Err(OpenBaoMountError::DotSegment));
    assert_eq!(OpenBaoMount::new(".."), Err(OpenBaoMountError::DotSegment));
}

fn metadata_with_one_active_version() -> Value {
    json!({
        "current_version": 1,
        "versions": { "1": { "deletion_time": "", "destroyed": false } },
    })
}

#[tokio::test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "display redaction is the contract under test; typed variants separately prove error classification"
    )
)]
async fn a_malformed_read_never_quotes_the_secret_in_its_error() {
    // A value stored with the wrong type still holds the secret; serde's own
    // message for it is "invalid type: integer `739182465`, expected a string".
    let secret = 739_182_465_u64;
    let openbao = ScriptedOpenBao::start([
        (StatusCode::OK, json!({ "data": metadata_with_one_active_version() })),
        (StatusCode::OK, json!({ "data": { "data": { "value": secret } } })),
    ])
    .await;
    let store = OpenBaoSecretStore::new(
        openbao.address(),
        OPENBAO_DEV_ROOT_TOKEN,
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();

    let error = store
        .get(&discord_bot_token(CredentialVersion::initial()))
        .await
        .unwrap_err();

    assert!(matches!(error, SecretStoreError::BackendUnavailable { .. }));
    assert!(!error.to_string().contains(&secret.to_string()), "{error}");
    assert!(!format!("{error:?}").contains(&secret.to_string()), "{error:?}");
}

#[tokio::test]
async fn rotate_writes_with_check_and_set_on_the_version_it_checked() {
    let openbao = FakeOpenBao::start_with(
        Some(json!({
            "current_version": 3,
            "versions": {
                "1": { "deletion_time": "", "destroyed": false },
                "2": { "deletion_time": "", "destroyed": false },
                "3": { "deletion_time": "", "destroyed": false },
            },
        })),
        None,
        Some(json!({ "version": 4 })),
        None,
    )
    .await;
    let credential = discord_bot_token(CredentialVersion::new(3).unwrap());

    let rotated = openbao
        .store()
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap();

    assert_eq!(rotated.version().get(), 4);
    let writes = openbao.posted_to(OpenBaoEndpoint::Data).await;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["options"]["cas"], json!(3), "{}", writes[0]);
}

#[tokio::test]
async fn a_rotation_refused_for_another_reason_is_not_reported_as_superseded() {
    let openbao = FakeOpenBao::start_with(
        Some(metadata_with_one_active_version()),
        None,
        None,
        Some((StatusCode::BAD_REQUEST, r#"{"errors":["no handler for route"]}"#)),
    )
    .await;

    let error = openbao
        .store()
        .rotate(
            &discord_bot_token(CredentialVersion::initial()),
            SecretString::new("Bot new-token").unwrap(),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(error, SecretStoreError::BackendUnavailable { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_path_prefix_in_the_address_is_kept() {
    let openbao = FakeOpenBao::start(Some(metadata_with_one_active_version())).await;
    let store = OpenBaoSecretStore::new(
        format!("http://{}/openbao/", openbao.address),
        OPENBAO_DEV_ROOT_TOKEN,
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();

    let metadata = store.metadata(&discord_bot_token(CredentialVersion::initial())).await;

    let paths: Vec<String> = openbao.requests.lock().await.iter().map(|r| r.path.clone()).collect();
    assert!(!paths.is_empty());
    assert!(paths.iter().all(|path| path.starts_with("/openbao/v1/")), "{paths:?}");
    assert!(metadata.is_ok(), "{metadata:?}");
}

#[tokio::test]
async fn a_path_prefix_without_a_trailing_slash_is_kept() {
    let openbao = FakeOpenBao::start(Some(metadata_with_one_active_version())).await;
    let store = OpenBaoSecretStore::new(
        format!("http://{}/openbao", openbao.address),
        OPENBAO_DEV_ROOT_TOKEN,
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();

    let metadata = store.metadata(&discord_bot_token(CredentialVersion::initial())).await;

    let paths: Vec<String> = openbao.requests.lock().await.iter().map(|r| r.path.clone()).collect();
    assert!(!paths.is_empty());
    assert!(paths.iter().all(|path| path.starts_with("/openbao/v1/")), "{paths:?}");
    assert!(metadata.is_ok(), "{metadata:?}");
}

/// Joining an API path drops the address's query and fragment, and a slash
/// appended to the raw text would land in them instead of the path.
#[test]
fn an_address_with_a_query_or_fragment_is_refused() {
    for address in [
        "https://proxy.example/openbao?tenant=a",
        "https://proxy.example/openbao#top",
    ] {
        let error =
            OpenBaoSecretStore::new(address, OPENBAO_DEV_ROOT_TOKEN, OpenBaoTransport::TlsRequired).unwrap_err();

        assert!(
            matches!(error, OpenBaoSecretStoreConfigError::AddressQueryOrFragment),
            "{address}: {error:?}"
        );
    }
}

/// Concurrent rotations of the same active version: without check-and-set
/// every one of them writes a new version and reports success, so all but the
/// last caller hold a version that is already superseded.
#[tokio::test]
async fn openbao_testcontainer_admits_one_of_several_concurrent_rotations() {
    const ROTATIONS: usize = 8;
    let server = OpenBaoServer::start().await;
    let store = Arc::new(server.store());
    let credential = assert_roundtrip(&store).await;

    let barrier = Arc::new(tokio::sync::Barrier::new(ROTATIONS));
    let rotations: Vec<_> = (0..ROTATIONS)
        .map(|n| {
            let (store, barrier, credential) = (store.clone(), barrier.clone(), credential.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                store
                    .rotate(&credential, SecretString::new(format!("rotated-{n}")).unwrap())
                    .await
            })
        })
        .collect();
    let mut admitted = Vec::new();
    for rotation in rotations {
        match rotation.await.unwrap() {
            Ok(rotated) => admitted.push(rotated),
            Err(SecretStoreError::Unwritable {
                status: CredentialStatus::Previous,
                ..
            }) => {}
            Err(other) => panic!("a refused rotation must report a superseded version, got {other}"),
        }
    }

    assert_eq!(admitted.len(), 1, "admitted {admitted:?}");
    let current = store.openbao_metadata(&credential).await.unwrap().data.current_version;
    assert_eq!(admitted[0].version().get(), current);
}

fn token_set_owner() -> CredentialOwnerId {
    CredentialOwnerId::new("tenant-1").unwrap()
}

fn live_locator() -> TokenSetLocator {
    TokenSetLocator::live(token_set_owner(), crate::TokenSetId::new("live-ref-1").unwrap())
}

fn staged_locator() -> TokenSetLocator {
    TokenSetLocator::staged(token_set_owner(), crate::TokenSetId::new("attempt-1").unwrap())
}

fn token_set_audit() -> AuditCorrelationId {
    AuditCorrelationId::new("fixture-token-set").unwrap()
}

fn token_set_metadata(current_version: u64, cas_required: bool, max_versions: u64, versions: Value) -> Value {
    json!({
        "current_version": current_version,
        "cas_required": cas_required,
        "max_versions": max_versions,
        "versions": versions,
    })
}

fn active_version() -> Value {
    json!({ "deletion_time": "", "destroyed": false })
}

#[test]
fn token_set_paths_stay_on_the_adr_0095_subtree() {
    let store = OpenBaoSecretStore::new(
        "http://openbao.example:8200",
        OPENBAO_DEV_ROOT_TOKEN,
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();
    let live = live_locator();
    let staged = staged_locator();

    assert_eq!(
        store.token_set_data_path(&live),
        "secret/data/trogonai/tenant-1/token-sets/live-ref-1"
    );
    assert_eq!(
        store.token_set_metadata_path(&live),
        "secret/metadata/trogonai/tenant-1/token-sets/live-ref-1"
    );
    assert_eq!(
        store.token_set_data_path(&staged),
        "secret/data/trogonai/tenant-1/token-sets/staged/attempt-1"
    );

    let legacy = discord_bot_token(CredentialVersion::initial());
    assert_eq!(
        store.data_path(&legacy.key()),
        format!("secret/data/trogonai/tenant-1/credentials/{}", legacy.id())
    );
}

#[tokio::test]
async fn staged_create_provisions_max_versions_one_and_writes_cas_zero() {
    let openbao = FakeOpenBao::start_for_token_set(
        None,
        Some(token_set_metadata(0, false, 1, json!({}))),
        None,
        Some(json!({ "version": 1 })),
        None,
        None,
        None,
    )
    .await;
    let locator = staged_locator();

    let written = openbao
        .store()
        .create_token_set(
            &locator,
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Staged,
            &token_set_audit(),
        )
        .await
        .unwrap();

    assert_eq!(written, TokenSetRef::new(locator.clone(), CredentialVersion::initial()));
    assert_eq!(
        openbao
            .requests_to("/v1/secret/metadata/trogonai/tenant-1/token-sets/staged/attempt-1")
            .await,
        vec![(Method::POST, json!({ "max_versions": 1 }))]
    );
    assert_eq!(
        openbao
            .requests_to("/v1/secret/data/trogonai/tenant-1/token-sets/staged/attempt-1")
            .await,
        vec![(
            Method::POST,
            json!({ "options": { "cas": 0 }, "data": { "value": "staged-envelope" } })
        )]
    );
}

#[tokio::test]
async fn live_create_provisions_cas_required_and_two_versions() {
    let openbao = FakeOpenBao::start_for_token_set(
        None,
        Some(token_set_metadata(0, true, 2, json!({}))),
        None,
        Some(json!({ "version": 1 })),
        None,
        None,
        None,
    )
    .await;
    let locator = live_locator();

    let written = openbao
        .store()
        .create_token_set(
            &locator,
            SecretString::new("live-envelope").unwrap(),
            TokenSetCreatePolicy::Live,
            &token_set_audit(),
        )
        .await
        .unwrap();

    assert_eq!(written.version(), CredentialVersion::initial());
    assert_eq!(
        openbao
            .requests_to("/v1/secret/metadata/trogonai/tenant-1/token-sets/live-ref-1")
            .await,
        vec![(Method::POST, json!({ "cas_required": true, "max_versions": 2 }))]
    );
    assert_eq!(
        openbao
            .requests_to("/v1/secret/data/trogonai/tenant-1/token-sets/live-ref-1")
            .await,
        vec![(
            Method::POST,
            json!({ "options": { "cas": 0 }, "data": { "value": "live-envelope" } })
        )]
    );
}

#[tokio::test]
async fn create_refuses_a_policy_that_does_not_match_the_locator() {
    let openbao =
        FakeOpenBao::start_for_token_set(None, None, None, Some(json!({ "version": 1 })), None, None, None).await;

    let error = openbao
        .store()
        .create_token_set(
            &staged_locator(),
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Live,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error,
        TokenSetCreateError::StoragePolicy {
            policy: TokenSetCreatePolicy::Staged
        }
    );
    assert!(openbao.requests.lock().await.is_empty());
}

#[tokio::test]
async fn staged_create_rejects_conflicting_metadata_without_writing_data() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(0, false, 2, json!({}))),
        None,
        None,
        Some(json!({ "version": 1 })),
        None,
        None,
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &staged_locator(),
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Staged,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error,
        TokenSetCreateError::StoragePolicy {
            policy: TokenSetCreatePolicy::Staged
        }
    );
    assert!(openbao.requests_to("/v1/secret/data/").await.is_empty());
}

#[tokio::test]
async fn live_create_rejects_metadata_without_cas_required() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(0, false, 2, json!({}))),
        None,
        None,
        Some(json!({ "version": 1 })),
        None,
        None,
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &live_locator(),
            SecretString::new("live-envelope").unwrap(),
            TokenSetCreatePolicy::Live,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error,
        TokenSetCreateError::StoragePolicy {
            policy: TokenSetCreatePolicy::Live
        }
    );
    assert!(openbao.requests_to("/v1/secret/data/").await.is_empty());
}

#[tokio::test]
async fn create_reports_already_exists_only_from_metadata_evidence() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(1, false, 1, json!({ "1": active_version() }))),
        None,
        None,
        Some(json!({ "version": 1 })),
        None,
        None,
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &staged_locator(),
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Staged,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, TokenSetCreateError::AlreadyExists);
    assert!(openbao.requests_to("/v1/secret/data/").await.is_empty());
}

#[tokio::test]
async fn create_treats_versionless_metadata_with_versions_as_conflicting() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(0, false, 1, json!({ "1": active_version() }))),
        None,
        None,
        Some(json!({ "version": 1 })),
        None,
        None,
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &staged_locator(),
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Staged,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error,
        TokenSetCreateError::StoragePolicy {
            policy: TokenSetCreatePolicy::Staged
        }
    );
    assert!(openbao.requests_to("/v1/secret/data/").await.is_empty());
}

#[tokio::test]
async fn create_reports_already_exists_after_an_authoritative_cas_conflict() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(0, false, 1, json!({}))),
        None,
        Some(token_set_metadata(1, false, 1, json!({ "1": active_version() }))),
        None,
        Some((StatusCode::BAD_REQUEST, "check-and-set parameter did not match")),
        None,
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &staged_locator(),
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Staged,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, TokenSetCreateError::AlreadyExists);
}

#[tokio::test]
async fn create_does_not_call_a_bare_bad_request_already_exists() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(0, false, 1, json!({}))),
        None,
        Some(token_set_metadata(0, false, 1, json!({}))),
        None,
        Some((StatusCode::BAD_REQUEST, "malformed request")),
        None,
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &staged_locator(),
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Staged,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, TokenSetCreateError::OutcomeUnknown);
}

#[tokio::test]
async fn create_requires_the_exact_version_one_acknowledgement() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(0, false, 1, json!({}))),
        None,
        None,
        Some(json!({ "version": 2 })),
        None,
        None,
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &staged_locator(),
            SecretString::new("staged-envelope").unwrap(),
            TokenSetCreatePolicy::Staged,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, TokenSetCreateError::OutcomeUnknown);
}

#[tokio::test]
async fn create_stops_when_metadata_cannot_be_provisioned() {
    let openbao = FakeOpenBao::start_for_token_set(
        None,
        None,
        None,
        Some(json!({ "version": 1 })),
        None,
        Some((StatusCode::FORBIDDEN, "permission denied")),
        None,
    )
    .await;

    let error = openbao
        .store()
        .create_token_set(
            &live_locator(),
            SecretString::new("live-envelope").unwrap(),
            TokenSetCreatePolicy::Live,
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, TokenSetCreateError::Unavailable);
    assert!(openbao.requests_to("/v1/secret/data/").await.is_empty());
}

#[tokio::test]
async fn token_set_cas_writes_the_same_token_set_path() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(1, true, 2, json!({ "1": active_version() }))),
        None,
        None,
        Some(json!({ "version": 2 })),
        None,
        None,
        None,
    )
    .await;
    let locator = live_locator();
    let expected = TokenSetRef::new(locator.clone(), CredentialVersion::initial());

    let written = openbao
        .store()
        .compare_and_set_token_set(
            &expected,
            SecretString::new("next-envelope").unwrap(),
            &token_set_audit(),
        )
        .await
        .unwrap();

    assert_eq!(written, TokenSetRef::new(locator, CredentialVersion::new(2).unwrap()));
    assert_eq!(
        openbao
            .requests_to("/v1/secret/data/trogonai/tenant-1/token-sets/live-ref-1")
            .await,
        vec![(
            Method::POST,
            json!({ "options": { "cas": 1 }, "data": { "value": "next-envelope" } })
        )]
    );
}

#[tokio::test]
async fn token_set_cas_refuses_a_staged_locator() {
    let openbao =
        FakeOpenBao::start_for_token_set(None, None, None, Some(json!({ "version": 2 })), None, None, None).await;
    let expected = TokenSetRef::new(staged_locator(), CredentialVersion::initial());

    let error = openbao
        .store()
        .compare_and_set_token_set(
            &expected,
            SecretString::new("next-envelope").unwrap(),
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, SecretStoreCasError::StoragePolicy);
    assert!(openbao.requests.lock().await.is_empty());
}

#[tokio::test]
async fn token_set_cas_requires_the_live_storage_policy() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(1, false, 2, json!({ "1": active_version() }))),
        None,
        None,
        Some(json!({ "version": 2 })),
        None,
        None,
        None,
    )
    .await;
    let expected = TokenSetRef::new(live_locator(), CredentialVersion::initial());

    let error = openbao
        .store()
        .compare_and_set_token_set(
            &expected,
            SecretString::new("next-envelope").unwrap(),
            &token_set_audit(),
        )
        .await
        .unwrap_err();

    assert_eq!(error, SecretStoreCasError::StoragePolicy);
    assert!(openbao.requests_to("/v1/secret/data/").await.is_empty());
}

#[tokio::test]
async fn token_set_read_uses_the_exact_path_and_version() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(1, true, 2, json!({ "1": active_version() }))),
        None,
        None,
        None,
        None,
        None,
        Some(json!({ "value": "live-token" })),
    )
    .await;
    let token_set = TokenSetRef::new(live_locator(), CredentialVersion::initial());

    let material = openbao
        .store()
        .get_token_set(&token_set, &token_set_audit())
        .await
        .unwrap();

    assert_eq!(material.as_plaintext().unwrap().as_str(), "live-token");
    let requests = openbao.requests.lock().await;
    let read = requests
        .iter()
        .find(|request| {
            request.method == Method::GET && request.path == "/v1/secret/data/trogonai/tenant-1/token-sets/live-ref-1"
        })
        .expect("token-set data read");
    assert_eq!(read.query.as_deref(), Some("version=1"));
}

#[tokio::test]
async fn token_set_read_of_a_destroyed_version_is_unreadable() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(
            2,
            true,
            2,
            json!({
                "1": { "deletion_time": "", "destroyed": true },
                "2": active_version(),
            }),
        )),
        None,
        None,
        None,
        None,
        None,
        Some(json!({ "value": "live-token" })),
    )
    .await;
    let token_set = TokenSetRef::new(live_locator(), CredentialVersion::initial());

    let error = openbao
        .store()
        .get_token_set(&token_set, &token_set_audit())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        TokenSetStoreError::Unreadable {
            status: CredentialStatus::Destroyed,
            ..
        }
    ));
}

#[tokio::test]
async fn token_set_destroy_uses_the_token_set_path() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(1, false, 1, json!({ "1": active_version() }))),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    let token_set = TokenSetRef::new(staged_locator(), CredentialVersion::initial());

    openbao
        .store()
        .destroy_token_set(&token_set, &SecretDestroyReason::new("stage discarded").unwrap())
        .await
        .unwrap();

    assert_eq!(
        openbao
            .requests_to("/v1/secret/destroy/trogonai/tenant-1/token-sets/staged/attempt-1")
            .await,
        vec![(Method::POST, json!({ "versions": [1] }))]
    );
}

#[tokio::test]
async fn token_set_destroy_requires_the_exact_version() {
    let openbao = FakeOpenBao::start_for_token_set(
        Some(token_set_metadata(2, false, 1, json!({ "2": active_version() }))),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    let token_set = TokenSetRef::new(staged_locator(), CredentialVersion::initial());

    let error = openbao
        .store()
        .destroy_token_set(&token_set, &SecretDestroyReason::new("stage discarded").unwrap())
        .await
        .unwrap_err();

    assert!(matches!(error, TokenSetStoreError::VersionMissing { .. }));
    assert!(openbao.requests_to("/v1/secret/destroy/").await.is_empty());
}

#[tokio::test]
async fn openbao_token_set_create_and_cas_use_the_same_subtree() {
    let server = OpenBaoServer::start().await;
    let store = server.store();
    let audit = token_set_audit();
    let client = reqwest::Client::new();

    let staged = staged_locator();
    let staged_ref = store
        .create_token_set(
            &staged,
            SecretString::new("staged-one").unwrap(),
            TokenSetCreatePolicy::Staged,
            &audit,
        )
        .await
        .unwrap();
    assert_eq!(
        staged_ref,
        TokenSetRef::new(staged.clone(), CredentialVersion::initial())
    );
    assert_eq!(
        store
            .create_token_set(
                &staged,
                SecretString::new("staged-two").unwrap(),
                TokenSetCreatePolicy::Staged,
                &audit,
            )
            .await
            .unwrap_err(),
        TokenSetCreateError::AlreadyExists
    );
    assert_eq!(
        store
            .get_token_set(&staged_ref, &audit)
            .await
            .unwrap()
            .as_plaintext()
            .unwrap()
            .as_str(),
        "staged-one"
    );

    let live = live_locator();
    let live_ref = store
        .create_token_set(
            &live,
            SecretString::new("live-one").unwrap(),
            TokenSetCreatePolicy::Live,
            &audit,
        )
        .await
        .unwrap();
    let next = store
        .compare_and_set_token_set(&live_ref, SecretString::new("live-two").unwrap(), &audit)
        .await
        .unwrap();
    assert_eq!(next.version().get(), 2);
    assert_eq!(
        store
            .get_token_set(&live_ref, &audit)
            .await
            .unwrap()
            .as_plaintext()
            .unwrap()
            .as_str(),
        "live-one"
    );
    assert_eq!(
        store
            .get_token_set(&next, &audit)
            .await
            .unwrap()
            .as_plaintext()
            .unwrap()
            .as_str(),
        "live-two"
    );

    let live_metadata_url = format!("{}/v1/{}", server.address, store.token_set_metadata_path(&live));
    let live_metadata: Value = client
        .get(live_metadata_url)
        .header("X-Vault-Token", OPENBAO_DEV_ROOT_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(live_metadata["data"]["cas_required"], true);
    assert_eq!(live_metadata["data"]["max_versions"], 2);

    let staged_metadata_url = format!("{}/v1/{}", server.address, store.token_set_metadata_path(&staged));
    let staged_metadata: Value = client
        .get(staged_metadata_url)
        .header("X-Vault-Token", OPENBAO_DEV_ROOT_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(staged_metadata["data"]["max_versions"], 1);
}
