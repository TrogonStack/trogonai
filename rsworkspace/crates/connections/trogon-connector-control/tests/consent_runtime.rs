#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::str::FromStr as _;

use async_nats::jetstream::{self, kv, stream};
use sha2::{Digest as _, Sha256};
use trogon_connector_control::authorization_attempts::callback_gateway::{
    AttemptProjectDirectory, BrowserBindingKey, ConnectionsServiceXkey, ExchangeRoute, HmacCallbackBindings,
    InitiatorBindingKeys, KvAttemptProjectDirectory, NatsAuthorizationCodeExchanger, RotatingStateVerifier,
    SecretsServiceXkey, SharedStateAuthority, StateKeyring, StaticXkeyRegistration, XkeyCallbackSealer,
};
use trogon_connector_control::authorization_attempts::{
    AttemptStore, AuthorizationAttemptStore, BrowserProof, ConsentAction, ConsentAuthorizer, ConsentConnection,
    ConsentContext, ConsentCustody, ConsentError, ConsentMutationKey, ConsentMutationPhase, ConsentMutationStore,
    ConsentRedirect, ConsentService, KvConsentMutations, ResolvedStartConnect, StartConnectPrerequisites,
};
use trogon_connector_control::connections::{ReserveConnection, UpdateConnection};
use trogon_connector_control::consent_redirect::{ConsentStateAudience, PinnedAuthorizationMetadata};
use trogon_connector_control::consent_runtime::{ConsentRuntime, ConsentRuntimeConfig, ConsentRuntimeError};
use trogon_connector_control::runtime::{ConnectorRuntime, RuntimeError};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

const ATTEMPT_PREFIX: &str = "connections.authorization_attempts.events.v1alpha1";
const CONNECTION_PREFIX: &str = "connections.connections.events.v1alpha1";

fn parent(project: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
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
                value: "connector".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn app() -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent("project")))),
        }
        .into(),
    }
}

fn owner(project: &str) -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: parent(project).project_id,
        }))),
    }
}

fn reserve_connection(project: &str, connection_id: &str) -> connections_v1::ReserveConnection {
    connections_v1::ReserveConnection {
        connection_id: types::ConnectionId {
            value: connection_id.to_owned(),
        }
        .into(),
        owner: owner(project).into(),
        connector_release_ref: release().into(),
        provider_app_ref: app().into(),
        resource_parent: parent(project).into(),
    }
}

fn abort_connection(project: &str, connection_id: &str) -> connections_v1::AbortConnection {
    connections_v1::AbortConnection {
        connection_id: types::ConnectionId {
            value: connection_id.to_owned(),
        }
        .into(),
        reason: connections_v1::AbortReason::AuthorizationUncompleted.into(),
        resource_parent: parent(project).into(),
    }
}

fn callback() -> attempts_v1::CallbackBinding {
    attempts_v1::CallbackBinding {
        state_nonce_id: attempts_v1::StateNonceId {
            value: "nonce".to_owned(),
        }
        .into(),
        state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 }.into(),
        browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] }.into(),
        initiator_binding: attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }
        .into(),
    }
}

fn capsule_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn expiry() -> buffa_types::google::protobuf::Timestamp {
    buffa_types::google::protobuf::Timestamp {
        seconds: 2_000_000_000,
        nanos: 0,
        ..Default::default()
    }
}

fn resolved() -> ResolvedStartConnect {
    ResolvedStartConnect {
        owner: owner("project"),
        release: release(),
        app: app(),
        authority: attempts_v1::RequestedAuthority {
            required_scopes: vec![types::ProviderScope {
                value: "read".to_owned(),
            }],
            optional_scopes: vec![types::ProviderScope {
                value: "write".to_owned(),
            }],
        },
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
            state_nonce_id: callback().state_nonce_id.into_option().expect("nonce"),
            state_signing_version: callback().state_signing_version.into_option().expect("version"),
            browser_binding_digest: callback().browser_binding_digest.into_option().expect("digest"),
            initiator_binding: callback().initiator_binding.into_option().expect("initiator"),
        },
    }
}

fn control_request(request_id: &str) -> control_v1::StartConnectRequest {
    control_v1::StartConnectRequest {
        parent: parent("project").into(),
        mutation: control_v1::ControlMutation {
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
            expected_revision: None,
        }
        .into(),
        owner: owner("project").into(),
        target: control_v1::ConnectTarget {
            connector_release: release().into(),
            method: Some(control_v1::connect_target::Method::Oauth(Box::new(
                control_v1::OAuthConnectOptions {
                    optional_scopes: vec![types::ProviderScope {
                        value: "write".to_owned(),
                    }],
                },
            ))),
        }
        .into(),
    }
}

fn stable_id(key: &ConsentMutationKey, domain: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update((key.storage_key().len() as u64).to_be_bytes());
    digest.update(key.storage_key().as_bytes());
    hex::encode(digest.finalize())
}

fn consent_config() -> ConsentRuntimeConfig {
    ConsentRuntimeConfig::new(
        ATTEMPT_PREFIX,
        "AUTHORIZATION_ATTEMPTS",
        "AUTHORIZATION_ATTEMPT_SNAPSHOTS",
        "CONSENT_MUTATION_CLAIMS",
    )
}

async fn connector_runtime(js: &jetstream::Context) -> ConnectorRuntime {
    let events = js
        .create_stream(stream::Config {
            name: "CONNECTOR_EVENTS".to_owned(),
            subjects: vec![
                "platform.connections.catalog.events.v1alpha1.>".to_owned(),
                "connections.provider_apps.events.v1alpha1.>".to_owned(),
                format!("{CONNECTION_PREFIX}.>"),
            ],
            storage: stream::StorageType::File,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("connector events");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_SNAPSHOTS".to_owned(),
            history: 1,
            ..Default::default()
        })
        .await
        .expect("connector snapshots");
    let projections = js
        .create_key_value(kv::Config {
            bucket: "CONNECTOR_PROJECTIONS".to_owned(),
            history: 1,
            ..Default::default()
        })
        .await
        .expect("connector projections");
    ConnectorRuntime::new(
        js.clone(),
        events,
        snapshots,
        projections,
        "platform.connections.catalog.events.v1alpha1",
        "connections.provider_apps.events.v1alpha1",
        CONNECTION_PREFIX,
    )
    .expect("connector runtime")
}

async fn provision(js: &jetstream::Context, connections: ConnectorRuntime) -> (ConsentRuntime, KvConsentMutations) {
    ConsentRuntime::provision(js.clone(), connections, parent("project"), consent_config())
        .await
        .expect("consent runtime")
}

#[tokio::test]
async fn provisioning_repairs_existing_connection_statuses_in_its_project() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let connections = connector_runtime(&js).await;
    let revision = connections
        .reserve_connection(
            &ReserveConnection::try_from(reserve_connection("project", "existing")).expect("valid command"),
        )
        .await
        .expect("reserve existing connection");
    connections
        .reserve_connection(
            &ReserveConnection::try_from(reserve_connection("neighbor", "existing")).expect("valid command"),
        )
        .await
        .expect("reserve neighbor connection");
    let projections = js
        .get_key_value(connections.projections_bucket())
        .await
        .expect("projection bucket");
    let key = format!("connection.{}.{}", hex::encode("project"), hex::encode("existing"));
    for project in ["project", "neighbor"] {
        let key = format!("connection.{}.{}", hex::encode(project), hex::encode("existing"));
        projections
            .delete(&key)
            .await
            .expect("remove derived row from the fixture");
    }
    assert!(
        connections
            .list_connections(&parent("project"), 50, None)
            .await
            .expect("list")
            .0
            .is_empty()
    );

    let (runtime, _) = provision(&js, connections.clone()).await;
    let (rows, _) = runtime
        .connections()
        .list_connections(&parent("project"), 50, None)
        .await
        .expect("list repaired project");
    assert_eq!(rows.len(), 1, "already committed connections must appear in the list");
    assert_eq!(rows[0].stream_revision, revision);
    assert_eq!(rows[0].state.id.value, "existing");
    assert!(
        connections
            .list_connections(&parent("neighbor"), 50, None)
            .await
            .expect("list neighbor")
            .0
            .is_empty()
    );

    let first = projections.entry(&key).await.expect("read projection").expect("row");
    ConsentRuntime::bind(runtime.attempts().clone(), connections, parent("project"))
        .await
        .expect("rebind repaired project");
    let second = projections.entry(&key).await.expect("read projection").expect("row");
    assert_eq!(first.revision, second.revision, "replay must preserve an identical row");
}

struct AllowAll;

impl ConsentAuthorizer for AllowAll {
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
            capsule_ref: capsule_ref().into(),
            code_challenge: "c".repeat(43),
            code_challenge_method: "S256".to_owned(),
        })
    }
}

#[derive(Default)]
struct TestRedirect {
    directory: Option<KvAttemptProjectDirectory>,
}

impl ConsentRedirect for TestRedirect {
    type Error = ConsentError;

    async fn redirect(
        &self,
        attempt: &trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt,
        capsule: &exchange_v1::TransactionCapsule,
    ) -> Result<control_v1::BrowserAuthorizationRedirect, Self::Error> {
        if let Some(directory) = &self.directory {
            let attempt_id = &attempt.attempt_id.as_option().expect("attempt id").value;
            assert_eq!(
                directory
                    .lookup("tenant", attempt_id)
                    .await
                    .expect("callback route")
                    .as_ref(),
                attempt.resource_parent.as_option()
            );
        }
        Ok(control_v1::BrowserAuthorizationRedirect {
            authorization_url: format!(
                "https://issuer.example.invalid/authorize?challenge={}",
                capsule.code_challenge
            ),
            expires_at: expiry().into(),
        })
    }
}

#[tokio::test]
async fn provisions_separate_protected_attempt_history_and_durable_claims() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let connections = connector_runtime(&js).await;
    let (runtime, mutations) = provision(&js, connections.clone()).await;
    assert_eq!(runtime.parent(), &parent("project"));

    let key = ConsentMutationKey {
        tenant: "tenant".to_owned(),
        principal: "person".to_owned(),
        action: ConsentAction::StartConnect,
        parent: "project".to_owned(),
        request_id: "00000000-0000-4000-8000-000000000010".to_owned(),
    };
    let claim = trogon_connector_control::authorization_attempts::ConsentMutationClaim::new(
        ConsentAction::StartConnect,
        "project".to_owned(),
        "attempt".to_owned(),
        Some("connection".to_owned()),
        [4; 32],
        "00000000-0000-4000-8000-000000000010".to_owned(),
        expiry().seconds - 600,
    );
    assert!(matches!(
        mutations.create(&key, &claim).await.expect("create claim"),
        trogon_connector_control::authorization_attempts::ConsentMutationCreate::Created(1)
    ));
    assert_eq!(
        mutations.load(&key).await.expect("load claim").expect("claim").claim,
        claim
    );

    let (reopened, _) = provision(&js, connections.clone()).await;
    assert_eq!(reopened.parent(), &parent("project"));

    let mut shared_history = consent_config();
    shared_history.attempt_events.name = "CONNECTOR_EVENTS".to_owned();
    assert!(matches!(
        ConsentRuntime::provision(js.clone(), connections.clone(), parent("project"), shared_history).await,
        Err(ConsentRuntimeError::SharedHistory)
    ));

    let mut shared_bucket = consent_config();
    shared_bucket.mutation_claims.bucket = "CONNECTOR_PROJECTIONS".to_owned();
    assert!(matches!(
        ConsentRuntime::provision(js.clone(), connections.clone(), parent("project"), shared_bucket).await,
        Err(ConsentRuntimeError::SharedBucket)
    ));

    let unprotected = js
        .create_stream(stream::Config {
            name: "UNPROTECTED_ATTEMPTS".to_owned(),
            subjects: vec!["unprotected.attempts.>".to_owned()],
            storage: stream::StorageType::File,
            allow_atomic_publish: true,
            ..Default::default()
        })
        .await
        .expect("unprotected stream");
    assert!(!unprotected.cached_info().config.deny_delete);
    let mut unprotected_config = ConsentRuntimeConfig::new(
        "unprotected.attempts",
        "UNPROTECTED_ATTEMPTS",
        "UNPROTECTED_ATTEMPT_SNAPSHOTS",
        "UNPROTECTED_CLAIMS",
    );
    unprotected_config.attempt_events.subjects = vec!["unprotected.attempts.>".to_owned()];
    assert!(matches!(
        ConsentRuntime::provision(js.clone(), connections.clone(), parent("project"), unprotected_config).await,
        Err(ConsentRuntimeError::UnprotectedHistory(_))
    ));

    let memory_claims = js
        .create_key_value(kv::Config {
            bucket: "MEMORY_CLAIMS".to_owned(),
            history: 1,
            storage: stream::StorageType::Memory,
            ..Default::default()
        })
        .await
        .expect("memory bucket");
    assert_eq!(memory_claims.name, "MEMORY_CLAIMS");
    let mut memory_config = consent_config();
    memory_config.mutation_claims.bucket = "MEMORY_CLAIMS".to_owned();
    memory_config.mutation_claims.storage = stream::StorageType::Memory;
    assert!(matches!(
        ConsentRuntime::provision(js.clone(), connections, parent("project"), memory_config).await,
        Err(ConsentRuntimeError::BucketNotDurable(_))
    ));
}

#[tokio::test]
async fn consent_runtime_is_exact_project_scoped() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let connections = connector_runtime(&js).await;
    let (runtime, _) = provision(&js, connections.clone()).await;
    let foreign = parent("another-project");

    assert!(matches!(
        runtime.load_attempt(&foreign, "attempt").await,
        Err(ConsentRuntimeError::ProjectMismatch { .. })
    ));
    assert!(matches!(
        runtime.load_connection(&foreign, "connection").await,
        Err(ConsentRuntimeError::ProjectMismatch { .. })
    ));
    assert!(matches!(
        runtime
            .reserve_connection(
                CommandId::from_str("00000000-0000-4000-8000-000000000020").expect("command id"),
                reserve_connection("another-project", "foreign-connection"),
            )
            .await,
        Err(ConsentRuntimeError::ProjectMismatch { .. })
    ));
    assert!(matches!(
        runtime
            .abort_connection(
                CommandId::from_str("00000000-0000-4000-8000-000000000021").expect("command id"),
                abort_connection("another-project", "foreign-connection"),
                1,
            )
            .await,
        Err(ConsentRuntimeError::ProjectMismatch { .. })
    ));

    let attempts = AuthorizationAttemptStore::new(
        js.clone(),
        js.get_stream("AUTHORIZATION_ATTEMPTS").await.expect("attempts"),
        js.get_key_value("AUTHORIZATION_ATTEMPT_SNAPSHOTS")
            .await
            .expect("snapshots"),
        ATTEMPT_PREFIX,
        &parent("project"),
    )
    .expect("attempt store");
    assert!(matches!(
        ConsentRuntime::bind(attempts, connections.clone(), foreign).await,
        Err(ConsentRuntimeError::AttemptStoreProjectMismatch { .. })
    ));
    let attempts = AuthorizationAttemptStore::new(
        js.clone(),
        js.get_stream("AUTHORIZATION_ATTEMPTS").await.expect("attempts"),
        js.get_key_value("AUTHORIZATION_ATTEMPT_SNAPSHOTS")
            .await
            .expect("snapshots"),
        ATTEMPT_PREFIX,
        &parent("project"),
    )
    .expect("attempt store");
    assert!(
        ConsentRuntime::bind(attempts, connections, parent("project"))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn connection_commands_thread_stable_ids_and_recover_exact_lost_acks() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let connections = connector_runtime(&js).await;
    let (runtime, _) = provision(&js, connections).await;
    let connections = runtime.connections();
    let project = parent("project");
    let reserve = ReserveConnection::try_from(reserve_connection("project", "connection")).expect("valid command");
    let reserve_id = CommandId::from_str("00000000-0000-4000-8000-000000000030").expect("command id");

    let reserved = connections
        .reserve_connection_with_command_id(&reserve, reserve_id)
        .await
        .expect("reserve");
    assert_eq!(
        connections
            .reserve_connection_with_command_id(&reserve, reserve_id)
            .await
            .expect("recovered reserve"),
        reserved
    );
    let mut different = reserve_connection("project", "connection");
    different.provider_app_ref = types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "different-app".to_owned(),
        }
        .into(),
        ..app()
    }
    .into();
    let different = ReserveConnection::try_from(different).expect("different command");
    assert!(matches!(
        connections
            .reserve_connection_with_command_id(&different, reserve_id)
            .await,
        Err(RuntimeError::CommandConflict)
    ));
    assert_eq!(
        connections
            .recover_connection_command(&project, "connection", reserve_id, &reserve, None)
            .await
            .expect("recover exact"),
        Some(reserved)
    );
    assert!(matches!(
        connections
            .recover_connection_command(&project, "connection", reserve_id, &different, None)
            .await,
        Err(RuntimeError::CommandConflict)
    ));
    assert_eq!(
        connections
            .recover_connection_command(
                &project,
                "connection",
                CommandId::from_str("00000000-0000-4000-8000-000000000031").expect("unknown id"),
                &reserve,
                None,
            )
            .await
            .expect("unknown command"),
        None
    );

    let abort = UpdateConnection::try_from(abort_connection("project", "connection")).expect("valid command");
    let abort_id = CommandId::from_str("00000000-0000-4000-8000-000000000032").expect("command id");
    let aborted = connections
        .update_connection_with_command_id(&abort, reserved, abort_id)
        .await
        .expect("abort");
    assert!(aborted > reserved);
    assert_eq!(
        connections
            .update_connection_with_command_id(&abort, reserved, abort_id)
            .await
            .expect("recovered abort"),
        aborted
    );
    let mut different_abort = abort_connection("project", "connection");
    different_abort.reason = connections_v1::AbortReason::Offboarded.into();
    assert!(matches!(
        connections
            .update_connection_with_command_id(
                &UpdateConnection::try_from(different_abort).expect("valid command"),
                reserved,
                abort_id
            )
            .await,
        Err(RuntimeError::CommandConflict)
    ));
    assert_eq!(
        connections
            .recover_connection_command(&project, "connection", abort_id, &abort, Some(reserved))
            .await
            .expect("recover exact abort"),
        Some(aborted)
    );
    assert!(matches!(
        connections
            .recover_connection_command(&project, "connection", abort_id, &abort, Some(aborted))
            .await,
        Err(RuntimeError::CommandConflict)
    ));

    js.get_key_value(connections.projections_bucket())
        .await
        .expect("projection bucket")
        .stream
        .purge()
        .await
        .expect("clear rebuildable projection");
    assert_eq!(
        connections
            .reserve_connection_with_command_id(&reserve, reserve_id)
            .await
            .expect("recover reserve and repair projection"),
        reserved
    );
    let (rows, _) = connections
        .list_connections(&project, 10, None)
        .await
        .expect("list repaired connection");
    let [row] = rows.as_slice() else {
        panic!("expected one repaired connection");
    };
    assert_eq!(row.stream_revision, aborted);
    assert_eq!(
        row.state.as_option().expect("connection state").lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Aborted)
    );
}

#[tokio::test]
async fn consent_service_composes_runtime_and_recovers_receipts() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let connections = connector_runtime(&js).await;
    let (runtime, mutations) = provision(&js, connections).await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "AUTHORIZATION_ATTEMPT_CALLBACK_DIRECTORY".to_owned(),
            storage: stream::StorageType::File,
            ..Default::default()
        })
        .await
        .expect("callback directory bucket");
    let runtime = runtime
        .with_callback_directory("tenant".to_owned(), bucket.clone())
        .expect("bind callback directory");
    let directory = KvAttemptProjectDirectory::new(bucket);
    let service = ConsentService::new(
        runtime.clone(),
        TestCustody,
        mutations.clone(),
        AllowAll,
        TestRedirect {
            directory: Some(directory.clone()),
        },
    )
    .with_clock(|| 1_000);
    let context = ConsentContext {
        tenant: "tenant".to_owned(),
        principal: "person".to_owned(),
    };
    let request = control_request("00000000-0000-4000-8000-000000000040");

    let started = service
        .start_connect(&context, request.clone(), resolved())
        .await
        .expect("start");
    assert!(!started.replay);
    assert!(started.consent.redirect.is_set());
    let status = started.consent.status.as_option().expect("status");
    let attempt_id = status
        .resource
        .as_option()
        .and_then(|resource| resource.attempt_id.as_option())
        .map(|id| id.value.clone())
        .expect("attempt id");
    assert_eq!(
        directory.lookup("another-tenant", &attempt_id).await.expect("lookup"),
        None
    );
    let connection_id = status
        .connection
        .as_option()
        .and_then(|resource| resource.connection_id.as_option())
        .map(|id| id.value.clone())
        .expect("connection id");
    let (attempt, _) = runtime
        .load_attempt(&parent("project"), &attempt_id)
        .await
        .expect("load attempt");
    assert!(attempt.present().is_some());
    let (connection, _) = runtime
        .load_connection(&parent("project"), &connection_id)
        .await
        .expect("load connection")
        .expect("connection");
    assert_eq!(
        connection.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Pending)
    );

    let key = ConsentMutationKey::new(
        &context,
        ConsentAction::StartConnect,
        &parent("project"),
        "00000000-0000-4000-8000-000000000040",
    );
    let stored = mutations.load(&key).await.expect("load").expect("record");
    assert_eq!(stored.claim.phase, ConsentMutationPhase::Committed);
    let stored_response = stored.claim.response.expect("stored response");
    assert!(!String::from_utf8_lossy(&stored_response).contains("issuer.example.invalid/authorize"));

    let replay = service
        .start_connect(&context, request, resolved())
        .await
        .expect("replay");
    assert!(replay.replay);
    assert!(!replay.consent.redirect.is_set());

    let cancel = control_v1::CancelConnectRequest {
        resource: resources_v1::AuthorizationAttemptResourceName {
            resource_parent: parent("project").into(),
            attempt_id: types::AuthorizationAttemptId {
                value: attempt_id.clone(),
            }
            .into(),
        }
        .into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000041".to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision: Some(status.stream_revision),
        }
        .into(),
    };
    let cancelled = service.cancel_connect(&context, cancel.clone()).await.expect("cancel");
    assert!(!cancelled.replay);
    assert_eq!(
        cancelled.response.status.as_option().expect("status").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Cancelled)
    );
    let (connection, _) = runtime
        .load_connection(&parent("project"), &connection_id)
        .await
        .expect("load connection")
        .expect("connection");
    assert_eq!(
        connection.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Aborted)
    );
    let cancel_key = ConsentMutationKey::new(
        &context,
        ConsentAction::CancelConnect,
        &parent("project"),
        "00000000-0000-4000-8000-000000000041",
    );
    assert_eq!(
        mutations
            .load(&cancel_key)
            .await
            .expect("load")
            .expect("record")
            .claim
            .phase,
        ConsentMutationPhase::Committed
    );
    let replayed = service.cancel_connect(&context, cancel).await.expect("cancel replay");
    assert!(replayed.replay);
}

#[tokio::test]
async fn exact_lost_ack_recovery_precedes_receipts() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let connections = connector_runtime(&js).await;
    let (runtime, mutations) = provision(&js, connections).await;
    let context = ConsentContext {
        tenant: "tenant".to_owned(),
        principal: "person".to_owned(),
    };
    let request_id = "00000000-0000-4000-8000-000000000050";
    let request = control_request(request_id);
    let key = ConsentMutationKey::new(&context, ConsentAction::StartConnect, &parent("project"), request_id);
    let request_uuid = CommandId::from_str(request_id).expect("request uuid");
    let command_id = CommandId::derive(&request_uuid.as_uuid(), key.storage_key().as_bytes());
    let attempt_id = types::AuthorizationAttemptId {
        value: stable_id(&key, b"connector.authorization_attempt.v1"),
    };
    let connection_id = types::ConnectionId {
        value: stable_id(&key, b"connector.connection.v1"),
    };
    let expires_at = buffa_types::google::protobuf::Timestamp {
        seconds: 1_600,
        nanos: 0,
        ..Default::default()
    };
    let begin = StartConnectPrerequisites::new(
        &request,
        resolved(),
        connection_id.clone(),
        attempt_id.clone(),
        expires_at.clone(),
    )
    .expect("prerequisites")
    .with_capsule(capsule_ref())
    .expect("capsule")
    .begin;

    runtime
        .begin_attempt(command_id, begin.clone())
        .await
        .expect("lost acknowledgement append");

    let service = ConsentService::new(
        runtime.clone(),
        TestCustody,
        mutations.clone(),
        AllowAll,
        TestRedirect::default(),
    )
    .with_clock(|| 1_000);
    let started = service
        .start_connect(&context, request.clone(), resolved())
        .await
        .expect("recovered start");
    assert!(!started.replay);
    assert_eq!(
        mutations.load(&key).await.expect("load").expect("record").claim.phase,
        ConsentMutationPhase::Committed
    );

    let other_request_id = "00000000-0000-4000-8000-000000000051";
    let other_request = control_request(other_request_id);
    let other_key = ConsentMutationKey::new(
        &context,
        ConsentAction::StartConnect,
        &parent("project"),
        other_request_id,
    );
    let other_uuid = CommandId::from_str(other_request_id).expect("request uuid");
    let other_command_id = CommandId::derive(&other_uuid.as_uuid(), other_key.storage_key().as_bytes());
    let other_attempt = types::AuthorizationAttemptId {
        value: stable_id(&other_key, b"connector.authorization_attempt.v1"),
    };
    let other_connection = types::ConnectionId {
        value: stable_id(&other_key, b"connector.connection.v1"),
    };
    let mut different = resolved();
    different.browser.state_nonce_id.value = "different-nonce".to_owned();
    let different_begin =
        StartConnectPrerequisites::new(&other_request, different, other_connection, other_attempt, expires_at)
            .expect("prerequisites")
            .with_capsule(capsule_ref())
            .expect("capsule")
            .begin;
    runtime
        .begin_attempt(other_command_id, different_begin)
        .await
        .expect("conflicting lost acknowledgement append");

    assert!(
        service
            .start_connect(&context, other_request, resolved())
            .await
            .is_err()
    );
    let claim = mutations.load(&other_key).await.expect("load").expect("claim");
    assert_eq!(claim.claim.phase, ConsentMutationPhase::OutcomeUnknown);
    assert!(claim.claim.response.is_none());
}

#[tokio::test]
async fn only_the_bound_consent_directory_tenant_can_route_to_custody() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (runtime, _) = provision(&js, connector_runtime(&js).await).await;
    let client = server.client().await;
    let state = SharedStateAuthority::new(RotatingStateVerifier::new(
        StateKeyring::new(),
        ConsentStateAudience {
            environment: "test".into(),
            callback_host: "console.example.invalid".into(),
        },
    ));
    let build = |runtime: &ConsentRuntime, tenant: &str| {
        let sender = nkeys::XKey::new();
        let recipient = nkeys::XKey::new();
        let exchange =
            NatsAuthorizationCodeExchanger::new(client.clone(), &ExchangeRoute::new(tenant, "connections").unwrap())
                .unwrap();
        runtime.callback_ingress(
            PinnedAuthorizationMetadata::new("test", [(app(), "https://console.example.invalid/callback".into())])
                .unwrap(),
            &state,
            HmacCallbackBindings::new(
                BrowserBindingKey::generate().unwrap(),
                InitiatorBindingKeys::new(1, [3; 32]).unwrap(),
            ),
            XkeyCallbackSealer::new(
                ConnectionsServiceXkey::from_seed(&sender.seed().unwrap()).unwrap(),
                SecretsServiceXkey::from_public_key(&recipient.public_key()).unwrap(),
                StaticXkeyRegistration::new([sender.public_key()]),
            ),
            exchange,
        )
    };
    assert!(matches!(
        build(&runtime, "tenant"),
        Err(ConsentRuntimeError::CallbackTenantMismatch)
    ));
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "CALLBACK_DIRECTORY".to_owned(),
            storage: stream::StorageType::File,
            ..Default::default()
        })
        .await
        .unwrap();
    let bound = runtime.with_callback_directory("tenant".into(), bucket).unwrap();
    assert!(matches!(
        build(&bound, "different"),
        Err(ConsentRuntimeError::CallbackTenantMismatch)
    ));
    assert!(build(&bound, "tenant").is_ok());
}
