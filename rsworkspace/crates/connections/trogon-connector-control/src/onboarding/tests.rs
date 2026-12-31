use catalog_v1::user_exchange_profile::{Protocol, SubjectSource};

use super::*;
use crate::admin::{AdminNamespace, AllowAll, InMemoryAdminRequests};
use crate::connections::{ConnectionDecideError, ConnectionEvent, ConnectionEvolveError, ConnectionState};
use std::collections::HashMap;
use std::sync::Mutex;
use trogon_decider::{DecisionError, Evolve as _};
use trogon_decider_testing::evaluate_decision;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;

struct FixedClock;

impl Clock for FixedClock {
    fn now_seconds(&self) -> i64 {
        1_000
    }
}

#[derive(Default)]
struct FakeStore {
    releases: Mutex<HashMap<String, (ConnectorRelease, u64)>>,
    apps: Mutex<HashMap<(String, String), (ProviderApp, u64)>>,
    connections: Mutex<HashMap<(String, String), (ConnectionState, u64)>>,
    provisioning: Mutex<HashMap<String, types::ProvisioningRef>>,
}

fn project_parent(project: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    }
}

fn app_parent(project: &str) -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(project_parent(
            project,
        )))),
    }
}

fn release() -> ConnectorRelease {
    let definition = catalog_v1::ConnectorDefinition {
        authentication_methods: vec![
            catalog_v1::AuthenticationMethod::ClientCredentials.into(),
            catalog_v1::AuthenticationMethod::UserExchange.into(),
        ],
        oauth: catalog_v1::OAuthProfile {
            endpoints: Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
                catalog_v1::OAuthEndpoints {
                    issuer: types::Issuer {
                        value: "https://issuer.example.invalid".to_owned(),
                    }
                    .into(),
                    exchange_url: "https://issuer.example.invalid/token".to_owned(),
                    ..Default::default()
                },
            ))),
            client_authentication_methods: vec![types::ClientAuthenticationMethod::ClientSecretBasic.into()],
            ..Default::default()
        }
        .into(),
        identity_probe: catalog_v1::IdentityProbe {
            subject_kind: types::ProviderSubjectKind::App.into(),
            ..Default::default()
        }
        .into(),
        client_credentials: catalog_v1::GrantAccessTarget {
            expected_recipient: "https://api.example.invalid".into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let bytes = definition.encode_to_vec();
    ConnectorRelease {
        release_id: types::ConnectorReleaseId {
            value: "release".to_owned(),
        }
        .into(),
        definition: definition.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into(),
        definition_bytes: bytes,
        standing: catalog_v1::ConnectorReleaseStanding::Published.into(),
        deprecation: Default::default(),
        block_reason: None,
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "example".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn release_ref(release: &ConnectorRelease) -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: release.release_id.clone(),
        definition_digest: release.definition_digest.clone(),
        resource_parent: release.resource_parent.clone(),
    }
}

fn update_release_definition(release: &mut ConnectorRelease, definition: catalog_v1::ConnectorDefinition) {
    let bytes = definition.encode_to_vec();
    release.definition_digest = types::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(&bytes).to_vec(),
    }
    .into();
    release.definition_bytes = bytes;
    release.definition = definition.into();
}

fn app(project: &str, app_id: &str) -> ProviderApp {
    ProviderApp {
        provider_app_id: types::ProviderAppId {
            value: app_id.to_owned(),
        }
        .into(),
        origin: apps_v1::ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: types::ConnectorId {
            value: "example".to_owned(),
        }
        .into(),
        issuer: types::Issuer {
            value: "https://issuer.example.invalid".to_owned(),
        }
        .into(),
        lifecycle: apps_v1::ProviderAppLifecycle::Active.into(),
        kind: apps_v1::ProviderAppKind {
            kind: Some(apps_v1::provider_app_kind::Kind::GrantClient(Box::new(
                apps_v1::GrantClientApp {
                    client_id: "client".to_owned(),
                    issuer: types::Issuer {
                        value: "https://issuer.example.invalid".to_owned(),
                    }
                    .into(),
                    client_authentication: Some(apps_v1::grant_client_app::ClientAuthentication::ClientSecretBasic(
                        Box::new(trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef {
                            id: "secret".to_owned(),
                        }),
                    )),
                    ..Default::default()
                },
            ))),
        }
        .into(),
        resource_parent: app_parent(project).into(),
        ..Default::default()
    }
}

impl OnboardingStore for FakeStore {
    type Error = std::convert::Infallible;

    async fn load_release(
        &self,
        _parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        Ok(self.releases.lock().expect("lock").get(release_id).cloned())
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        Ok(self
            .apps
            .lock()
            .expect("lock")
            .get(&(format!("{parent:?}"), app_id.to_owned()))
            .cloned())
    }

    async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        _page_size: u32,
        _page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
        let key = format!("{parent:?}");
        let resources = self
            .apps
            .lock()
            .expect("lock")
            .iter()
            .filter(|((parent, _), _)| parent == &key)
            .map(|(_, (app, revision))| resources_v1::ProviderAppResource {
                resource: resources_v1::ProviderAppResourceName {
                    resource_parent: app.resource_parent.clone(),
                    provider_app_id: app.provider_app_id.clone(),
                }
                .into(),
                state: app.clone().into(),
                stream_revision: *revision,
            })
            .collect();
        Ok((resources, None))
    }

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        Ok(self
            .connections
            .lock()
            .expect("lock")
            .get(&(format!("{parent:?}"), connection_id.to_owned()))
            .map(|(state, revision)| (state.present().cloned().expect("present"), *revision)))
    }

    async fn reserve_connection(&self, command: ReserveConnection) -> Result<u64, Self::Error> {
        let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
        let id = command
            .0
            .connection_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let (state, events) = evaluate_decision(ConnectionState::default(), &command).expect("decide");
        assert_eq!(events.len(), 1);
        self.connections
            .lock()
            .expect("lock")
            .insert((format!("{parent:?}"), id), (state, 1));
        Ok(1)
    }

    async fn update_connection(&self, command: UpdateConnection, _expected_revision: u64) -> Result<u64, Self::Error> {
        let (parent, id) = match &command {
            UpdateConnection::Activate(command) => (&command.resource_parent, &command.connection_id),
            UpdateConnection::CompleteReconnect(command) => (&command.resource_parent, &command.connection_id),
            UpdateConnection::ReplaceBindings(command) => (&command.resource_parent, &command.connection_id),
            UpdateConnection::Revoke(command) => (&command.resource_parent, &command.connection_id),
            UpdateConnection::Abort(command) => (&command.resource_parent, &command.connection_id),
        };
        let parent = parent.as_option().cloned().unwrap_or_default();
        let id = id.as_option().map(|id| id.value.clone()).unwrap_or_default();
        let key = (format!("{parent:?}"), id);
        let mut connections = self.connections.lock().expect("lock");
        let (connection, revision) = connections.get_mut(&key).expect("connection");
        let (state, events) = evaluate_decision(connection.clone(), &command).expect("decide");
        assert_eq!(events.len(), 1);
        *connection = state;
        *revision += 1;
        Ok(*revision)
    }

    async fn save_provisioning(&self, provisioning: types::ProvisioningRef) -> Result<ProvisioningWrite, Self::Error> {
        let id = provisioning
            .operation_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut intents = self.provisioning.lock().expect("lock");
        Ok(match intents.entry(id) {
            std::collections::hash_map::Entry::Occupied(existing) => {
                assert_eq!(existing.get(), &provisioning);
                ProvisioningWrite::Existing
            }
            std::collections::hash_map::Entry::Vacant(existing) => {
                existing.insert(provisioning);
                ProvisioningWrite::Recorded
            }
        })
    }

    async fn load_provisioning(&self, operation_id: &str) -> Result<Option<types::ProvisioningRef>, Self::Error> {
        Ok(self.provisioning.lock().expect("lock").get(operation_id).cloned())
    }
}

struct FakeQualification;

struct UnrelatedQualification;

#[derive(Default)]
struct LostQualification {
    calls: std::sync::atomic::AtomicUsize,
}

impl QualificationClient for LostQualification {
    type Error = std::io::Error;

    async fn qualify(
        &self,
        _provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::QualificationStatus, Self::Error> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
    }

    async fn get(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::GetQualificationResponse, Self::Error> {
        let status = FakeQualification.qualify(provisioning).await.expect("status");
        Ok(provisioning_v1::GetQualificationResponse {
            result: Some(provisioning_v1::get_qualification_response::Result::Status(Box::new(
                status,
            ))),
        })
    }
}

impl QualificationClient for UnrelatedQualification {
    type Error = std::convert::Infallible;

    async fn qualify(
        &self,
        mut provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::QualificationStatus, Self::Error> {
        provisioning.operation_id = types::CredentialOperationId {
            value: "different-operation".into(),
        }
        .into();
        FakeQualification.qualify(provisioning).await
    }

    async fn get(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::GetQualificationResponse, Self::Error> {
        FakeQualification.get(provisioning).await
    }
}

impl QualificationClient for FakeQualification {
    type Error = std::convert::Infallible;

    async fn qualify(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::QualificationStatus, Self::Error> {
        let subject_kind = if owner_is_person(&provisioning.owner).is_some() {
            types::ProviderSubjectKind::User
        } else {
            types::ProviderSubjectKind::App
        };
        let authorization = connections_v1::AuthorizationRecord {
            provider_account: types::ProviderAccount {
                subject_kind: subject_kind.into(),
                fingerprint: types::ProviderAccountFingerprint {
                    value: vec![7; 32],
                    generation: 1,
                }
                .into(),
                ..Default::default()
            }
            .into(),
            account_claim_id: types::ProviderAccountClaimId {
                value: "claim".to_owned(),
            }
            .into(),
            granted_authority: types::GrantedAuthority {
                scopes: Vec::new(),
                resource_refs: Vec::new(),
                evidence: types::ScopeEvidence::ProviderReported.into(),
            }
            .into(),
            bindings: vec![types::CredentialBinding {
                role: types::CredentialRoleName {
                    value: "access".to_owned(),
                }
                .into(),
                secret_ref: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef {
                    id: "credential".to_owned(),
                }
                .into(),
                binding_generation: 1,
                borrowed: false,
            }],
            authorization_generation: provisioning.authorization_generation,
            provisioning: provisioning.clone().into(),
            ..Default::default()
        };
        let qualified = provisioning_v1::QualifiedConnection {
            authorization: authorization.into(),
            registry_epoch: 1,
            registry_revision: 1,
            valid_until: buffa_types::google::protobuf::Timestamp {
                seconds: 2_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
        };
        Ok(provisioning_v1::QualificationStatus {
            provisioning: provisioning.into(),
            result: Some(provisioning_v1::qualification_status::Result::Qualified(Box::new(
                qualified,
            ))),
        })
    }

    async fn get(
        &self,
        _provisioning: types::ProvisioningRef,
    ) -> Result<provisioning_v1::GetQualificationResponse, Self::Error> {
        Ok(Default::default())
    }
}

fn context(principal: &str) -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant("tenant".to_owned()),
        principal: principal.to_owned(),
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

fn create_request(request_id: &str) -> control_v1::ProvisionGrantConnectionRequest {
    let release = release();
    control_v1::ProvisionGrantConnectionRequest {
        mutation: mutation(request_id, None).into(),
        target: Some(control_v1::provision_grant_connection_request::Target::Create(
            Box::new(control_v1::NewGrantConnection {
                parent: project_parent("project").into(),
                owner: types::ConnectionOwner {
                    owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                        project_id: ProjectId {
                            value: "project".to_owned(),
                        }
                        .into(),
                    }))),
                }
                .into(),
                connector_release: release_ref(&release).into(),
                optional_scopes: Vec::new(),
                method: Some(control_v1::new_grant_connection::Method::ClientCredentials(
                    Box::default(),
                )),
                apps: Default::default(),
            }),
        )),
    }
}

fn provisioning(
    store: FakeStore,
    qualification: FakeQualification,
) -> GrantProvisioning<FakeStore, FakeQualification, InMemoryAdminRequests> {
    GrantProvisioning::new(store, qualification, InMemoryAdminRequests::new(), AllowAll).with_clock(FixedClock)
}

#[tokio::test]
async fn provisions_and_activates_a_machine_connection() {
    let release = release();
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("lock")
        .insert("release".to_owned(), (release.clone(), 1));
    store.apps.lock().expect("lock").insert(
        (format!("{:?}", app_parent("project")), "app".to_owned()),
        (app("project", "app"), 1),
    );
    let provisioning = provisioning(store, FakeQualification);
    let response = provisioning
        .provision_grant_connection(
            &context("operator"),
            create_request("00000000-0000-4000-8000-000000000001"),
        )
        .await
        .expect("provision");
    let receipt = response.receipt.as_option().expect("receipt");
    assert_eq!(
        receipt.phase.to_i32(),
        control_v1::ControlRequestPhase::Committed as i32
    );
    let connection_id = receipt
        .connection
        .as_option()
        .and_then(|connection| connection.connection_id.as_option())
        .map(|id| id.value.clone())
        .expect("connection id");
    let (connection, revision) = provisioning
        .store
        .load_connection(&project_parent("project"), &connection_id)
        .await
        .expect("load")
        .expect("connection");
    assert_eq!(revision, 2);
    assert_eq!(
        connection.lifecycle.to_i32(),
        connections_v1::ConnectionLifecycle::Active as i32
    );
    assert_eq!(
        connection
            .authorization
            .as_option()
            .map(|authorization| authorization.authorization_generation),
        Some(1)
    );
}

#[tokio::test]
async fn an_explicit_requester_app_cannot_belong_to_another_project() {
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("lock")
        .insert("release".to_owned(), (release(), 1));
    store.apps.lock().expect("lock").insert(
        (format!("{:?}", app_parent("other-project")), "app".to_owned()),
        (app("other-project", "app"), 1),
    );
    let provisioning = provisioning(store, FakeQualification);
    let mut request = create_request("00000000-0000-4000-8000-000000000011");
    let Some(control_v1::provision_grant_connection_request::Target::Create(create)) = request.target.as_mut() else {
        panic!("create request");
    };
    create.apps = control_v1::GrantAppSelection {
        requester: types::ProviderAppRef {
            resource_parent: app_parent("other-project").into(),
            provider_app_id: types::ProviderAppId { value: "app".into() }.into(),
        }
        .into(),
        actor: Default::default(),
    }
    .into();
    let error = provisioning
        .provision_grant_connection(&context("operator"), request)
        .await
        .expect_err("foreign app");
    assert_eq!(error, AdminError::ResourceNotAvailable);
    assert!(provisioning.store.connections.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn an_omitted_actor_pin_uses_the_separately_reviewed_actor_release() {
    let actor_connector = types::ConnectorId {
        value: "actor-connector".into(),
    };
    let mut actor_release = release();
    actor_release.release_id = types::ConnectorReleaseId {
        value: "actor-release".into(),
    }
    .into();
    actor_release.resource_parent = types::ConnectorReleaseParent {
        connector_id: actor_connector.clone().into(),
    }
    .into();
    let role = types::CredentialRoleName {
        value: "actor-access".into(),
    };
    let mut actor_definition = actor_release.definition.as_option().expect("definition").clone();
    actor_definition
        .credential_roles
        .push(catalog_v1::CredentialRoleDefinition {
            role: role.clone().into(),
            kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog_v1::AuthenticationMethod::ClientCredentials.into(),
        });
    update_release_definition(&mut actor_release, actor_definition);

    let mut target = release();
    let mut definition = target.definition.as_option().expect("definition").clone();
    definition.client_credentials = Default::default();
    definition.authentication_methods = vec![catalog_v1::AuthenticationMethod::UserExchange.into()];
    definition.identity_probe.as_option_mut().expect("probe").subject_kind = types::ProviderSubjectKind::User.into();
    definition.user_exchange = catalog_v1::UserExchangeProfile {
        protocol: Some(Protocol::TokenExchange(Box::new(catalog_v1::Rfc8693Grant {
            actor: catalog_v1::ExchangeActorProfile {
                source: catalog_v1::ExchangeSourceRole {
                    release: release_ref(&actor_release).into(),
                    role: role.into(),
                }
                .into(),
                assertion: Default::default(),
            }
            .into(),
        }))),
        subject_source: Some(SubjectSource::FederatedUser(Box::default())),
        ..Default::default()
    }
    .into();
    update_release_definition(&mut target, definition);

    let store = FakeStore::default();
    store.releases.lock().expect("lock").extend([
        ("release".to_owned(), (target.clone(), 1)),
        ("actor-release".to_owned(), (actor_release, 1)),
    ]);
    let mut actor_app = app("project", "actor");
    actor_app.connector_id = actor_connector.into();
    store.apps.lock().expect("lock").extend([
        (
            (format!("{:?}", app_parent("project")), "requester".into()),
            (app("project", "requester"), 1),
        ),
        ((format!("{:?}", app_parent("project")), "actor".into()), (actor_app, 1)),
    ]);
    let provisioning = provisioning(store, FakeQualification);
    let id = "00000000-0000-4000-8000-000000000013";
    let mut request = create_request(id);
    let Some(control_v1::provision_grant_connection_request::Target::Create(create)) = request.target.as_mut() else {
        panic!("create request");
    };
    create.connector_release = release_ref(&target).into();
    create.owner = types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "operator".into(),
            }
            .into(),
        }))),
    }
    .into();
    create.method = Some(control_v1::new_grant_connection::Method::FederatedUserExchange(
        Box::default(),
    ));
    let response = provisioning
        .provision_grant_connection(&context("operator"), request)
        .await
        .expect("qualified connection");
    let connection_id = &response.receipt.connection.connection_id.value;
    let (connection, _) = provisioning
        .store
        .load_connection(&project_parent("project"), connection_id)
        .await
        .expect("load")
        .expect("connection");
    assert_eq!(connection.provider_app_ref.provider_app_id.value, "requester");
    let Some(connections_v1::authentication::Method::UserExchange(exchange)) =
        connection.configuration.configuration.authentication.method.as_ref()
    else {
        panic!("user exchange");
    };
    assert_eq!(exchange.actor_app_ref.provider_app_id.value, "actor");
}

#[tokio::test]
async fn qualification_for_another_operation_cannot_activate_the_connection() {
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("lock")
        .insert("release".into(), (release(), 1));
    store.apps.lock().expect("lock").insert(
        (format!("{:?}", app_parent("project")), "app".into()),
        (app("project", "app"), 1),
    );
    let provisioning = GrantProvisioning::new(store, UnrelatedQualification, InMemoryAdminRequests::new(), AllowAll)
        .with_clock(FixedClock);
    let id = "00000000-0000-4000-8000-000000000012";
    assert!(
        provisioning
            .provision_grant_connection(&context("operator"), create_request(id))
            .await
            .is_err()
    );
    let parent = project_parent("project");
    let connection_id = request_identity(
        &provisioning.request_key(&context("operator"), &parent, id),
        b"connector.connection.v1",
    );
    let (connection, _) = provisioning
        .store
        .load_connection(&parent, &connection_id)
        .await
        .expect("load")
        .expect("reserved");
    assert_eq!(
        connection.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Pending)
    );
}

#[tokio::test]
async fn lost_qualification_reply_recovers_through_status_without_redispatch() {
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("lock")
        .insert("release".into(), (release(), 1));
    store.apps.lock().expect("lock").insert(
        (format!("{:?}", app_parent("project")), "app".into()),
        (app("project", "app"), 1),
    );
    let service = GrantProvisioning::new(
        store,
        LostQualification::default(),
        InMemoryAdminRequests::new(),
        AllowAll,
    )
    .with_clock(FixedClock);
    let request = create_request("00000000-0000-4000-8000-000000000014");
    let first = service
        .provision_grant_connection(&context("operator"), request.clone())
        .await
        .expect("uncertain receipt");
    assert_eq!(
        first.receipt.phase.as_known(),
        Some(control_v1::ControlRequestPhase::OutcomeUnknown)
    );
    let second = service
        .provision_grant_connection(&context("operator"), request)
        .await
        .expect("recover receipt");
    assert_eq!(
        second.receipt.phase.as_known(),
        Some(control_v1::ControlRequestPhase::Committed)
    );
    assert_eq!(first.receipt.connection, second.receipt.connection);
    assert_eq!(service.qualification.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let lookup = control_v1::GetControlRequestRequest {
        parent: project_parent("project").into(),
        request_id: first.receipt.request_id.clone(),
        action: control_v1::ControlAction::ProvisionGrantConnection.into(),
    };
    let status = service
        .get_control_request(&context("operator"), lookup.clone())
        .await
        .expect("receipt");
    assert_eq!(status.receipt, second.receipt);
    assert_eq!(
        service.get_control_request(&context("other-operator"), lookup).await,
        Err(AdminError::ResourceNotAvailable)
    );
    assert_eq!(service.qualification.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn requalification_retains_owner_and_advances_generation() {
    let release = release();
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("lock")
        .insert("release".to_owned(), (release.clone(), 1));
    store.apps.lock().expect("lock").insert(
        (format!("{:?}", app_parent("project")), "app".to_owned()),
        (app("project", "app"), 1),
    );
    let provisioning = provisioning(store, FakeQualification);
    let created = provisioning
        .provision_grant_connection(
            &context("operator"),
            create_request("00000000-0000-4000-8000-000000000002"),
        )
        .await
        .expect("create");
    let connection = created
        .receipt
        .as_option()
        .and_then(|receipt| receipt.connection.as_option())
        .cloned()
        .expect("connection");
    let request = control_v1::ProvisionGrantConnectionRequest {
        mutation: mutation("00000000-0000-4000-8000-000000000003", Some(2)).into(),
        target: Some(control_v1::provision_grant_connection_request::Target::Requalify(
            Box::new(control_v1::RequalifyGrantConnection {
                connection: connection.into(),
                expected_authorization_generation: 1,
            }),
        )),
    };
    let response = provisioning
        .provision_grant_connection(&context("operator"), request)
        .await
        .expect("requalify");
    assert_eq!(
        response.receipt.as_option().map(|receipt| receipt.phase.to_i32()),
        Some(control_v1::ControlRequestPhase::Committed as i32)
    );
    let connection_id = response
        .receipt
        .as_option()
        .and_then(|receipt| receipt.connection.as_option())
        .and_then(|connection| connection.connection_id.as_option())
        .map(|id| id.value.clone())
        .expect("connection id");
    let (connection, _) = provisioning
        .store
        .load_connection(&project_parent("project"), &connection_id)
        .await
        .expect("load")
        .expect("connection");
    assert_eq!(
        connection
            .authorization
            .as_option()
            .map(|authorization| authorization.authorization_generation),
        Some(2)
    );
}

#[tokio::test]
async fn a_member_cannot_provision_another_members_personal_connection() {
    let release = release();
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("lock")
        .insert("release".to_owned(), (release.clone(), 1));
    store.apps.lock().expect("lock").insert(
        (format!("{:?}", app_parent("project")), "app".to_owned()),
        (app("project", "app"), 1),
    );
    let (_server, admission) = crate::operator_admission::project_members(&["alice", "bob"]).await;
    admission
        .authorize(
            &context("bob"),
            AdminAction::ProvisionGrant,
            &AdminParent::App(app_parent("project")),
        )
        .expect("the member has project access");
    let provisioning = GrantProvisioning::new(store, FakeQualification, InMemoryAdminRequests::new(), admission)
        .with_clock(FixedClock);
    let mut request = create_request("00000000-0000-4000-8000-000000000004");
    let Some(control_v1::provision_grant_connection_request::Target::Create(create)) = request.target.as_mut() else {
        panic!("create target");
    };
    create.owner = types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "alice".to_owned(),
            }
            .into(),
        }))),
    }
    .into();
    create.method = Some(control_v1::new_grant_connection::Method::FederatedUserExchange(
        Box::default(),
    ));
    let error = provisioning
        .provision_grant_connection(&context("bob"), request)
        .await
        .expect_err("person mismatch");
    assert_eq!(error, AdminError::PermissionDenied);
    assert!(provisioning.store.connections.lock().unwrap().is_empty());
    assert!(provisioning.store.provisioning.lock().unwrap().is_empty());
}

#[test]
fn missing_authorization_is_rejected_on_activation_and_invalid_on_replay() {
    let reserve = ReserveConnection(connections_v1::ReserveConnection {
        connection_id: types::ConnectionId {
            value: "connection".into(),
        }
        .into(),
        owner: types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                project_id: project_parent("project").project_id,
            }))),
        }
        .into(),
        connector_release_ref: release_ref(&release()).into(),
        resource_parent: project_parent("project").into(),
        ..Default::default()
    });
    let (pending, _) = evaluate_decision(ConnectionState::default(), &reserve).expect("reserved");
    let configuration = committed_configuration(connections_v1::ConnectionConfiguration {
        authentication: connections_v1::Authentication {
            method: Some(connections_v1::authentication::Method::ClientCredentials(Box::default())),
        }
        .into(),
        ..Default::default()
    })
    .expect("configuration");
    let command = UpdateConnection::Activate(connections_v1::ActivateConnection {
        configuration: configuration.clone().into(),
        ..Default::default()
    });
    assert!(matches!(
        evaluate_decision(pending.clone(), &command),
        Err(DecisionError::Rejected(ConnectionDecideError::MissingAuthorization))
    ));
    let event = ConnectionEvent(connections_v1::ConnectionEvent {
        event: Some(connections_v1::connection_event::Event::Activated(Box::new(
            connections_v1::ConnectionActivated {
                configuration: configuration.into(),
                ..Default::default()
            },
        ))),
    });
    assert!(matches!(pending.evolve(&event), Err(ConnectionEvolveError::Invalid(_))));
}
