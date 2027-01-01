use super::*;
use crate::admin::AdminNamespace;
use crate::admin_requests::InMemoryAdminMutations;
use crate::authorization_attempts::AuthorizationAttemptState;
use std::sync::{Arc, Mutex};
use trogon_decider::Evolve as _;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::connections::state::v1alpha1 as state_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

const NOW: i64 = 1_000_000;

struct FixedClock;

impl Clock for FixedClock {
    fn now_seconds(&self) -> i64 {
        NOW
    }
}

#[derive(Debug, thiserror::Error)]
enum FakeError {
    #[error("conflict")]
    Conflict,
    #[error("boom")]
    Boom,
}

#[derive(Default)]
struct FakeState {
    connection: Option<(Connection, u64)>,
    updates: Vec<(UpdateConnection, u64)>,
    commands: Vec<(CommandId, u64)>,
    attempt: Option<(AuthorizationAttemptState, u64)>,
    fail_update: bool,
    conflict_update: bool,
}

#[derive(Clone, Default)]
struct FakeStore {
    state: Arc<Mutex<FakeState>>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FakeStore {
    fn with_connection(connection: Connection, revision: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState {
                connection: Some((connection, revision)),
                ..Default::default()
            })),
            events: Arc::default(),
        }
    }

    fn updates(&self) -> Vec<(UpdateConnection, u64)> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .updates
            .clone()
    }
}

impl ConnectionControlStore for FakeStore {
    type Error = FakeError;

    async fn load_connection(
        &self,
        _parent: &types::ProjectResourceParent,
        _connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("load");
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .connection
            .clone())
    }

    async fn update_connection(&self, command: UpdateConnection, expected_revision: u64) -> Result<u64, Self::Error> {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.fail_update {
            return Err(FakeError::Boom);
        }
        if state.conflict_update {
            if let Some((_, revision)) = state.connection.as_mut() {
                *revision += 1;
            }
            return Err(FakeError::Conflict);
        }
        let Some((connection, revision)) = state.connection.as_mut() else {
            return Err(FakeError::Conflict);
        };
        if *revision != expected_revision {
            return Err(FakeError::Conflict);
        }
        match command.action() {
            crate::connections::ConnectionAction::Revoke(revoke) => {
                if connection.lifecycle.to_i32() == connections_v1::ConnectionLifecycle::Revoked as i32 {
                    return Err(FakeError::Conflict);
                }
                connection.lifecycle = connections_v1::ConnectionLifecycle::Revoked.into();
                connection.revocation = state_v1::Revocation {
                    trigger: revoke.trigger,
                    provider_revoke_outcomes: Vec::new(),
                }
                .into();
            }
            crate::connections::ConnectionAction::Abort(abort) => {
                if connection.lifecycle.to_i32() != connections_v1::ConnectionLifecycle::Pending as i32 {
                    return Err(FakeError::Conflict);
                }
                connection.lifecycle = connections_v1::ConnectionLifecycle::Aborted.into();
                connection.abort_reason = Some(abort.reason);
            }
            _ => return Err(FakeError::Boom),
        }
        *revision += 1;
        let revision = *revision;
        state.updates.push((command, expected_revision));
        Ok(revision)
    }
}

#[async_trait::async_trait]
impl ConnectionCommandRecovery for FakeStore {
    async fn update_connection_with_command_id(
        &self,
        command_id: CommandId,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> Result<u64, ConnectionControlError> {
        let revision = self
            .update_connection(command, expected_revision)
            .await
            .map_err(|error| ConnectionControlError::Unavailable(error.to_string()))?;
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .commands
            .push((command_id, revision));
        Ok(revision)
    }

    async fn recover_connection_command(
        &self,
        _parent: &types::ProjectResourceParent,
        _connection_id: &str,
        command_id: CommandId,
        _command: &UpdateConnection,
        _expected_revision: u64,
    ) -> Result<Option<u64>, ConnectionControlError> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .commands
            .iter()
            .find(|(candidate, _)| *candidate == command_id)
            .map(|(_, revision)| *revision))
    }
}

#[async_trait::async_trait]
impl AuthorizationStatusStore for FakeStore {
    async fn load_authorization_attempt(
        &self,
        _parent: &types::ProjectResourceParent,
        _attempt_id: &str,
    ) -> Result<Option<(AuthorizationAttemptState, u64)>, ConnectionControlError> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("load_attempt");
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .attempt
            .clone())
    }
}

#[async_trait::async_trait]
impl ConnectionStatusListing for FakeStore {
    async fn list_connections(
        &self,
        _parent: &types::ProjectResourceParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<(Connection, u64)>, Option<String>), ConnectionControlError> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("list");
        let state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let start = page_token
            .and_then(|token| token.parse::<usize>().ok())
            .unwrap_or_default();
        let mut all = state.connection.clone().into_iter().collect::<Vec<_>>();
        all.sort_by(|left, right| left.0.id.value.cmp(&right.0.id.value));
        let end = (start + page_size as usize).min(all.len());
        let next = (end < all.len()).then(|| end.to_string());
        Ok((all[start.min(all.len())..end].to_vec(), next))
    }
}

#[derive(Clone)]
struct RecordingAuthorizer {
    events: Arc<Mutex<Vec<&'static str>>>,
    project_allowed: bool,
    owner_allowed: bool,
}

impl RecordingAuthorizer {
    fn new(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            events,
            project_allowed: true,
            owner_allowed: true,
        }
    }
}

impl ConnectionAuthorizer for RecordingAuthorizer {
    fn authorize_project(
        &self,
        _context: &AdminContext,
        _action: ConnectionAction,
        _parent: &types::ProjectResourceParent,
    ) -> Result<(), ConnectionControlError> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("project");
        if self.project_allowed {
            Ok(())
        } else {
            Err(ConnectionControlError::PermissionDenied)
        }
    }

    fn authorize_owner(
        &self,
        _context: &AdminContext,
        _action: ConnectionAction,
        _authority: &ConnectionAuthority,
    ) -> Result<(), ConnectionControlError> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push("owner");
        if self.owner_allowed {
            Ok(())
        } else {
            Err(ConnectionControlError::PermissionDenied)
        }
    }
}

fn context() -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant("tenant".to_owned()),
        principal: "principal".to_owned(),
    }
}

fn project_parent(project: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    }
}

fn project_owner(project: &str) -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: ProjectId {
                value: project.to_owned(),
            }
            .into(),
        }))),
    }
}

fn person_owner(principal: &str) -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: principal.to_owned(),
            }
            .into(),
        }))),
    }
}

fn release_ref() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![7; 32],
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

fn connection(lifecycle: connections_v1::ConnectionLifecycle) -> Connection {
    let established = !matches!(
        lifecycle,
        connections_v1::ConnectionLifecycle::Pending | connections_v1::ConnectionLifecycle::Aborted
    );
    Connection {
        id: types::ConnectionId {
            value: "conn".to_owned(),
        }
        .into(),
        owner: project_owner("project").into(),
        lifecycle: lifecycle.into(),
        connector_release_ref: release_ref().into(),
        authorization: if established {
            connections_v1::AuthorizationRecord {
                authorization_generation: 3,
                ..Default::default()
            }
            .into()
        } else {
            Default::default()
        },
        health: vec![
            connections_v1::HealthObservation {
                reason: types::ConnectionHealthReason::ScopesReduced.into(),
                ..Default::default()
            },
            connections_v1::HealthObservation {
                reason: types::ConnectionHealthReason::RepeatedTransientFailure.into(),
                ..Default::default()
            },
        ],
        cleanup_obligations: vec![
            state_v1::CleanupObligationState {
                obligation: connections_v1::CleanupObligation {
                    kind: types::CleanupObligationKind::MaterialUndestroyed.into(),
                    ..Default::default()
                }
                .into(),
                open: true,
            },
            state_v1::CleanupObligationState {
                obligation: connections_v1::CleanupObligation {
                    kind: types::CleanupObligationKind::ProfileUnpurged.into(),
                    ..Default::default()
                }
                .into(),
                open: false,
            },
        ],
        resource_parent: project_parent("project").into(),
        ..Default::default()
    }
}

fn resource(project: &str, connection_id: &str) -> types::ConnectionResourceName {
    types::ConnectionResourceName {
        resource_parent: project_parent(project).into(),
        connection_id: types::ConnectionId {
            value: connection_id.to_owned(),
        }
        .into(),
    }
}

fn disconnect_request(request_id: &str, revision: u64) -> control_v1::DisconnectRequest {
    let request_id = if request_id == "request" {
        "0b6f8f6e-6f0e-4f0e-8f6e-6f0e4f0e8f6e"
    } else {
        request_id
    };
    control_v1::DisconnectRequest {
        resource: resource("project", "conn").into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: NOW - 10,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision: Some(revision),
        }
        .into(),
    }
}

fn control(
    store: FakeStore,
    authorizer: RecordingAuthorizer,
) -> ConnectionControl<FakeStore, RecordingAuthorizer, InMemoryAdminMutations> {
    ConnectionControl::new(store, authorizer, InMemoryAdminMutations::new()).with_clock(FixedClock)
}

fn control_with_cursor(
    store: FakeStore,
    authorizer: RecordingAuthorizer,
) -> ConnectionControl<FakeStore, RecordingAuthorizer, InMemoryAdminMutations> {
    control(store, authorizer).with_page_cursor_key(PageCursorKey::new(zeroize::Zeroizing::new([0; 32])))
}

fn authorization_attempt() -> AuthorizationAttemptState {
    let begun = attempts_v1::AuthorizationBegun {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        target: attempts_v1::AuthorizationTarget {
            connection_id: types::ConnectionId {
                value: "conn".to_owned(),
            }
            .into(),
            owner: project_owner("project").into(),
            connector_release: release_ref().into(),
            provider_app: types::ProviderAppRef {
                provider_app_id: types::ProviderAppId {
                    value: "app".to_owned(),
                }
                .into(),
                resource_parent: types::ProviderAppParent {
                    scope: Some(types::provider_app_parent::Scope::Project(Box::new(project_parent(
                        "project",
                    )))),
                }
                .into(),
            }
            .into(),
            reconnect: None.into(),
            resource_parent: project_parent("project").into(),
            own_grant: None.into(),
        }
        .into(),
        request: attempts_v1::AuthorizationRequest {
            authority: attempts_v1::RequestedAuthority::default().into(),
            redirect_uri: attempts_v1::RedirectUri {
                value: "https://console.example.invalid/callback".to_owned(),
            }
            .into(),
            expected_issuer: types::Issuer {
                value: "https://issuer.example.invalid".to_owned(),
            }
            .into(),
            ..Default::default()
        }
        .into(),
        callback: attempts_v1::CallbackBinding {
            state_nonce_id: attempts_v1::StateNonceId {
                value: "nonce".to_owned(),
            }
            .into(),
            state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 }.into(),
            browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![1; 32] }.into(),
            initiator_binding: attempts_v1::SessionInitiatorBinding {
                key_version: 1,
                digest: vec![2; 32],
            }
            .into(),
        }
        .into(),
        capsule_ref: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef { id: "a".repeat(43) }.into(),
        expires_at: timestamp(NOW + 600).into(),
        resource_parent: project_parent("project").into(),
    };
    AuthorizationAttemptState::default()
        .evolve(&begun.into())
        .expect("valid authorization attempt")
}

fn authorization_status_request() -> control_v1::GetAuthorizationStatusRequest {
    control_v1::GetAuthorizationStatusRequest {
        resource: resources_v1::AuthorizationAttemptResourceName {
            resource_parent: project_parent("project").into(),
            attempt_id: types::AuthorizationAttemptId {
                value: "attempt".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn list_statuses_request(
    lifecycles: Vec<connections_v1::ConnectionLifecycle>,
) -> control_v1::ListConnectionStatusesRequest {
    control_v1::ListConnectionStatusesRequest {
        parent: project_parent("project").into(),
        filter: control_v1::ConnectionStatusFilter {
            lifecycles: lifecycles.into_iter().map(Into::into).collect(),
            connector_id: Default::default(),
        }
        .into(),
        page: Default::default(),
    }
}

fn events(events: &Arc<Mutex<Vec<&'static str>>>) -> Vec<&'static str> {
    events.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

#[tokio::test]
async fn status_folds_lifecycle_health_and_open_cleanup() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 7);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let response = control(store.clone(), authorizer)
        .get_connection_status(
            &context(),
            control_v1::GetConnectionStatusRequest {
                resource: resource("project", "conn").into(),
            },
        )
        .await
        .expect("status");
    let status = response.status.into_option().expect("status payload");
    assert_eq!(
        status.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Active)
    );
    assert_eq!(status.authorization_generation, Some(3));
    assert_eq!(
        status
            .health_reasons
            .iter()
            .filter_map(|reason| reason.as_known())
            .collect::<Vec<_>>(),
        vec![
            types::ConnectionHealthReason::ScopesReduced,
            types::ConnectionHealthReason::RepeatedTransientFailure,
        ]
    );
    assert_eq!(
        status
            .cleanup_obligations
            .iter()
            .filter_map(|kind| kind.as_known())
            .collect::<Vec<_>>(),
        vec![types::CleanupObligationKind::MaterialUndestroyed]
    );
    assert_eq!(status.stream_revision, 7);
    assert_eq!(status.observed_at.as_option().map(|time| time.seconds), Some(NOW));
    assert_eq!(
        status.connector_id.as_option().map(|id| id.value.as_str()),
        Some("linear")
    );
    assert_eq!(status.resource.as_option(), Some(&resource("project", "conn")));
    assert_eq!(events(&store.events), vec!["project", "load", "owner"]);
}

#[tokio::test]
async fn status_denies_the_parent_before_reading_the_stream() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 7);
    let mut authorizer = RecordingAuthorizer::new(store.events.clone());
    authorizer.project_allowed = false;
    let result = control(store.clone(), authorizer)
        .get_connection_status(
            &context(),
            control_v1::GetConnectionStatusRequest {
                resource: resource("project", "conn").into(),
            },
        )
        .await;
    assert_eq!(result, Err(ConnectionControlError::PermissionDenied));
    assert_eq!(events(&store.events), vec!["project"]);
}

#[tokio::test]
async fn status_rejects_an_identity_mismatch_after_the_load() {
    let mut stored = connection(connections_v1::ConnectionLifecycle::Active);
    stored.id = types::ConnectionId {
        value: "other".to_owned(),
    }
    .into();
    let store = FakeStore::with_connection(stored, 7);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let result = control(store.clone(), authorizer)
        .get_connection_status(
            &context(),
            control_v1::GetConnectionStatusRequest {
                resource: resource("project", "conn").into(),
            },
        )
        .await;
    assert_eq!(result, Err(ConnectionControlError::ResourceNotAvailable));
    assert_eq!(events(&store.events), vec!["project", "load"]);
}

#[tokio::test]
async fn status_rejects_a_person_owner_without_an_oauth_reservation() {
    let mut stored = connection(connections_v1::ConnectionLifecycle::Active);
    stored.owner = person_owner("person").into();
    let store = FakeStore::with_connection(stored, 7);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let result = control(store.clone(), authorizer)
        .get_connection_status(
            &context(),
            control_v1::GetConnectionStatusRequest {
                resource: resource("project", "conn").into(),
            },
        )
        .await;
    assert_eq!(result, Err(ConnectionControlError::OwnerKindNotEnabled));
    assert_eq!(events(&store.events), vec!["project", "load"]);
}

fn personal_connection() -> Connection {
    let mut stored = connection(connections_v1::ConnectionLifecycle::Active);
    stored.owner = person_owner("principal").into();
    stored.provider_app_ref = types::ProviderAppRef {
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(project_parent(
                "project",
            )))),
        }
        .into(),
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
    }
    .into();
    stored.configuration = connections_v1::CommittedConfiguration {
        configuration: connections_v1::ConnectionConfiguration {
            connector_release_ref: stored.connector_release_ref.clone(),
            provider_app_ref: stored.provider_app_ref.clone(),
            actor_subject_kind: types::ProviderSubjectKind::User.into(),
            authentication: connections_v1::Authentication {
                method: Some(connections_v1::authentication::Method::OauthAuthorizationGrant(
                    Box::default(),
                )),
            }
            .into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
    .into();
    stored
}

#[tokio::test]
async fn personal_oauth_allows_status_and_disconnect_for_the_owner_only() {
    let stored = personal_connection();
    assert_eq!(
        ConnectionAuthority::from_connection(&stored),
        Err(ConnectionControlError::OwnerKindNotEnabled)
    );
    let store = FakeStore::with_connection(stored, 4);
    let (_server, authorizer) = crate::operator_admission::project_members(&["principal", "different"]).await;
    let service =
        ConnectionControl::new(store.clone(), authorizer, InMemoryAdminMutations::new()).with_clock(FixedClock);
    let status = || control_v1::GetConnectionStatusRequest {
        resource: resource("project", "conn").into(),
    };
    let other = AdminContext {
        principal: "different".to_owned(),
        ..context()
    };
    service
        .authorizer
        .authorize_project(&other, ConnectionAction::Disconnect, &project_parent("project"))
        .expect("the member has project access");
    assert_eq!(
        service.get_connection_status(&other, status()).await,
        Err(ConnectionControlError::PermissionDenied)
    );
    assert_eq!(
        service.disconnect(&other, disconnect_request("request", 4)).await,
        Err(ConnectionControlError::PermissionDenied)
    );
    assert!(store.updates().is_empty());
    let active = service
        .get_connection_status(&context(), status())
        .await
        .expect("owner status");
    assert_eq!(active.status.stream_revision, 4);
    service
        .disconnect(&context(), disconnect_request("request", 4))
        .await
        .expect("owner disconnect");
    assert_eq!(store.updates().len(), 1);
    let after = service
        .get_connection_status(&context(), status())
        .await
        .expect("owner status after disconnect");
    assert_eq!(
        after.status.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Revoked)
    );
}

#[test]
fn personal_oauth_requires_exact_release_app_and_direct_grant() {
    let mut cases = Vec::new();
    let mut other_release = personal_connection();
    other_release
        .connector_release_ref
        .get_or_insert_default()
        .release_id
        .get_or_insert_default()
        .value = "other".to_owned();
    cases.push(other_release);
    let mut other_app = personal_connection();
    other_app
        .provider_app_ref
        .get_or_insert_default()
        .provider_app_id
        .get_or_insert_default()
        .value = "other".to_owned();
    cases.push(other_app);
    let mut other_project = personal_connection();
    other_project
        .provider_app_ref
        .get_or_insert_default()
        .resource_parent
        .get_or_insert_default()
        .scope = Some(types::provider_app_parent::Scope::Project(Box::new(project_parent(
        "other",
    ))));
    other_project
        .configuration
        .get_or_insert_default()
        .configuration
        .get_or_insert_default()
        .provider_app_ref = other_project.provider_app_ref.clone();
    cases.push(other_project);
    let mut other_method = personal_connection();
    other_method
        .configuration
        .get_or_insert_default()
        .configuration
        .get_or_insert_default()
        .authentication
        .get_or_insert_default()
        .method = Some(connections_v1::authentication::Method::McpOauth(Box::default()));
    cases.push(other_method);
    for stored in cases {
        for action in [ConnectionAction::ReadStatus, ConnectionAction::Disconnect] {
            assert_eq!(
                ConnectionAuthority::for_operation(&stored, &context(), action),
                Err(ConnectionControlError::OwnerKindNotEnabled)
            );
        }
    }
}

#[test]
fn personal_reservation_is_read_only_before_grant_commit() {
    let mut stored = personal_connection();
    stored.configuration = Default::default();
    stored.authorization = Default::default();
    for lifecycle in [
        connections_v1::ConnectionLifecycle::Pending,
        connections_v1::ConnectionLifecycle::Aborted,
    ] {
        stored.lifecycle = lifecycle.into();
        assert!(ConnectionAuthority::for_operation(&stored, &context(), ConnectionAction::ReadStatus).is_ok());
        assert_eq!(
            ConnectionAuthority::for_operation(&stored, &context(), ConnectionAction::Disconnect),
            Err(ConnectionControlError::OwnerKindNotEnabled)
        );
    }
}

#[tokio::test]
async fn disconnect_revokes_a_live_connection() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 4);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let response = control(store.clone(), authorizer)
        .disconnect(&context(), disconnect_request("request", 4))
        .await
        .expect("disconnect");
    let receipt = response.receipt.into_option().expect("receipt");
    let status = response.status.into_option().expect("status");
    assert_eq!(receipt.action.as_known(), Some(control_v1::ControlAction::Disconnect));
    assert_eq!(
        receipt.phase.as_known(),
        Some(control_v1::ControlRequestPhase::Committed)
    );
    assert_eq!(
        status.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Revoked)
    );
    assert_eq!(status.authorization_generation, Some(3));
    assert_eq!(status.stream_revision, 5);
    let updates = store.updates();
    assert_eq!(updates.len(), 1);
    match updates[0].0.action() {
        crate::connections::ConnectionAction::Revoke(revoke) => {
            assert_eq!(
                revoke.trigger.as_known(),
                Some(connections_v1::RevocationTrigger::Disconnect)
            );
            assert_eq!(
                revoke.connection_id.as_option(),
                Some(&types::ConnectionId {
                    value: "conn".to_owned()
                })
            );
        }
        other => panic!("expected revoke, got {other:?}"),
    }
    assert_eq!(updates[0].1, 4);
    assert_eq!(events(&store.events), vec!["project", "load", "owner", "load"]);
}

#[tokio::test]
async fn disconnect_aborts_a_pending_connection() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Pending), 1);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let response = control(store.clone(), authorizer)
        .disconnect(&context(), disconnect_request("request", 1))
        .await
        .expect("disconnect");
    let status = response.status.into_option().expect("status");
    assert_eq!(
        status.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Aborted)
    );
    assert_eq!(status.authorization_generation, None);
    let updates = store.updates();
    assert_eq!(updates.len(), 1);
    match updates[0].0.action() {
        crate::connections::ConnectionAction::Abort(abort) => assert_eq!(
            abort.reason.as_known(),
            Some(connections_v1::AbortReason::AuthorizationUncompleted)
        ),
        other => panic!("expected abort, got {other:?}"),
    }
}

#[tokio::test]
async fn disconnect_is_a_noop_for_an_already_terminal_connection() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Revoked), 9);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let response = control(store.clone(), authorizer)
        .disconnect(&context(), disconnect_request("request", 9))
        .await
        .expect("disconnect");
    let status = response.status.into_option().expect("status");
    assert_eq!(
        status.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Revoked)
    );
    assert_eq!(status.stream_revision, 9);
    assert!(store.updates().is_empty());
}

#[tokio::test]
async fn disconnect_rejects_a_stale_revision_without_writing() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 4);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let result = control(store.clone(), authorizer)
        .disconnect(&context(), disconnect_request("request", 3))
        .await;
    assert_eq!(result, Err(ConnectionControlError::RevisionConflict));
    assert!(store.updates().is_empty());
}

#[tokio::test]
async fn disconnect_retry_returns_the_stored_receipt_without_a_second_write() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 4);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let control = control(store.clone(), authorizer);
    let first = control
        .disconnect(&context(), disconnect_request("request", 4))
        .await
        .expect("first disconnect");
    let second = control
        .disconnect(&context(), disconnect_request("request", 4))
        .await
        .expect("replayed disconnect");
    assert_eq!(first, second);
    assert_eq!(store.updates().len(), 1);
}

#[tokio::test]
async fn disconnect_rejects_a_different_intent_under_the_same_request_id() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 4);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let control = control(store.clone(), authorizer);
    control
        .disconnect(&context(), disconnect_request("request", 4))
        .await
        .expect("first disconnect");
    let result = control.disconnect(&context(), disconnect_request("request", 5)).await;
    assert_eq!(result, Err(ConnectionControlError::IdempotencyConflict));
    assert_eq!(store.updates().len(), 1);
}

#[tokio::test]
async fn disconnect_rejects_an_expired_unseen_request() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 4);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let mut request = disconnect_request("request", 4);
    request.mutation.as_option_mut().expect("mutation").issued_at = buffa_types::google::protobuf::Timestamp {
        seconds: NOW - 601,
        nanos: 0,
        ..Default::default()
    }
    .into();
    let result = control(store.clone(), authorizer).disconnect(&context(), request).await;
    assert_eq!(result, Err(ConnectionControlError::RequestExpired));
    assert!(store.updates().is_empty());
}

#[tokio::test]
async fn disconnect_maps_a_lost_occ_race_to_revision_conflict() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 4);
    store
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .conflict_update = true;
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let result = control(store.clone(), authorizer)
        .disconnect(&context(), disconnect_request("request", 4))
        .await;
    assert_eq!(result, Err(ConnectionControlError::RevisionConflict));
    assert!(store.updates().is_empty());
}

#[tokio::test]
async fn disconnect_denies_the_owner_before_writing() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Active), 4);
    let mut authorizer = RecordingAuthorizer::new(store.events.clone());
    authorizer.owner_allowed = false;
    let result = control(store.clone(), authorizer)
        .disconnect(&context(), disconnect_request("request", 4))
        .await;
    assert_eq!(result, Err(ConnectionControlError::PermissionDenied));
    assert!(store.updates().is_empty());
}

#[test]
fn disconnect_intent_uses_the_canonical_projection() {
    let intent = disconnect_intent(
        &project_parent("project"),
        &types::ConnectionId {
            value: "conn".to_owned(),
        },
        "0b6f8f6e-6f0e-4f0e-8f6e-6f0e4f0e8f6e",
        &buffa_types::google::protobuf::Timestamp {
            seconds: 1_000,
            nanos: 7,
            ..Default::default()
        },
        12,
    );
    let json = serde_json::to_string(&intent).expect("intent json");
    assert_eq!(
        json,
        r#"{"action":"CONTROL_ACTION_DISCONNECT","additionalScopes":[],"expectedAuthorizationGeneration":null,"expectedRevision":"12","issuedAt":{"nanos":"7","seconds":"1000"},"owner":null,"profile":"connector-control-intent-v1","project":"project","requestId":"0b6f8f6e-6f0e-4f0e-8f6e-6f0e4f0e8f6e","resource":"projects/project/connections/conn","target":null}"#
    );
}

#[test]
fn resource_segments_are_percent_encoded() {
    assert_eq!(encode_segment("a/b c"), "a%2Fb%20c");
    assert_eq!(encode_segment("caf\u{00e9}"), "caf%C3%A9");
}

#[tokio::test]
async fn authorization_status_authorizes_parent_before_the_attempt_read() {
    let store = FakeStore::default();
    store
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .attempt = Some((authorization_attempt(), 1));
    let mut authorizer = RecordingAuthorizer::new(store.events.clone());
    authorizer.project_allowed = false;
    let result = control(store.clone(), authorizer)
        .get_authorization_status(&context(), authorization_status_request())
        .await;
    assert_eq!(result, Err(ConnectionControlError::PermissionDenied));
    assert_eq!(events(&store.events), vec!["project"]);
}

#[tokio::test]
async fn authorization_status_authorizes_the_attempt_owner() {
    let store = FakeStore::default();
    store
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .attempt = Some((authorization_attempt(), 1));
    let mut authorizer = RecordingAuthorizer::new(store.events.clone());
    authorizer.owner_allowed = false;
    let result = control(store.clone(), authorizer)
        .get_authorization_status(&context(), authorization_status_request())
        .await;
    assert_eq!(result, Err(ConnectionControlError::PermissionDenied));
    assert_eq!(events(&store.events), vec!["project", "load_attempt", "owner"]);
}

#[tokio::test]
async fn authorization_status_returns_the_sanitized_phase() {
    let store = FakeStore::default();
    store
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .attempt = Some((authorization_attempt(), 3));
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let response = control(store.clone(), authorizer)
        .get_authorization_status(&context(), authorization_status_request())
        .await
        .expect("authorization status");
    let status = response.status.into_option().expect("status");
    assert_eq!(
        status.phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );
    assert_eq!(status.stream_revision, 3);
    assert_eq!(status.observed_at.as_option().map(|time| time.seconds), Some(NOW));
}

#[tokio::test]
async fn list_statuses_authorizes_the_collection_before_reading_projections() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Pending), 1);
    let mut authorizer = RecordingAuthorizer::new(store.events.clone());
    authorizer.project_allowed = false;
    let result = control_with_cursor(store.clone(), authorizer)
        .list_connection_statuses(&context(), list_statuses_request(Vec::new()))
        .await;
    assert_eq!(result, Err(ConnectionControlError::PermissionDenied));
    assert_eq!(events(&store.events), vec!["project"]);
}

#[tokio::test]
async fn list_statuses_filters_lifecycles_and_returns_authorized_rows() {
    let store = FakeStore::with_connection(connection(connections_v1::ConnectionLifecycle::Pending), 1);
    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let empty = control_with_cursor(store.clone(), authorizer)
        .list_connection_statuses(
            &context(),
            list_statuses_request(vec![connections_v1::ConnectionLifecycle::Active]),
        )
        .await
        .expect("filtered statuses");
    assert!(empty.statuses.is_empty());

    let authorizer = RecordingAuthorizer::new(store.events.clone());
    let matching = control_with_cursor(store.clone(), authorizer)
        .list_connection_statuses(
            &context(),
            list_statuses_request(vec![connections_v1::ConnectionLifecycle::Pending]),
        )
        .await
        .expect("matching statuses");
    assert_eq!(matching.statuses.len(), 1);
    assert_eq!(
        matching.statuses[0].lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Pending)
    );
}
