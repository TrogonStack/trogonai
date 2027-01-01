#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_nats::jetstream::{self, kv};
use async_trait::async_trait;
use buffa::Message as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput,
    SubjectPrefix, SubjectPrefixInput,
};
use trogon_connector_control::PageCursorKey;
use trogon_connector_control::admin::{
    AdminAction, AdminAuthorizer, AdminContext, AdminError, AdminNamespace, AdminParent, AdminRequestEntry,
    AdminRequestKey, AdminRequestStore,
};
use trogon_connector_control::admin_requests::{
    AdminMutationClaim, AdminMutationCreate, AdminMutationKey, AdminMutationRecord, AdminMutationStore,
};
use trogon_connector_control::authorization_attempts::{
    AuthorizationAttemptState, AuthorizationAttemptStore, BrowserProof, ConsentAction, ConsentAuthorizer,
    ConsentContext, ConsentCustody, ConsentError, ConsentRedirect, ResolvedReconnect, ResolvedStartConnect,
};
use trogon_connector_control::clients::NatsStaticCredentialClient;
use trogon_connector_control::connection_control::{
    AuthorizationStatusStore, ConnectionAction, ConnectionAuthority, ConnectionAuthorizer, ConnectionCommandRecovery,
    ConnectionConsentApi, ConnectionControl, ConnectionControlError, ConnectionControlStore, ConnectionStatusListing,
};
use trogon_connector_control::connections::{ReserveConnection, UpdateConnection};
use trogon_connector_control::consent_control::{ConsentControl, ConsentResolver};
use trogon_connector_control::consent_runtime::{ConsentRuntime, ConsentRuntimeConfig};
use trogon_connector_control::onboarding::{GrantProvisioning, QualificationClient};
use trogon_connector_control::operator_admission::static_onboarding::StaticOnboarding;
use trogon_connector_control::runtime::{ConnectorRuntime, KvAdminRequests, RuntimeError};
use trogon_connector_control::transport::{RequestAuthenticator, serve_connection_control};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as attempt_state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use trogonai_credential_broker_proto::material::v1alpha1 as material_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

const PREFIX: &str = "connector-admin";

fn project() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn owner() -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: project().project_id,
        }))),
    }
}

fn release() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn connection_name(id: &str) -> types::ConnectionResourceName {
    types::ConnectionResourceName {
        resource_parent: project().into(),
        connection_id: types::ConnectionId { value: id.to_owned() }.into(),
    }
}

fn mutation(request_id: &str, expected_revision: Option<u64>) -> control_v1::ControlMutation {
    control_v1::ControlMutation {
        request_id: control_v1::ControlRequestId {
            value: request_id.to_owned(),
        }
        .into(),
        issued_at: buffa_types::google::protobuf::Timestamp {
            seconds: 1_000,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        expected_revision,
    }
}

struct AllowAll;

impl AdminAuthorizer for AllowAll {
    fn authorize(
        &self,
        _context: &AdminContext,
        _action: AdminAction,
        _parent: &AdminParent,
    ) -> Result<(), AdminError> {
        Ok(())
    }
}

impl ConnectionAuthorizer for AllowAll {
    fn authorize_project(
        &self,
        _context: &AdminContext,
        _action: ConnectionAction,
        _parent: &types::ProjectResourceParent,
    ) -> Result<(), ConnectionControlError> {
        Ok(())
    }

    fn authorize_owner(
        &self,
        _context: &AdminContext,
        _action: ConnectionAction,
        _authority: &ConnectionAuthority,
    ) -> Result<(), ConnectionControlError> {
        Ok(())
    }
}

struct AllowConsent;

impl ConsentAuthorizer for AllowConsent {
    fn authorize(
        &self,
        _context: &ConsentContext,
        _action: ConsentAction,
        _parent: &types::ProjectResourceParent,
        _owner: Option<&types::ConnectionOwner>,
    ) -> Result<(), ConsentError> {
        Ok(())
    }
}

struct TestCustody;

impl ConsentCustody for TestCustody {
    type Error = ConsentError;

    async fn open_capsule(
        &self,
        _request: exchange_v1::OpenTransactionCapsuleRequest,
    ) -> Result<exchange_v1::TransactionCapsule, Self::Error> {
        Ok(exchange_v1::TransactionCapsule {
            capsule_ref: SecretRef { id: "a".repeat(43) }.into(),
            code_challenge: "c".repeat(43),
            code_challenge_method: "S256".to_owned(),
        })
    }
}

struct TestRedirect;

impl ConsentRedirect for TestRedirect {
    type Error = ConsentError;

    async fn redirect(
        &self,
        _attempt: &attempt_state_v1::AuthorizationAttempt,
        capsule: &exchange_v1::TransactionCapsule,
    ) -> Result<control_v1::BrowserAuthorizationRedirect, Self::Error> {
        Ok(control_v1::BrowserAuthorizationRedirect {
            authorization_url: format!(
                "https://issuer.example.invalid/authorize?challenge={}",
                capsule.code_challenge
            ),
            expires_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_600,
                nanos: 0,
                ..Default::default()
            }
            .into(),
        })
    }
}

struct TestResolver;

#[async_trait]
impl ConsentResolver for TestResolver {
    async fn resolve_start(
        &self,
        _context: &AdminContext,
        request: &control_v1::StartConnectRequest,
    ) -> Result<ResolvedStartConnect, ConnectionControlError> {
        let owner = request
            .owner
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("owner".to_owned()))?;
        let release = request
            .target
            .as_option()
            .and_then(|target| target.connector_release.as_option())
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("release".to_owned()))?;
        Ok(ResolvedStartConnect {
            owner,
            release,
            app: types::ProviderAppRef {
                provider_app_id: types::ProviderAppId {
                    value: "app".to_owned(),
                }
                .into(),
                resource_parent: types::ProviderAppParent {
                    scope: Some(types::provider_app_parent::Scope::Project(Box::new(project()))),
                }
                .into(),
            },
            authority: attempts_v1::RequestedAuthority::default(),
            redirect_uri: attempts_v1::RedirectUri {
                value: "https://console.example.invalid/oauth/callback".to_owned(),
            },
            expected_issuer: types::Issuer {
                value: "https://issuer.example.invalid".to_owned(),
            },
            response_issuer_required: false,
            discovery: None,
            resource: None,
            own_grant: None,
            browser: BrowserProof {
                state_nonce_id: attempts_v1::StateNonceId {
                    value: "nonce".to_owned(),
                },
                state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 },
                browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] },
                initiator_binding: attempts_v1::SessionInitiatorBinding {
                    key_version: 1,
                    digest: vec![8; 32],
                },
            },
        })
    }

    async fn resolve_reconnect(
        &self,
        _context: &AdminContext,
        _request: &control_v1::ReconnectRequest,
    ) -> Result<ResolvedReconnect, ConnectionControlError> {
        Err(ConnectionControlError::UnsupportedMethod)
    }
}

struct TestConsentApi {
    inner: Arc<
        ConsentControl<
            ConsentRuntime,
            TestCustody,
            trogon_connector_control::authorization_attempts::KvConsentMutations,
            AllowConsent,
            TestRedirect,
            TestResolver,
        >,
    >,
    reconnects: Arc<AtomicUsize>,
}

#[async_trait]
impl ConnectionConsentApi for TestConsentApi {
    async fn start_connect(
        &self,
        context: AdminContext,
        request: control_v1::StartConnectRequest,
    ) -> Result<control_v1::StartConnectResponse, ConnectionControlError> {
        self.inner.start_connect(context, request).await
    }

    async fn reconnect(
        &self,
        _context: AdminContext,
        request: control_v1::ReconnectRequest,
    ) -> Result<control_v1::ReconnectResponse, ConnectionControlError> {
        self.reconnects.fetch_add(1, Ordering::SeqCst);
        let resource = request
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("resource".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("parent".to_owned()))?;
        let connection_id = resource
            .connection_id
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("connection".to_owned()))?;
        let attempt_id = types::AuthorizationAttemptId {
            value: "reconnect-attempt".to_owned(),
        };
        let attempt = resources_v1::AuthorizationAttemptResourceName {
            resource_parent: parent.clone().into(),
            attempt_id: attempt_id.clone().into(),
        };
        let connection = types::ConnectionResourceName {
            resource_parent: parent.clone().into(),
            connection_id: connection_id.into(),
        };
        let now = buffa_types::google::protobuf::Timestamp {
            seconds: 1_000,
            nanos: 0,
            ..Default::default()
        };
        let receipt = control_v1::ControlRequestRecord {
            request_id: request
                .mutation
                .as_option()
                .and_then(|mutation| mutation.request_id.clone().into_option())
                .unwrap_or_default()
                .into(),
            action: control_v1::ControlAction::Reconnect.into(),
            phase: control_v1::ControlRequestPhase::Committed.into(),
            connection: connection.clone().into(),
            authorization_attempt: attempt.clone().into(),
            accepted_at: now.clone().into(),
            failure: Default::default(),
            resource_parent: parent.clone().into(),
        };
        let status = control_v1::AuthorizationStatus {
            resource: attempt.into(),
            connection: connection.into(),
            phase: attempts_v1::AuthorizationAttemptPhase::AwaitingConsent.into(),
            expires_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_600,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            stream_revision: 1,
            observed_at: now.into(),
            failure: Default::default(),
            resource_parent: parent.into(),
        };
        Ok(control_v1::ReconnectResponse {
            consent: control_v1::ConsentStart {
                receipt: receipt.into(),
                status: status.into(),
                redirect: Default::default(),
            }
            .into(),
        })
    }

    async fn cancel_connect(
        &self,
        context: AdminContext,
        request: control_v1::CancelConnectRequest,
    ) -> Result<control_v1::CancelConnectResponse, ConnectionControlError> {
        self.inner.cancel_connect(context, request).await
    }

    async fn get_consent_receipt(
        &self,
        context: AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, ConnectionControlError> {
        self.inner.get_consent_receipt(context, request).await
    }
}

#[derive(Clone)]
struct ControlStore {
    runtime: ConnectorRuntime,
    attempts: AuthorizationAttemptStore,
}

impl ConnectionControlStore for ControlStore {
    type Error = RuntimeError;

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        let (state, revision) = self.runtime.load_connection(parent, connection_id).await?;
        Ok(state.present().cloned().zip(revision))
    }

    async fn update_connection(&self, command: UpdateConnection, expected_revision: u64) -> Result<u64, Self::Error> {
        self.runtime.update_connection(&command, expected_revision).await
    }
}

#[async_trait]
impl ConnectionCommandRecovery for ControlStore {
    async fn update_connection_with_command_id(
        &self,
        command_id: CommandId,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> Result<u64, ConnectionControlError> {
        self.runtime
            .update_connection_with_command_id(&command, expected_revision, command_id)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))
    }

    async fn recover_connection_command(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
        command_id: CommandId,
        command: &UpdateConnection,
        expected_revision: u64,
    ) -> Result<Option<u64>, ConnectionControlError> {
        match self
            .runtime
            .recover_connection_command(parent, connection_id, command_id, command, Some(expected_revision))
            .await
        {
            Ok(revision) => Ok(revision),
            Err(RuntimeError::CommandConflict) => Err(ConnectionControlError::IdempotencyConflict),
            Err(error) => Err(ConnectionControlError::Unavailable(error.to_string())),
        }
    }
}

#[async_trait]
impl AuthorizationStatusStore for ControlStore {
    async fn load_authorization_attempt(
        &self,
        _parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<Option<(AuthorizationAttemptState, u64)>, ConnectionControlError> {
        let (state, revision) = self
            .attempts
            .load(attempt_id)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?;
        Ok(revision.map(|revision| (state, revision)))
    }
}

#[async_trait]
impl ConnectionStatusListing for ControlStore {
    async fn list_connections(
        &self,
        parent: &types::ProjectResourceParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<(Connection, u64)>, Option<String>), ConnectionControlError> {
        let (resources, next) = self
            .runtime
            .list_connections(parent, page_size, page_token)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?;
        let mut connections = Vec::with_capacity(resources.len());
        for resource in resources {
            let revision = resource.stream_revision;
            let connection = resource
                .state
                .into_option()
                .ok_or_else(|| ConnectionControlError::Internal("connection projection has no state".to_owned()))?;
            connections.push((connection, revision));
        }
        Ok((connections, next))
    }
}

#[derive(Clone)]
struct FailCommit<M> {
    inner: M,
    fail: Arc<AtomicBool>,
}

impl<M: AdminMutationStore + Send + Sync> AdminMutationStore for FailCommit<M> {
    type Error = M::Error;

    async fn create(
        &self,
        key: &AdminMutationKey,
        claim: &AdminMutationClaim,
    ) -> Result<AdminMutationCreate, Self::Error> {
        self.inner.create(key, claim).await
    }

    async fn load(&self, key: &AdminMutationKey) -> Result<Option<AdminMutationRecord>, Self::Error> {
        self.inner.load(key).await
    }

    async fn compare_and_swap(
        &self,
        key: &AdminMutationKey,
        expected_revision: u64,
        claim: &AdminMutationClaim,
    ) -> Result<bool, Self::Error> {
        if self.fail.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.inner.compare_and_swap(key, expected_revision, claim).await
    }
}

struct NoQualification;

impl QualificationClient for NoQualification {
    type Error = std::io::Error;

    async fn qualify(
        &self,
        _: types::ProvisioningRef,
    ) -> Result<trogonai_credential_broker_proto::provisioning::v1alpha1::QualificationStatus, Self::Error> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    async fn get(
        &self,
        _: types::ProvisioningRef,
    ) -> Result<trogonai_credential_broker_proto::provisioning::v1alpha1::GetQualificationResponse, Self::Error> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

struct FixedAuthenticator {
    context: AdminContext,
}

impl RequestAuthenticator for FixedAuthenticator {
    fn authenticate(
        &self,
        _metadata: grpc_nats_micro::RequestMetadata<'_>,
    ) -> Result<AdminContext, grpc_nats_micro::ServiceFault> {
        Ok(self.context.clone())
    }
}

struct Fixture {
    client: async_nats::Client,
    runtime: ConnectorRuntime,
    control: Arc<ConnectionControl<ControlStore, AllowAll, FailCommit<KvAdminRequests>>>,
    requests: KvAdminRequests,
    fail_commit: Arc<AtomicBool>,
    reconnects: Arc<AtomicUsize>,
    _server: JetStreamTestServer,
}

async fn fixture() -> Fixture {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CONNECTOR_EVENTS".to_owned(),
            subjects: vec![
                "platform.connections.catalog.events.v1alpha1.>".to_owned(),
                "connections.provider_apps.events.v1alpha1.>".to_owned(),
                "connections.connections.events.v1alpha1.>".to_owned(),
            ],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let projections = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_PROJECTIONS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("projections");
    let requests = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_REQUESTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("requests");
    let runtime = ConnectorRuntime::new(
        js.clone(),
        events,
        snapshots,
        projections,
        "platform.connections.catalog.events.v1alpha1",
        "connections.provider_apps.events.v1alpha1",
        "connections.connections.events.v1alpha1",
    )
    .expect("runtime");
    let (consent_runtime, consent_mutations) = ConsentRuntime::provision(
        js,
        runtime.clone(),
        project(),
        ConsentRuntimeConfig::new(
            "consent.attempts",
            "CONSENT_ATTEMPTS",
            "CONSENT_SNAPSHOTS",
            "CONSENT_MUTATIONS",
        ),
    )
    .await
    .expect("consent runtime");
    let attempts = consent_runtime.attempts().clone();
    let store = ControlStore {
        runtime: runtime.clone(),
        attempts,
    };
    let requests = KvAdminRequests::new(requests);
    let fail_commit = Arc::new(AtomicBool::new(false));
    let mutation_store = FailCommit {
        inner: requests.clone(),
        fail: fail_commit.clone(),
    };
    let consent = Arc::new(
        ConsentControl::new(
            consent_runtime,
            TestCustody,
            consent_mutations,
            AllowConsent,
            TestRedirect,
            TestResolver,
        )
        .with_clock(|| 1_000),
    );
    let reconnects = Arc::new(AtomicUsize::new(0));
    let consent_api = Arc::new(TestConsentApi {
        inner: consent,
        reconnects: reconnects.clone(),
    });
    let client = server.client().await;
    let static_receipts = StaticOnboarding::new(
        runtime.clone(),
        NatsStaticCredentialClient::new(client.clone(), "unused-custody"),
        requests.clone(),
        AllowAll,
    );
    let control = Arc::new(
        ConnectionControl::new(store, AllowAll, mutation_store)
            .with_clock(FixedClock)
            .with_page_cursor_key(PageCursorKey::new(zeroize::Zeroizing::new([0; 32])))
            .with_consent_api(consent_api)
            .with_static_control_receipts(Arc::new(static_receipts)),
    );
    Fixture {
        client,
        runtime,
        control,
        requests,
        fail_commit,
        reconnects,
        _server: server,
    }
}

struct FixedClock;

impl trogon_connector_control::admin::Clock for FixedClock {
    fn now_seconds(&self) -> i64 {
        1_000
    }
}

fn endpoint(method: &str) -> EndpointBinding {
    let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(PREFIX)).expect("prefix");
    let service = ServiceName::from_input(&ServiceNameInput::new("ConnectionControlService")).expect("service");
    let method = MethodName::from_input(&MethodNameInput::new(method)).expect("method");
    EndpointBinding::new(&prefix, &service, method, DiscoveryMetadata::default()).expect("endpoint")
}

async fn call<Req, Resp>(client: &async_nats::Client, method: &str, request: &Req) -> Result<Resp, String>
where
    Req: buffa::Message + serde::Serialize,
    Resp: buffa::Message + Default + serde::de::DeserializeOwned,
{
    grpc_nats_micro::client::request(
        client,
        &endpoint(method),
        ContentType::Protobuf,
        request,
        Duration::from_secs(5),
    )
    .await
    .map_err(|error| error.to_string())
}

async fn serve(fixture: &Fixture) -> async_nats::service::Service {
    let provisioning = Arc::new(GrantProvisioning::new(
        fixture.runtime.clone(),
        NoQualification,
        fixture.requests.clone(),
        AllowAll,
    ));
    serve_connection_control(
        &fixture.client,
        PREFIX,
        provisioning,
        fixture.control.clone(),
        Arc::new(FixedAuthenticator {
            context: AdminContext {
                namespace: AdminNamespace::Tenant("tenant".to_owned()),
                principal: "operator".to_owned(),
            },
        }),
    )
    .await
    .expect("serve control")
}

fn start_request(request_id: &str) -> control_v1::StartConnectRequest {
    control_v1::StartConnectRequest {
        parent: project().into(),
        mutation: mutation(request_id, None).into(),
        owner: owner().into(),
        target: control_v1::ConnectTarget {
            connector_release: release().into(),
            method: Some(control_v1::connect_target::Method::Oauth(Box::default())),
        }
        .into(),
    }
}

#[tokio::test]
async fn native_routes_cover_consent_withdrawal_status_and_receipts() {
    let fixture = fixture().await;
    let _service = serve(&fixture).await;

    let started: control_v1::StartConnectResponse = call(
        &fixture.client,
        "StartConnect",
        &start_request("00000000-0000-4000-8000-000000000001"),
    )
    .await
    .expect("start connect");
    let consent = started.consent.into_option().expect("consent");
    let attempt = consent
        .status
        .as_option()
        .and_then(|status| status.resource.as_option())
        .cloned()
        .expect("attempt name");
    assert!(consent.redirect.is_set());
    let attempt_revision = consent
        .status
        .as_option()
        .map(|status| status.stream_revision)
        .expect("revision");

    let replay: control_v1::StartConnectResponse = call(
        &fixture.client,
        "StartConnect",
        &start_request("00000000-0000-4000-8000-000000000001"),
    )
    .await
    .expect("replay start");
    assert!(!replay.consent.as_option().expect("consent").redirect.is_set());

    let authorization: control_v1::GetAuthorizationStatusResponse = call(
        &fixture.client,
        "GetAuthorizationStatus",
        &control_v1::GetAuthorizationStatusRequest {
            resource: attempt.clone().into(),
        },
    )
    .await
    .expect("authorization status");
    assert_eq!(
        authorization
            .status
            .as_option()
            .and_then(|status| status.phase.as_known()),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );

    let start_receipt: control_v1::GetControlRequestResponse = call(
        &fixture.client,
        "GetControlRequest",
        &control_v1::GetControlRequestRequest {
            parent: project().into(),
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000001".to_owned(),
            }
            .into(),
            action: control_v1::ControlAction::StartConnect.into(),
        },
    )
    .await
    .expect("start receipt");
    assert_eq!(
        start_receipt
            .receipt
            .as_option()
            .and_then(|receipt| receipt.action.as_known()),
        Some(control_v1::ControlAction::StartConnect)
    );

    let cancelled: control_v1::CancelConnectResponse = call(
        &fixture.client,
        "CancelConnect",
        &control_v1::CancelConnectRequest {
            resource: attempt.clone().into(),
            mutation: mutation("00000000-0000-4000-8000-000000000002", Some(attempt_revision)).into(),
        },
    )
    .await
    .expect("cancel connect");
    assert_eq!(
        cancelled.status.as_option().and_then(|status| status.phase.as_known()),
        Some(attempts_v1::AuthorizationAttemptPhase::Cancelled)
    );

    let cancel_receipt: control_v1::GetControlRequestResponse = call(
        &fixture.client,
        "GetControlRequest",
        &control_v1::GetControlRequestRequest {
            parent: project().into(),
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000002".to_owned(),
            }
            .into(),
            action: control_v1::ControlAction::CancelConnect.into(),
        },
    )
    .await
    .expect("cancel receipt");
    assert_eq!(
        cancel_receipt
            .receipt
            .as_option()
            .and_then(|receipt| receipt.action.as_known()),
        Some(control_v1::ControlAction::CancelConnect)
    );

    let reconnect: control_v1::ReconnectResponse = call(
        &fixture.client,
        "Reconnect",
        &control_v1::ReconnectRequest {
            resource: connection_name("conn-a").into(),
            mutation: mutation("00000000-0000-4000-8000-000000000003", Some(1)).into(),
            expected_authorization_generation: 1,
            additional_scopes: Vec::new(),
        },
    )
    .await
    .expect("reconnect route");
    assert_eq!(
        reconnect
            .consent
            .as_option()
            .and_then(|consent| consent.receipt.as_option())
            .and_then(|receipt| receipt.action.as_known()),
        Some(control_v1::ControlAction::Reconnect)
    );
    assert_eq!(fixture.reconnects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn disconnect_recovers_a_lost_receipt_write_through_nats() {
    let fixture = fixture().await;
    let _service = serve(&fixture).await;
    let revision = fixture
        .runtime
        .reserve_connection(
            &ReserveConnection::try_from(connections_v1::ReserveConnection {
                connection_id: types::ConnectionId {
                    value: "conn-a".to_owned(),
                }
                .into(),
                owner: owner().into(),
                connector_release_ref: release().into(),
                provider_app_ref: types::ProviderAppRef {
                    provider_app_id: types::ProviderAppId {
                        value: "app".to_owned(),
                    }
                    .into(),
                    resource_parent: types::ProviderAppParent {
                        scope: Some(types::provider_app_parent::Scope::Project(Box::new(project()))),
                    }
                    .into(),
                }
                .into(),
                resource_parent: project().into(),
            })
            .expect("valid command"),
        )
        .await
        .expect("reserve");

    let request = control_v1::DisconnectRequest {
        resource: connection_name("conn-a").into(),
        mutation: mutation("00000000-0000-4000-8000-000000000010", Some(revision)).into(),
    };
    fixture.fail_commit.store(true, Ordering::SeqCst);
    let first: Result<control_v1::DisconnectResponse, String> = call(&fixture.client, "Disconnect", &request).await;
    assert!(first.is_err(), "the lost receipt write must fail the first reply");

    fixture.fail_commit.store(false, Ordering::SeqCst);
    let recovered: control_v1::DisconnectResponse = call(&fixture.client, "Disconnect", &request)
        .await
        .expect("recovered disconnect");
    let receipt = recovered.receipt.into_option().expect("receipt");
    assert_eq!(
        receipt.phase.as_known(),
        Some(control_v1::ControlRequestPhase::Committed)
    );
    assert_eq!(
        recovered
            .status
            .as_option()
            .and_then(|status| status.lifecycle.as_known()),
        Some(connections_v1::ConnectionLifecycle::Aborted)
    );

    let stored: control_v1::GetControlRequestResponse = call(
        &fixture.client,
        "GetControlRequest",
        &control_v1::GetControlRequestRequest {
            parent: project().into(),
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000010".to_owned(),
            }
            .into(),
            action: control_v1::ControlAction::Disconnect.into(),
        },
    )
    .await
    .expect("stored receipt");
    assert_eq!(stored.receipt.as_option(), Some(&receipt));
}

#[tokio::test]
async fn native_control_recovers_static_receipts_without_custody_submission() {
    let fixture = fixture().await;
    let _service = serve(&fixture).await;
    let request_id = "00000000-0000-4000-8000-000000000016";
    for (method, action) in [
        (
            "ProvisionStaticConnection",
            control_v1::ControlAction::ProvisionStaticConnection,
        ),
        (
            "ReplaceStaticCredential",
            control_v1::ControlAction::ReplaceStaticCredential,
        ),
    ] {
        let receipt = control_v1::ControlRequestRecord {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            resource_parent: project().into(),
            action: action.into(),
            ..Default::default()
        };
        let response = match action {
            control_v1::ControlAction::ProvisionStaticConnection => material_v1::ProvisionStaticConnectionResponse {
                receipt: receipt.clone().into(),
            }
            .encode_to_vec(),
            _ => material_v1::ReplaceStaticCredentialResponse {
                receipt: receipt.clone().into(),
            }
            .encode_to_vec(),
        };
        fixture
            .requests
            .put(
                AdminRequestKey {
                    namespace: "tenant:tenant".to_owned(),
                    principal: "operator".to_owned(),
                    action: method.to_owned(),
                    parent: "project".to_owned(),
                    request_id: request_id.to_owned(),
                },
                AdminRequestEntry {
                    intent_digest: [1; 32],
                    response,
                },
            )
            .await
            .expect("store fixture receipt");
        let recovered: control_v1::GetControlRequestResponse = call(
            &fixture.client,
            "GetControlRequest",
            &control_v1::GetControlRequestRequest {
                parent: project().into(),
                request_id: receipt.request_id.clone(),
                action: action.into(),
            },
        )
        .await
        .expect("recover static receipt");
        assert_eq!(recovered.receipt.as_option(), Some(&receipt));
    }
}

#[tokio::test]
async fn list_status_pages_filter_and_reauthorize() {
    let fixture = fixture().await;
    let _service = serve(&fixture).await;
    for id in ["conn-a", "conn-b"] {
        fixture
            .runtime
            .reserve_connection(
                &ReserveConnection::try_from(connections_v1::ReserveConnection {
                    connection_id: types::ConnectionId { value: id.to_owned() }.into(),
                    owner: owner().into(),
                    connector_release_ref: release().into(),
                    provider_app_ref: Default::default(),
                    resource_parent: project().into(),
                })
                .expect("valid command"),
            )
            .await
            .expect("reserve");
    }
    let first: control_v1::ListConnectionStatusesResponse = call(
        &fixture.client,
        "ListConnectionStatuses",
        &control_v1::ListConnectionStatusesRequest {
            parent: project().into(),
            filter: control_v1::ConnectionStatusFilter {
                lifecycles: vec![connections_v1::ConnectionLifecycle::Pending.into()],
                connector_id: types::ConnectorId {
                    value: "linear".to_owned(),
                }
                .into(),
            }
            .into(),
            page: resources_v1::ResourcePageRequest {
                page_size: Some(1),
                page_token: None,
            }
            .into(),
        },
    )
    .await
    .expect("first page");
    assert_eq!(first.statuses.len(), 1);
    let next = first.next_page_token.clone().expect("next page");

    let second: control_v1::ListConnectionStatusesResponse = call(
        &fixture.client,
        "ListConnectionStatuses",
        &control_v1::ListConnectionStatusesRequest {
            parent: project().into(),
            filter: control_v1::ConnectionStatusFilter {
                lifecycles: vec![connections_v1::ConnectionLifecycle::Pending.into()],
                connector_id: types::ConnectorId {
                    value: "linear".to_owned(),
                }
                .into(),
            }
            .into(),
            page: resources_v1::ResourcePageRequest {
                page_size: Some(1),
                page_token: Some(next),
            }
            .into(),
        },
    )
    .await
    .expect("second page");
    assert_eq!(second.statuses.len(), 1);
    assert_ne!(first.statuses[0].resource, second.statuses[0].resource);
}
