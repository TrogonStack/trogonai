#![allow(clippy::expect_used)]

use async_nats::jetstream::{self, kv};
use buffa::Message as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput,
    SubjectPrefix, SubjectPrefixInput,
};
use sha2::{Digest as _, Sha256};
use std::sync::Arc;
use std::time::Duration;
use trogon_connector_control::admin::{
    AdminAction, AdminAuthorizer, AdminContext, AdminError, AdminNamespace, AdminParent, AdminRequestEntry,
    AdminRequestKey, AdminRequestStore, ProviderAdministration,
};
use trogon_connector_control::catalog::PublishRelease;
use trogon_connector_control::connection_control::{
    ConnectionAction, ConnectionAuthority, ConnectionAuthorizer, ConnectionControl, ConnectionControlError,
};
use trogon_connector_control::connections::ReserveConnection;
use trogon_connector_control::onboarding::{GrantProvisioning, OnboardingStore, QualificationClient};
use trogon_connector_control::provider_apps::{ReserveApp, UpdateApp};
use trogon_connector_control::runtime::{ConnectorRuntime, KvAdminRequests};
use trogon_connector_control::transport::{
    RequestAuthenticator, serve_connection_control, serve_provider_configuration,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::administration::v1alpha1 as admin_v1;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::provider_apps::v1alpha1 as apps_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use trogonai_credential_broker_proto::provisioning::v1alpha1 as qualification_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

struct AllowAll;

struct NoQualification;

impl QualificationClient for NoQualification {
    type Error = std::io::Error;

    async fn qualify(&self, _: types::ProvisioningRef) -> Result<qualification_v1::QualificationStatus, Self::Error> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    async fn get(&self, _: types::ProvisioningRef) -> Result<qualification_v1::GetQualificationResponse, Self::Error> {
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

fn definition() -> catalog_v1::ConnectorDefinition {
    catalog_v1::ConnectorDefinition {
        authentication_methods: vec![catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into()],
        credential_roles: vec![catalog_v1::CredentialRoleDefinition {
            role: types::CredentialRoleName {
                value: "access".to_owned(),
            }
            .into(),
            kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
        }],
        egress_hosts: vec![
            trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost {
                host: "api.example.invalid".to_owned(),
                port: 443,
            },
        ],
        ..Default::default()
    }
}

fn publish_release() -> PublishRelease {
    let definition = definition();
    let bytes = definition.encode_to_vec();
    PublishRelease::try_from(catalog_v1::PublishConnectorRelease {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition: definition.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into(),
        definition_bytes: bytes,
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
        }
        .into(),
    })
    .expect("valid command")
}

fn project_parent() -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(
            types::ProjectResourceParent {
                project_id: ProjectId {
                    value: "project".to_owned(),
                }
                .into(),
            },
        ))),
    }
}

fn reserve_app() -> ReserveApp {
    ReserveApp::try_from(apps_v1::ReserveProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        origin: apps_v1::ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: types::ConnectorId {
            value: "linear".to_owned(),
        }
        .into(),
        issuer: types::Issuer {
            value: "https://login.example.invalid".to_owned(),
        }
        .into(),
        resource_parent: project_parent().into(),
    })
    .expect("valid command")
}

fn activate_app() -> UpdateApp {
    UpdateApp::try_from(apps_v1::ActivateProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        kind: apps_v1::ProviderAppKind {
            kind: Some(apps_v1::provider_app_kind::Kind::OauthClient(Box::new(
                apps_v1::OAuthClientApp {
                    client_id: "client".to_owned(),
                    client_authentication_method: types::ClientAuthenticationMethod::ClientSecretBasic.into(),
                    client_secret: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef {
                        id: "secret".to_owned(),
                    }
                    .into(),
                    issuer: types::Issuer {
                        value: "https://login.example.invalid".to_owned(),
                    }
                    .into(),
                    ..Default::default()
                },
            ))),
        }
        .into(),
        discovery: Default::default(),
        resource_parent: project_parent().into(),
    })
    .expect("valid command")
}

#[tokio::test]
async fn runtime_persists_release_and_app_streams() {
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
        js,
        events,
        snapshots,
        projections,
        "platform.connections.catalog.events.v1alpha1",
        "connections.provider_apps.events.v1alpha1",
        "connections.connections.events.v1alpha1",
    )
    .expect("protected runtime");

    let publish = publish_release();
    let parent = publish.as_ref().resource_parent.as_option().expect("release parent");
    let revision = runtime.publish_release(&publish).await.expect("publish");
    assert!(revision > 0);
    let (release, loaded_revision) = runtime.load_release(parent, "v1").await.expect("load release");
    assert_eq!(loaded_revision, Some(revision));
    assert_eq!(
        release.present().expect("release").resource_parent.as_option(),
        Some(parent)
    );
    let intent = types::ProvisioningRef {
        operation_id: types::CredentialOperationId {
            value: "qualify-testing".into(),
        }
        .into(),
        connection: types::ConnectionRef {
            connection_id: types::ConnectionId {
                value: "candidate".into(),
            }
            .into(),
            resource_parent: types::ProjectResourceParent {
                project_id: ProjectId {
                    value: "project".into(),
                }
                .into(),
            }
            .into(),
            configuration_digest: types::Digest {
                algorithm: "sha256".into(),
                value: Sha256::digest(b"configuration").to_vec(),
            }
            .into(),
            connector_release_ref: types::ConnectorReleaseRef {
                resource_parent: parent.clone().into(),
                release_id: publish.as_ref().release_id.clone(),
                definition_digest: publish.as_ref().definition_digest.clone(),
            }
            .into(),
        }
        .into(),
        authorization_generation: 1,
        owner: types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                project_id: ProjectId {
                    value: "project".into(),
                }
                .into(),
            }))),
        }
        .into(),
    };
    let different = types::ProvisioningRef {
        authorization_generation: 2,
        ..intent.clone()
    };
    let (first, second) = tokio::join!(
        runtime.save_provisioning(intent.clone()),
        runtime.save_provisioning(different.clone())
    );
    let first_won = matches!(first, Ok(trogon_connector_control::ProvisioningWrite::Recorded)) && second.is_err();
    let second_won = matches!(second, Ok(trogon_connector_control::ProvisioningWrite::Recorded)) && first.is_err();
    assert!(first_won || second_won, "exactly one provisioning intent must win");
    let committed = if first_won { intent } else { different };
    assert_eq!(
        runtime.load_provisioning("qualify-testing").await.expect("load intent"),
        Some(committed.clone())
    );
    assert_eq!(
        runtime.save_provisioning(committed).await.expect("idempotent write"),
        trogon_connector_control::ProvisioningWrite::Existing
    );

    let revision = runtime.reserve_app(&reserve_app()).await.expect("reserve app");
    assert!(revision > 0);
    let revision = runtime
        .update_app(&activate_app(), revision)
        .await
        .expect("activate app");
    let (app, loaded_revision) = runtime.load_app(&project_parent(), "app").await.expect("load app");
    assert_eq!(loaded_revision, Some(revision));
    assert_eq!(
        app.present().map(|app| app.lifecycle.to_i32()),
        Some(apps_v1::ProviderAppLifecycle::Active as i32)
    );

    let (releases, _) = runtime
        .list_releases(
            &types::ConnectorReleaseParent {
                connector_id: types::ConnectorId {
                    value: "linear".to_owned(),
                }
                .into(),
            },
            50,
            None,
        )
        .await
        .expect("list releases");
    assert_eq!(releases.len(), 1);

    let mut another = publish_release().as_ref().clone();
    let another_parent = types::ConnectorReleaseParent {
        connector_id: types::ConnectorId {
            value: "another".into(),
        }
        .into(),
    };
    let (absent, absent_revision) = runtime
        .load_release(&another_parent, "v1")
        .await
        .expect("load absent release");
    assert!(absent.present().is_none());
    assert_eq!(absent_revision, None);
    another.resource_parent = another_parent.clone().into();
    let another_revision = runtime
        .publish_release(&PublishRelease::try_from(another).expect("other release"))
        .await
        .expect("same version in another connector");
    let (another_release, loaded_revision) = runtime
        .load_release(&another_parent, "v1")
        .await
        .expect("load other release");
    assert_eq!(loaded_revision, Some(another_revision));
    assert_eq!(
        another_release
            .present()
            .expect("other release")
            .resource_parent
            .as_option(),
        Some(&another_parent)
    );
    assert_eq!(
        runtime
            .load_release(parent, "v1")
            .await
            .expect("reload original release")
            .0,
        release
    );
    let (other_releases, _) = runtime
        .list_releases(&another_parent, 50, None)
        .await
        .expect("list other connector");
    assert_eq!(other_releases.len(), 1);

    let (apps, _) = runtime.list_apps(&project_parent(), 50, None).await.expect("list apps");
    assert_eq!(apps.len(), 1);
    let mut second_release = publish.as_ref().clone();
    second_release.release_id = types::ConnectorReleaseId { value: "v2".into() }.into();
    runtime
        .publish_release(&PublishRelease::try_from(second_release).expect("second release"))
        .await
        .expect("publish second release");

    let control_runtime = runtime.clone();
    let control_requests = KvAdminRequests::new(requests.clone());
    let admin = Arc::new(ProviderAdministration::new(
        runtime,
        AllowAll,
        KvAdminRequests::new(requests),
        trogon_connector_control::PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
    ));
    let mut reserve = reserve_app().as_ref().clone();
    reserve.provider_app_id = types::ProviderAppId {
        value: "app2".to_owned(),
    }
    .into();
    let request = admin_v1::CreateProviderAppRequest {
        reservation: resources_v1::CreateProviderAppRequest {
            parent: project_parent().into(),
            command: reserve.into(),
        }
        .into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000010".to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs() as i64)
                    .unwrap_or_default(),
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision: None,
        }
        .into(),
    };
    let context = AdminContext {
        namespace: AdminNamespace::Tenant("tenant".to_owned()),
        principal: "operator".to_owned(),
    };
    let page = |parent: &types::ConnectorReleaseParent, page_token| resources_v1::ListConnectorReleasesRequest {
        parent: parent.clone().into(),
        page: resources_v1::ResourcePageRequest {
            page_size: Some(1),
            page_token,
        }
        .into(),
    };
    let first_page = admin
        .list_connector_releases(&context, page(parent, None))
        .await
        .expect("first page");
    let cursor = first_page.next_page_token.expect("cursor");
    let second_page = admin
        .list_connector_releases(&context, page(parent, Some(cursor.clone())))
        .await
        .expect("next page");
    assert_eq!(second_page.resources[0].resource.release_id.value, "v2");
    assert!(second_page.next_page_token.is_none());
    let other_caller = AdminContext {
        principal: "other-operator".into(),
        ..context.clone()
    };
    assert!(
        admin
            .list_connector_releases(&other_caller, page(parent, Some(cursor.clone())))
            .await
            .is_err()
    );
    let other_tenant = AdminContext {
        namespace: AdminNamespace::Tenant("other-tenant".into()),
        ..context.clone()
    };
    assert!(
        admin
            .list_connector_releases(&other_tenant, page(parent, Some(cursor.clone())))
            .await
            .is_err()
    );
    assert!(
        admin
            .list_connector_releases(&context, page(&another_parent, Some(cursor.clone())))
            .await
            .is_err()
    );
    assert!(
        admin
            .list_connector_releases(&context, page(parent, Some(format!("A{cursor}"))))
            .await
            .is_err()
    );

    let first = admin
        .create_provider_app(&context, request.clone())
        .await
        .expect("create app");
    let second = admin.create_provider_app(&context, request).await.expect("recover app");
    assert_eq!(first, second);
    assert!(
        admin
            .list_connector_releases(&context, page(parent, Some(cursor)))
            .await
            .is_err()
    );

    let client = server.client().await;
    let _service = serve_provider_configuration(
        &client,
        "connector-admin",
        admin,
        Arc::new(FixedAuthenticator {
            context: AdminContext {
                namespace: AdminNamespace::Tenant("tenant".to_owned()),
                principal: "operator".to_owned(),
            },
        }),
    )
    .await
    .expect("serve administration");

    let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new("connector-admin")).expect("prefix");
    let service = ServiceName::from_input(&ServiceNameInput::new("ProviderConfigurationService")).expect("service");
    let method = MethodName::from_input(&MethodNameInput::new("GetConnectorRelease")).expect("method");
    let endpoint = EndpointBinding::new(&prefix, &service, method, DiscoveryMetadata::default()).expect("endpoint");
    let get_release = resources_v1::GetConnectorReleaseRequest {
        resource: resources_v1::ConnectorReleaseResourceName {
            resource_parent: parent.clone().into(),
            release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        }
        .into(),
    };
    let response: resources_v1::GetConnectorReleaseResponse = grpc_nats_micro::client::request(
        &client,
        &endpoint,
        ContentType::Protobuf,
        &get_release,
        Duration::from_secs(5),
    )
    .await
    .expect("get release over NATS");
    assert_eq!(
        response
            .resource
            .as_option()
            .and_then(|resource| resource.state.as_option())
            .and_then(|state| state.release_id.as_option())
            .map(|id| id.value.as_str()),
        Some("v1")
    );
    let request_bytes = get_release.encode_to_vec();
    let raw_subject = "connector-admin.ProviderConfigurationService.GetConnectorRelease";
    for malformed in [
        [request_bytes.as_slice(), request_bytes.as_slice()].concat(),
        [request_bytes.as_slice(), &[0x10, 0x01]].concat(),
        vec![0; 32 * 1024 + 1],
    ] {
        let response = client
            .request(raw_subject, malformed.into())
            .await
            .expect("malformed request reply");
        assert_eq!(
            response
                .headers
                .as_ref()
                .and_then(|headers| headers.get(grpc_nats_micro::constants::HEADER_ERROR_CODE))
                .map(async_nats::HeaderValue::as_str),
            Some("3")
        );
    }

    let project = types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".into(),
        }
        .into(),
    };
    let connection_id = types::ConnectionId {
        value: "status-fixture".into(),
    };
    let connection_revision = control_runtime
        .reserve_connection(
            &ReserveConnection::try_from(connections_v1::ReserveConnection {
                connection_id: connection_id.clone().into(),
                owner: types::ConnectionOwner {
                    owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                        project_id: project.project_id.clone(),
                    }))),
                }
                .into(),
                connector_release_ref: types::ConnectorReleaseRef {
                    release_id: publish.as_ref().release_id.clone(),
                    definition_digest: publish.as_ref().definition_digest.clone(),
                    resource_parent: publish.as_ref().resource_parent.clone(),
                }
                .into(),
                resource_parent: project.clone().into(),
                ..Default::default()
            })
            .expect("valid command"),
        )
        .await
        .expect("reserve Connection");
    let request_id = control_v1::ControlRequestId {
        value: "00000000-0000-4000-8000-000000000025".into(),
    };
    let receipt = control_v1::ControlRequestRecord {
        resource_parent: project.clone().into(),
        request_id: request_id.clone().into(),
        action: control_v1::ControlAction::ProvisionGrantConnection.into(),
        phase: control_v1::ControlRequestPhase::Committed.into(),
        ..Default::default()
    };
    control_requests
        .put(
            AdminRequestKey {
                namespace: "tenant:tenant".into(),
                principal: "operator".into(),
                action: "ProvisionGrantConnection".into(),
                parent: "project".into(),
                request_id: request_id.value.clone(),
            },
            AdminRequestEntry {
                intent_digest: [0; 32],
                response: control_v1::ProvisionGrantConnectionResponse {
                    receipt: receipt.clone().into(),
                }
                .encode_to_vec(),
            },
        )
        .await
        .expect("record fixture receipt");
    let status_service = Arc::new(ConnectionControl::new(
        control_runtime.clone(),
        AllowAll,
        control_requests.clone(),
    ));
    let service = Arc::new(GrantProvisioning::new(
        control_runtime,
        NoQualification,
        control_requests,
        AllowAll,
    ));
    let _control = serve_connection_control(
        &client,
        "connector-admin",
        service,
        status_service,
        Arc::new(FixedAuthenticator { context }),
    )
    .await
    .expect("serve Connection control");
    let name = ServiceName::from_input(&ServiceNameInput::new("ConnectionControlService")).expect("service");
    let method = MethodName::from_input(&MethodNameInput::new("GetControlRequest")).expect("method");
    let endpoint = EndpointBinding::new(&prefix, &name, method, DiscoveryMetadata::default()).expect("endpoint");
    let response: control_v1::GetControlRequestResponse = grpc_nats_micro::client::request(
        &client,
        &endpoint,
        ContentType::Protobuf,
        &control_v1::GetControlRequestRequest {
            parent: project.clone().into(),
            request_id: request_id.into(),
            action: control_v1::ControlAction::ProvisionGrantConnection.into(),
        },
        Duration::from_secs(5),
    )
    .await
    .expect("read receipt over NATS");
    assert_eq!(response.receipt.as_option(), Some(&receipt));

    let method = MethodName::from_input(&MethodNameInput::new("GetConnectionStatus")).expect("method");
    let endpoint = EndpointBinding::new(&prefix, &name, method, DiscoveryMetadata::default()).expect("endpoint");
    let response: control_v1::GetConnectionStatusResponse = grpc_nats_micro::client::request(
        &client,
        &endpoint,
        ContentType::Protobuf,
        &control_v1::GetConnectionStatusRequest {
            resource: types::ConnectionResourceName {
                resource_parent: project.into(),
                connection_id: connection_id.clone().into(),
            }
            .into(),
        },
        Duration::from_secs(5),
    )
    .await
    .expect("read Connection status over NATS");
    let status = response.status.as_option().expect("status");
    assert_eq!(
        status
            .resource
            .as_option()
            .and_then(|resource| resource.connection_id.as_option()),
        Some(&connection_id)
    );
    assert_eq!(
        status.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Pending)
    );
    assert_eq!(status.stream_revision, connection_revision);
}
