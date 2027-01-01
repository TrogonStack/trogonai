#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_nats::{ConnectOptions, HeaderMap};
use axum::extract::State;
use axum::http::{HeaderMap as HttpHeaderMap, header::AUTHORIZATION};
use axum::routing::post;
use axum::{Json, Router};
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use futures::StreamExt as _;
use grpc_nats_micro::ContentType;
use grpc_nats_micro::constants::HEADER_CONTENT_TYPE;
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_connector_relay::{
    AcceptanceAcknowledgement, AcquisitionOutcome, AdmittedInvocation, BrokerAcquisitionClient,
    BrokerAcquisitionConfig, BrokerMethod, BrokerOnlyAcquisition, BrokerRoute, BrokerServiceXkey, ExecutorXkey,
    HttpRelayExecutor, LinearProviderTransport, LinearReadClient, LinearReadError, McpToolExecutor,
    ProviderHttpResponse, RequestDigest, SealedCredentialError,
};
use trogon_nats::test_support::CoreTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence as AccessExpiryEvidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, ApiDestinationId, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName,
    Digest, HttpTransportProfile, InvocationId, ProjectResourceParent, ProxyBinding, ProxyBindingId, ProxyBindingRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquireCredentialResponse, AcquiredAccessMetadata, AcquisitionId, AcquisitionPurpose,
    AcquisitionRef, AcquisitionStatus, ConnectorCredentialUse, CredentialReply, GetCredentialAcquisitionRequest,
    GetCredentialAcquisitionResponse, SealedCredentialReply, acquire_credential_response, acquisition_purpose,
    acquisition_status, connector_credential_use, credential_reply, get_credential_acquisition_response,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

const SERVICE: &str = "connection-relay";
const PROJECT: &str = "execution";
const GRANT: &str = "grant-1";
const BINDING: &str = "binding-1";
const INVOCATION: &str = "invocation-1";
const CORRELATION: &str = "correlation-1";

fn request() -> AcquireCredentialRequest {
    AcquireCredentialRequest {
        r#use: ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: ConnectionGrantRef {
                        grant_id: ConnectionGrantId {
                            value: GRANT.to_owned(),
                        }
                        .into(),
                        resource_parent: ProjectResourceParent {
                            project_id: ProjectId {
                                value: PROJECT.to_owned(),
                            }
                            .into(),
                        }
                        .into(),
                    }
                    .into(),
                    binding_id: ProxyBindingId {
                        value: BINDING.to_owned(),
                    }
                    .into(),
                },
            ))),
        }
        .into(),
        invocation_id: InvocationId {
            value: INVOCATION.to_owned(),
        }
        .into(),
        correlation_id: AuditCorrelationId {
            value: CORRELATION.to_owned(),
        }
        .into(),
        purpose: AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }
        .into(),
    }
}

fn acquisition_ref(tenant: &str) -> AcquisitionRef {
    let mut hasher = Sha256::new();
    for field in [
        "trogon/credential-broker/acquisition/v1",
        tenant,
        PROJECT,
        GRANT,
        INVOCATION,
    ] {
        let bytes = field.as_bytes();
        hasher.update((bytes.len() as u32).to_be_bytes());
        hasher.update(bytes);
    }
    AcquisitionRef {
        tenant_id: NodeId {
            value: tenant.to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: PROJECT.to_owned(),
            }
            .into(),
        }
        .into(),
        acquisition_id: AcquisitionId {
            sha256: hasher.finalize().to_vec(),
        }
        .into(),
    }
}

fn granted_use() -> GrantedUse {
    GrantedUse {
        session_id: SessionId {
            value: "session-1".to_owned(),
        }
        .into(),
        execution_attempt_id: "attempt-1".to_owned(),
        plan_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        grant_ref: ConnectionGrantRef {
            grant_id: ConnectionGrantId {
                value: GRANT.to_owned(),
            }
            .into(),
            resource_parent: ProjectResourceParent {
                project_id: ProjectId {
                    value: PROJECT.to_owned(),
                }
                .into(),
            }
            .into(),
        }
        .into(),
    }
}

fn proxy_binding() -> ProxyBinding {
    ProxyBinding {
        binding_id: ProxyBindingId {
            value: BINDING.to_owned(),
        }
        .into(),
        relay_origin: "https://relay.example.invalid".to_owned(),
        upstream: EgressHost {
            host: "api.linear.app".to_owned(),
            port: 443,
        }
        .into(),
        credential_role: CredentialRoleName {
            value: "access".to_owned(),
        }
        .into(),
        api_destination_id: ApiDestinationId {
            value: "api".to_owned(),
        }
        .into(),
        transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
    }
}

fn mcp_grant() -> McpGrantRef {
    McpGrantRef {
        binding_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::McpBindingId {
            value: BINDING.to_owned(),
        }
        .into(),
        grant_ref: ConnectionGrantRef {
            grant_id: ConnectionGrantId {
                value: GRANT.to_owned(),
            }
            .into(),
            resource_parent: ProjectResourceParent {
                project_id: ProjectId {
                    value: PROJECT.to_owned(),
                }
                .into(),
            }
            .into(),
        }
        .into(),
        credential_role: CredentialRoleName {
            value: "access".to_owned(),
        }
        .into(),
    }
}

fn admission(use_binding: ConnectorCredentialUse) -> AdmittedInvocation {
    AdmittedInvocation::from_acknowledged(
        granted_use(),
        use_binding,
        InvocationId {
            value: INVOCATION.to_owned(),
        },
        AuditCorrelationId {
            value: CORRELATION.to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
        AcceptanceAcknowledgement::from_durable_ack(
            "connection-proxy-audit-v1/acceptance",
            "connection-audit",
            1,
            InvocationId {
                value: INVOCATION.to_owned(),
            },
            AuditCorrelationId {
                value: CORRELATION.to_owned(),
            },
        )
        .unwrap(),
    )
    .unwrap()
}

struct Fixture {
    broker_xkey: XKey,
    executor_public: String,
    tenant: String,
    wrong_acquisition: bool,
    wrong_digest: bool,
    acquires: AtomicUsize,
    gets: AtomicUsize,
}

impl Fixture {
    fn acquire_reply(&self, _request: &AcquireCredentialRequest, original_payload: &[u8]) -> AcquireCredentialResponse {
        self.acquires.fetch_add(1, Ordering::SeqCst);
        let recipient = XKey::from_public_key(&self.executor_public).unwrap();
        let mut acquisition = acquisition_ref(&self.tenant);
        if self.wrong_acquisition {
            acquisition.acquisition_id = AcquisitionId { sha256: vec![0; 32] }.into();
        }
        let mut request_digest = RequestDigest::of(original_payload).as_digest().clone();
        if self.wrong_digest {
            request_digest.value = vec![0; 32];
        }
        let reply = CredentialReply {
            acquisition_ref: acquisition.into(),
            request_digest: request_digest.into(),
            access_metadata: AcquiredAccessMetadata {
                credential_generation: 7,
                provider_expiry: AccessExpiry {
                    evidence: Some(AccessExpiryEvidence::Unknown(Box::default())),
                }
                .into(),
                valid_until: Timestamp {
                    seconds: 4_000_000_000,
                    nanos: 0,
                    ..Default::default()
                }
                .into(),
            }
            .into(),
            credential: Some(credential_reply::Credential::AccessCredential(
                b"linear-read-token".to_vec(),
            )),
        };
        let sealed = self.broker_xkey.seal(&reply.encode_to_vec(), &recipient).unwrap();
        AcquireCredentialResponse {
            result: Some(acquire_credential_response::Result::Credential(Box::new(
                SealedCredentialReply {
                    xkey_sealed_reply: sealed,
                },
            ))),
        }
    }

    fn get_reply(&self) -> GetCredentialAcquisitionResponse {
        self.gets.fetch_add(1, Ordering::SeqCst);
        GetCredentialAcquisitionResponse {
            result: Some(get_credential_acquisition_response::Result::Status(Box::new(
                AcquisitionStatus {
                    acquisition_ref: acquisition_ref(&self.tenant).into(),
                    custody: Some(acquisition_status::Custody::Pending(
                        trogonai_credential_broker_proto::v1alpha1::AcquisitionPendingStage::ACQUISITION_PENDING_STAGE_ACCEPTED.into(),
                    )),
                },
            ))),
        }
    }
}

async fn send<M: buffa::Message>(client: &async_nats::Client, reply: async_nats::Subject, message: M) {
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
    client
        .publish_with_headers(reply, headers, message.encode_to_vec().into())
        .await
        .unwrap();
}

async fn serve_fixture(client: async_nats::Client, fixture: Arc<Fixture>, ready: oneshot::Sender<()>) {
    let mut acquire = client
        .subscribe("*.secrets-broker.v1.service.*.CredentialBrokerService.AcquireCredential")
        .await
        .unwrap();
    let mut get = client
        .subscribe("*.secrets-broker.v1.service.*.CredentialBrokerService.GetCredentialAcquisition")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let subject = client.new_inbox();
        let mut barrier = client
            .subscribe(subject.clone())
            .await
            .expect("subscribe to readiness inbox");
        client
            .publish(subject, Default::default())
            .await
            .expect("publish readiness message");
        barrier.next().await.expect("receive readiness message from NATS");
        barrier.unsubscribe().await.expect("unsubscribe from readiness inbox");
    })
    .await
    .expect("broker subscription readiness stayed bounded");
    let _ = ready.send(());
    loop {
        tokio::select! {
            message = acquire.next() => {
                let Some(message) = message else { return };
                let Some(reply) = message.reply else { continue };
                let request = AcquireCredentialRequest::decode_from_slice(&message.payload)
                    .unwrap_or_default();
                let response = fixture.acquire_reply(&request, &message.payload);
                send(&client, reply, response).await;
            }
            message = get.next() => {
                let Some(message) = message else { return };
                let Some(reply) = message.reply else { continue };
                send(&client, reply, fixture.get_reply()).await;
            }
        }
    }
}

struct Running {
    client: BrokerAcquisitionClient<async_nats::Client>,
    fixture: Arc<Fixture>,
    executor_user_seed: String,
    inbox_prefix: String,
    shutdown: CancellationToken,
    server: tokio::task::JoinHandle<()>,
    _nats: CoreTestServer,
}

struct ReqwestTransport {
    client: reqwest::Client,
    url: String,
}

type SeenRequests = Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>;

impl LinearProviderTransport for ReqwestTransport {
    type Error = reqwest::Error;

    async fn post_graphql(&self, bearer: &[u8], query: &'static str) -> Result<ProviderHttpResponse, Self::Error> {
        let response = self
            .client
            .post(&self.url)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", String::from_utf8_lossy(bearer)),
            )
            .json(&serde_json::json!({ "query": query }))
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.bytes().await?.to_vec();
        Ok(ProviderHttpResponse::new(status, body))
    }
}

async fn start_linear_fixture(response: serde_json::Value) -> (String, SeenRequests) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let state = (response, Arc::clone(&seen));
    let app = Router::new()
        .route(
            "/graphql",
            post(
                |State((response, seen)): State<(serde_json::Value, SeenRequests)>,
                 headers: HttpHeaderMap,
                 Json(request): Json<serde_json::Value>| async move {
                    let authorization = headers
                        .get(AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    seen.lock().unwrap().push((authorization, request));
                    Json(response)
                },
            ),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}/graphql"), seen)
}

impl Running {
    async fn start(executor_xkey: &ExecutorXkey) -> Self {
        Self::start_with(executor_xkey, |_| {}).await
    }

    async fn start_with(executor_xkey: &ExecutorXkey, configure: impl FnOnce(&mut Fixture)) -> Self {
        let tenant = KeyPair::new_account().public_key();
        let server_key = KeyPair::new_user();
        let executor_key = KeyPair::new_user();
        let tenant_key = KeyPair::new_user();
        let request_subject =
            format!("{tenant}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService.AcquireCredential");
        let get_subject =
            format!("{tenant}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService.GetCredentialAcquisition");
        let inbox_prefix = format!("_INBOX.{tenant}.service.{SERVICE}");
        let config = format!(
            r#"
            accounts {{
                PLATFORM {{
                    users: [
                        {{ nkey: "{}" }},
                        {{ nkey: "{}", permissions: {{
                            publish: ["{request_subject}", "{get_subject}"],
                            subscribe: ["{inbox_prefix}.>"]
                        }} }}
                    ]
                }}
                {tenant} {{
                    users: [{{ nkey: "{}" }}]
                }}
            }}
            "#,
            server_key.public_key(),
            executor_key.public_key(),
            tenant_key.public_key(),
        );
        let nats = CoreTestServer::start_with_config(&config).await;
        let server = ConnectOptions::new()
            .nkey(server_key.seed().unwrap())
            .connect(nats.address())
            .await
            .unwrap();
        let executor = ConnectOptions::new()
            .nkey(executor_key.seed().unwrap())
            .custom_inbox_prefix(&inbox_prefix)
            .connect(nats.address())
            .await
            .unwrap();
        let mut fixture = Fixture {
            broker_xkey: XKey::new(),
            executor_public: executor_xkey.public_key(),
            tenant: tenant.clone(),
            wrong_acquisition: false,
            wrong_digest: false,
            acquires: AtomicUsize::new(0),
            gets: AtomicUsize::new(0),
        };
        configure(&mut fixture);
        let fixture = Arc::new(fixture);
        let shutdown = CancellationToken::new();
        let (ready_tx, ready_rx) = oneshot::channel();
        let serving = tokio::spawn(serve_fixture(server, Arc::clone(&fixture), ready_tx));
        ready_rx.await.unwrap();
        let route = BrokerRoute::new(&tenant, SERVICE).unwrap();
        let config = BrokerAcquisitionConfig::new(
            route,
            BrokerServiceXkey::from_public_key(&fixture.broker_xkey.public_key()).unwrap(),
            executor_xkey.clone(),
            Duration::from_secs(5),
        )
        .unwrap();
        let client = BrokerAcquisitionClient::new(executor, config);
        Self {
            client,
            fixture,
            executor_user_seed: executor_key.seed().unwrap(),
            inbox_prefix,
            shutdown,
            server: serving,
            _nats: nats,
        }
    }

    async fn reconnect(&self, config: BrokerAcquisitionConfig) -> BrokerAcquisitionClient<async_nats::Client> {
        let executor = ConnectOptions::new()
            .nkey(self.executor_user_seed.clone())
            .custom_inbox_prefix(&self.inbox_prefix)
            .connect(self._nats.address())
            .await
            .unwrap();
        BrokerAcquisitionClient::new(executor, config)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.server.abort();
    }
}

#[tokio::test]
async fn acquires_and_opens_a_sealed_reply_on_the_scoped_route() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;
    let outcome = running.client.acquire(&request()).await.unwrap();
    let AcquisitionOutcome::Credential(credential) = outcome else {
        panic!("expected credential");
    };
    assert_eq!(credential.credential_generation(), 7);
    assert_eq!(credential.material().as_bearer(), Some(b"linear-read-token".as_slice()));
    assert_eq!(credential.acquisition_ref(), &acquisition_ref(&running.fixture.tenant));
    assert_eq!(running.fixture.acquires.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reads_redacted_status_without_material() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;
    let status = running
        .client
        .get(&GetCredentialAcquisitionRequest {
            acquisition_ref: acquisition_ref(&running.fixture.tenant).into(),
        })
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(status.custody, Some(acquisition_status::Custody::Pending(_))));
    assert_eq!(running.fixture.gets.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn status_for_another_acquisition_fails_closed() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;
    let mut other = acquisition_ref(&running.fixture.tenant);
    other.acquisition_id = AcquisitionId { sha256: vec![0; 32] }.into();
    let error = running
        .client
        .get(&GetCredentialAcquisitionRequest {
            acquisition_ref: other.into(),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            trogon_connector_relay::AcquisitionClientError::StatusAcquisitionMismatch
        ),
        "unexpected status response error: {error:?}"
    );
}

#[tokio::test]
async fn status_requires_an_acquisition_reference() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;
    let error = running
        .client
        .get(&GetCredentialAcquisitionRequest::default())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        trogon_connector_relay::AcquisitionClientError::ExpectedAcquisition(
            trogon_connector_relay::ExpectedAcquisitionError::MissingAcquisitionRef
        )
    ));
}

#[tokio::test]
async fn a_reply_from_an_unpinned_sender_fails_closed() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;
    let config = BrokerAcquisitionConfig::new(
        BrokerRoute::new(&running.fixture.tenant, SERVICE).unwrap(),
        BrokerServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
        executor_xkey,
        Duration::from_secs(5),
    )
    .unwrap();
    let client = running.reconnect(config).await;
    let error = client.acquire(&request()).await.unwrap_err();
    assert!(matches!(
        error,
        trogon_connector_relay::AcquisitionClientError::SealedCredential(SealedCredentialError::NotOpened)
    ));
}

#[tokio::test]
async fn a_reply_for_another_acquisition_fails_closed() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start_with(&executor_xkey, |fixture| fixture.wrong_acquisition = true).await;
    let error = running.client.acquire(&request()).await.unwrap_err();
    assert!(matches!(
        error,
        trogon_connector_relay::AcquisitionClientError::SealedCredential(SealedCredentialError::AcquisitionMismatch)
    ));
}

#[tokio::test]
async fn a_reply_for_different_request_bytes_fails_closed() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start_with(&executor_xkey, |fixture| fixture.wrong_digest = true).await;
    let error = running.client.acquire(&request()).await.unwrap_err();
    assert!(matches!(
        error,
        trogon_connector_relay::AcquisitionClientError::SealedCredential(SealedCredentialError::RequestDigestMismatch)
    ));
}

#[tokio::test]
async fn relay_and_mcp_entry_points_acquire_through_the_broker_only() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;

    let relay_config = BrokerAcquisitionConfig::new(
        BrokerRoute::new(&running.fixture.tenant, SERVICE).unwrap(),
        BrokerServiceXkey::from_public_key(&running.fixture.broker_xkey.public_key()).unwrap(),
        executor_xkey.clone(),
        Duration::from_secs(5),
    )
    .unwrap();
    let relay = HttpRelayExecutor::new(
        BrokerOnlyAcquisition::new(running.reconnect(relay_config).await),
        proxy_binding(),
        granted_use().grant_ref.as_option().unwrap().clone(),
    )
    .unwrap();
    let credential = relay
        .acquire_for(&admission(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: ConnectionGrantRef {
                        grant_id: ConnectionGrantId {
                            value: GRANT.to_owned(),
                        }
                        .into(),
                        resource_parent: ProjectResourceParent {
                            project_id: ProjectId {
                                value: PROJECT.to_owned(),
                            }
                            .into(),
                        }
                        .into(),
                    }
                    .into(),
                    binding_id: ProxyBindingId {
                        value: BINDING.to_owned(),
                    }
                    .into(),
                },
            ))),
        }))
        .await
        .unwrap();
    assert_eq!(credential.material().as_bearer(), Some(b"linear-read-token".as_slice()));

    let mcp_config = BrokerAcquisitionConfig::new(
        BrokerRoute::new(&running.fixture.tenant, SERVICE).unwrap(),
        BrokerServiceXkey::from_public_key(&running.fixture.broker_xkey.public_key()).unwrap(),
        executor_xkey,
        Duration::from_secs(5),
    )
    .unwrap();
    let mcp = McpToolExecutor::new(
        BrokerOnlyAcquisition::new(running.reconnect(mcp_config).await),
        mcp_grant(),
    )
    .unwrap();
    let credential = mcp
        .acquire_for(&admission(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::McpSession(Box::new(mcp_grant()))),
        }))
        .await
        .unwrap();
    assert_eq!(credential.material().as_bearer(), Some(b"linear-read-token".as_slice()));
}

#[tokio::test]
async fn linear_read_only_acceptance_uses_the_broker_credential_against_a_local_provider() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;
    let (url, seen) = start_linear_fixture(serde_json::json!({
        "data": { "viewer": { "id": "viewer-1", "organization": { "id": "org-1" } } }
    }))
    .await;
    let relay_config = BrokerAcquisitionConfig::new(
        BrokerRoute::new(&running.fixture.tenant, SERVICE).unwrap(),
        BrokerServiceXkey::from_public_key(&running.fixture.broker_xkey.public_key()).unwrap(),
        executor_xkey,
        Duration::from_secs(5),
    )
    .unwrap();
    let relay = HttpRelayExecutor::new(
        BrokerOnlyAcquisition::new(running.reconnect(relay_config).await),
        proxy_binding(),
        granted_use().grant_ref.as_option().unwrap().clone(),
    )
    .unwrap();
    let credential = relay
        .acquire_for(&admission(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: ConnectionGrantRef {
                        grant_id: ConnectionGrantId {
                            value: GRANT.to_owned(),
                        }
                        .into(),
                        resource_parent: ProjectResourceParent {
                            project_id: ProjectId {
                                value: PROJECT.to_owned(),
                            }
                            .into(),
                        }
                        .into(),
                    }
                    .into(),
                    binding_id: ProxyBindingId {
                        value: BINDING.to_owned(),
                    }
                    .into(),
                },
            ))),
        }))
        .await
        .unwrap();
    let identity = LinearReadClient::new(ReqwestTransport {
        client: reqwest::Client::new(),
        url,
    })
    .read_identity(&credential)
    .await
    .unwrap();
    assert_eq!(identity.viewer_id(), "viewer-1");
    assert_eq!(identity.organization_id(), "org-1");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "Bearer linear-read-token");
    assert_eq!(
        seen[0].1["query"],
        serde_json::Value::String(trogon_connector_relay::LINEAR_IDENTITY_QUERY.to_owned())
    );
}

#[tokio::test]
async fn linear_read_only_acceptance_refuses_graphql_errors() {
    let executor_xkey = ExecutorXkey::generate();
    let running = Running::start(&executor_xkey).await;
    let (url, _seen) = start_linear_fixture(serde_json::json!({
        "errors": [{ "message": "provider detail stays out of the result" }]
    }))
    .await;
    let relay_config = BrokerAcquisitionConfig::new(
        BrokerRoute::new(&running.fixture.tenant, SERVICE).unwrap(),
        BrokerServiceXkey::from_public_key(&running.fixture.broker_xkey.public_key()).unwrap(),
        executor_xkey,
        Duration::from_secs(5),
    )
    .unwrap();
    let relay = HttpRelayExecutor::new(
        BrokerOnlyAcquisition::new(running.reconnect(relay_config).await),
        proxy_binding(),
        granted_use().grant_ref.as_option().unwrap().clone(),
    )
    .unwrap();
    let credential = relay
        .acquire_for(&admission(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: ConnectionGrantRef {
                        grant_id: ConnectionGrantId {
                            value: GRANT.to_owned(),
                        }
                        .into(),
                        resource_parent: ProjectResourceParent {
                            project_id: ProjectId {
                                value: PROJECT.to_owned(),
                            }
                            .into(),
                        }
                        .into(),
                    }
                    .into(),
                    binding_id: ProxyBindingId {
                        value: BINDING.to_owned(),
                    }
                    .into(),
                },
            ))),
        }))
        .await
        .unwrap();
    let error = LinearReadClient::new(ReqwestTransport {
        client: reqwest::Client::new(),
        url,
    })
    .read_identity(&credential)
    .await
    .unwrap_err();
    assert!(matches!(error, LinearReadError::GraphQlErrors));
}

#[test]
fn the_scoped_route_uses_the_broker_domain_and_reply_namespace() {
    let route = BrokerRoute::new("tenant-example", SERVICE).unwrap();
    assert_eq!(
        route
            .endpoint(BrokerMethod::AcquireCredential)
            .unwrap()
            .subject()
            .as_str(),
        "tenant-example.secrets-broker.v1.service.connection-relay.CredentialBrokerService.AcquireCredential"
    );
    assert_eq!(
        route.inbox_prefix().unwrap().as_str(),
        "_INBOX.tenant-example.service.connection-relay"
    );
}

#[test]
fn broker_transport_account_and_acquisition_tenant_are_distinct() {
    let route = BrokerRoute::for_account("tenant-node", "tenant-account", SERVICE).unwrap();
    assert_eq!(route.tenant().as_str(), "tenant-node");
    assert_eq!(
        route.inbox_prefix().unwrap().as_str(),
        "_INBOX.tenant-account.service.connection-relay"
    );
    assert!(
        route
            .endpoint(BrokerMethod::AcquireCredential)
            .unwrap()
            .subject()
            .as_str()
            .starts_with("tenant-account.secrets-broker.")
    );
}

#[test]
fn a_legacy_secrets_route_is_not_the_broker_route() {
    let route = BrokerRoute::new("tenant-example", SERVICE).unwrap();
    let subject = route
        .endpoint(BrokerMethod::AcquireCredential)
        .unwrap()
        .subject()
        .as_str()
        .to_owned();
    assert!(!subject.contains(".secrets.v1."));
    assert!(subject.contains(".secrets-broker.v1."));
}
