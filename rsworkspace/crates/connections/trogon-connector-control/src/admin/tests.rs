use admin_v1::change_connector_release_standing_request::Change;

use super::*;
use crate::admin_requests::InMemoryAdminMutations;
use crate::provider_apps::ProviderAppState;
use buffa_types::google::protobuf::Timestamp;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use trogon_decider::{Decider as _, Evolve as _};

struct FixedClock;

impl Clock for FixedClock {
    fn now_seconds(&self) -> i64 {
        1_000
    }
}

#[derive(Default)]
struct MemoryStore {
    releases: Mutex<HashMap<String, (ConnectorRelease, u64)>>,
    apps: Mutex<HashMap<(String, String), (ProviderApp, u64)>>,
    release_commands: Mutex<HashMap<(String, String, String), u64>>,
    app_commands: Mutex<HashMap<(String, String, String), u64>>,
    command_count: AtomicUsize,
}

#[derive(Clone)]
struct BarrierMutations {
    inner: InMemoryAdminMutations,
    barrier: std::sync::Arc<tokio::sync::Barrier>,
}

#[derive(Clone)]
struct FailCompletionMutations {
    inner: InMemoryAdminMutations,
    fail: std::sync::Arc<AtomicBool>,
}

impl AdminMutationStore for FailCompletionMutations {
    type Error = std::convert::Infallible;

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
        if claim.phase == AdminMutationPhase::Committed && self.fail.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.inner.compare_and_swap(key, expected_revision, claim).await
    }
}

impl AdminMutationStore for BarrierMutations {
    type Error = std::convert::Infallible;

    async fn create(
        &self,
        key: &AdminMutationKey,
        claim: &AdminMutationClaim,
    ) -> Result<AdminMutationCreate, Self::Error> {
        self.barrier.wait().await;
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
        self.inner.compare_and_swap(key, expected_revision, claim).await
    }
}

fn release_state(command: &PublishRelease) -> ConnectorRelease {
    let state = crate::catalog::ReleaseState::default();
    let event = match PublishRelease::decide(trogon_decider::Active::try_new(&state).expect("active state"), command)
        .expect("decide")
    {
        trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
        _ => panic!("unexpected act"),
    };
    let state = state.evolve(&event).expect("evolve");
    state.present().cloned().expect("present")
}

fn app_state(command: &ReserveApp) -> ProviderApp {
    let state = ProviderAppState::default();
    let event = match ReserveApp::decide(trogon_decider::Active::try_new(&state).expect("active state"), command)
        .expect("decide")
    {
        trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
        _ => panic!("unexpected act"),
    };
    let state = state.evolve(&event).expect("evolve");
    state.present().cloned().expect("present")
}

impl AdminStore for MemoryStore {
    type Error = std::convert::Infallible;

    async fn publish_release(&self, command_id: CommandId, command: PublishRelease) -> Result<u64, Self::Error> {
        self.command_count.fetch_add(1, Ordering::SeqCst);
        let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
        let id = command
            .0
            .release_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let release = release_state(&command);
        self.releases.lock().expect("lock").insert(id.clone(), (release, 1));
        self.release_commands
            .lock()
            .expect("lock")
            .insert((format!("{parent:?}"), id, command_id.to_string()), 1);
        Ok(1)
    }

    async fn deprecate_release(
        &self,
        command_id: CommandId,
        command: DeprecateRelease,
        _expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.command_count.fetch_add(1, Ordering::SeqCst);
        let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
        let id = command
            .0
            .release_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut releases = self.releases.lock().expect("lock");
        let (release, revision) = releases.get_mut(&id).expect("release");
        release.standing = catalog_v1::ConnectorReleaseStanding::Deprecated.into();
        release.deprecation = command.0.notice;
        *revision += 1;
        self.release_commands
            .lock()
            .expect("lock")
            .insert((format!("{parent:?}"), id, command_id.to_string()), *revision);
        Ok(*revision)
    }

    async fn block_release(
        &self,
        command_id: CommandId,
        command: BlockRelease,
        _expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.command_count.fetch_add(1, Ordering::SeqCst);
        let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
        let id = command
            .0
            .release_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut releases = self.releases.lock().expect("lock");
        let (release, revision) = releases.get_mut(&id).expect("release");
        release.standing = catalog_v1::ConnectorReleaseStanding::Blocked.into();
        release.block_reason = Some(command.0.reason);
        *revision += 1;
        self.release_commands
            .lock()
            .expect("lock")
            .insert((format!("{parent:?}"), id, command_id.to_string()), *revision);
        Ok(*revision)
    }

    async fn recover_release_command(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        Ok(self
            .release_commands
            .lock()
            .expect("lock")
            .get(&(format!("{parent:?}"), release_id.to_owned(), command_id.to_string()))
            .copied())
    }

    async fn load_release(
        &self,
        _parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        Ok(self.releases.lock().expect("lock").get(release_id).cloned())
    }

    async fn list_releases(
        &self,
        parent: &types::ConnectorReleaseParent,
        _page_size: u32,
        _page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ConnectorReleaseResource>, Option<String>), Self::Error> {
        let connector_id = parent
            .connector_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let mut releases: Vec<_> = self
            .releases
            .lock()
            .expect("lock")
            .values()
            .filter(|(release, _)| {
                release
                    .resource_parent
                    .as_option()
                    .and_then(|parent| parent.connector_id.as_option())
                    .map(|id| id.value.as_str())
                    == Some(connector_id)
            })
            .map(|(release, revision)| release_resource(release, *revision))
            .collect();
        releases.sort_by(|a, b| {
            let a = a
                .resource
                .as_option()
                .and_then(|r| r.release_id.as_option())
                .map(|id| id.value.as_str())
                .unwrap_or_default();
            let b = b
                .resource
                .as_option()
                .and_then(|r| r.release_id.as_option())
                .map(|id| id.value.as_str())
                .unwrap_or_default();
            a.cmp(b)
        });
        Ok((releases, None))
    }

    async fn reserve_app(&self, command_id: CommandId, command: ReserveApp) -> Result<u64, Self::Error> {
        self.command_count.fetch_add(1, Ordering::SeqCst);
        let app = app_state(&command);
        let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
        let id = command
            .0
            .provider_app_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        self.apps
            .lock()
            .expect("lock")
            .insert((format!("{parent:?}"), id), (app, 1));
        self.app_commands.lock().expect("lock").insert(
            (
                format!("{parent:?}"),
                command
                    .0
                    .provider_app_id
                    .as_option()
                    .map(|id| id.value.clone())
                    .unwrap_or_default(),
                command_id.to_string(),
            ),
            1,
        );
        Ok(1)
    }

    async fn update_app(
        &self,
        command_id: CommandId,
        command: UpdateApp,
        _expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.command_count.fetch_add(1, Ordering::SeqCst);
        let (parent, id) = match &command {
            UpdateApp::Activate(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::FailRegistration(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::RecordDiscovery(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::Disable(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::Enable(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::Degrade(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::Recover(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::RotateCredential(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::Revoke(command) => (&command.resource_parent, &command.provider_app_id),
            UpdateApp::RecordCleanup(command) => (&command.resource_parent, &command.provider_app_id),
        };
        let parent = parent.as_option().cloned().unwrap_or_default();
        let id = id.as_option().map(|id| id.value.clone()).unwrap_or_default();
        let key = (format!("{parent:?}"), id);
        let mut apps = self.apps.lock().expect("lock");
        let (app, revision) = apps.get_mut(&key).expect("app");
        let state = ProviderAppState(trogonai_proto::connections::provider_apps::state::v1alpha1::State {
            state: Some(
                trogonai_proto::connections::provider_apps::state::v1alpha1::state::State::Present(Box::new(
                    app.clone(),
                )),
            ),
        });
        let event = match UpdateApp::decide(trogon_decider::Active::try_new(&state).expect("active state"), &command)
            .expect("decide")
        {
            trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
            _ => panic!("unexpected act"),
        };
        let state = state.evolve(&event).expect("evolve");
        *app = state.present().cloned().expect("present");
        *revision += 1;
        let parent_key = format!("{parent:?}");
        let app_id = app
            .provider_app_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        self.app_commands
            .lock()
            .expect("lock")
            .insert((parent_key, app_id, command_id.to_string()), *revision);
        Ok(*revision)
    }

    async fn recover_app_command(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        Ok(self
            .app_commands
            .lock()
            .expect("lock")
            .get(&(format!("{parent:?}"), app_id.to_owned(), command_id.to_string()))
            .copied())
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
        let mut apps: Vec<_> = self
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
        apps.sort_by(|a, b| {
            let a = a
                .resource
                .as_option()
                .and_then(|r| r.provider_app_id.as_option())
                .map(|id| id.value.as_str())
                .unwrap_or_default();
            let b = b
                .resource
                .as_option()
                .and_then(|r| r.provider_app_id.as_option())
                .map(|id| id.value.as_str())
                .unwrap_or_default();
            a.cmp(b)
        });
        Ok((apps, None))
    }
}

fn context() -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Platform,
        principal: "operator".to_owned(),
    }
}

fn mutation(request_id: &str) -> control_v1::ControlMutation {
    control_v1::ControlMutation {
        request_id: control_v1::ControlRequestId {
            value: request_id.to_owned(),
        }
        .into(),
        issued_at: Timestamp {
            seconds: 1_000,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        expected_revision: None,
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
        egress_hosts: vec![trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost {
            host: "api.example.invalid".to_owned(),
            port: 443,
        }],
        ..Default::default()
    }
}

fn publish_request(request_id: &str) -> admin_v1::PublishConnectorReleaseRequest {
    let definition = definition();
    let bytes = definition.encode_to_vec();
    let parent = types::ConnectorReleaseParent {
        connector_id: types::ConnectorId {
            value: "linear".to_owned(),
        }
        .into(),
    };
    admin_v1::PublishConnectorReleaseRequest {
        publication: resources_v1::CreateConnectorReleaseRequest {
            parent: parent.clone().into(),
            command: catalog_v1::PublishConnectorRelease {
                release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
                definition: definition.into(),
                definition_digest: types::Digest {
                    algorithm: "sha256".to_owned(),
                    value: Sha256::digest(&bytes).to_vec(),
                }
                .into(),
                definition_bytes: bytes,
                resource_parent: parent.into(),
            }
            .into(),
        }
        .into(),
        mutation: mutation(request_id).into(),
    }
}

fn admin() -> ProviderAdministration<MemoryStore, AllowAll, InMemoryAdminMutations> {
    ProviderAdministration::new(
        MemoryStore::default(),
        AllowAll,
        InMemoryAdminMutations::new(),
        PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
    )
    .with_clock(FixedClock)
}

#[tokio::test]
async fn deprecate_and_block_share_the_standing_rpc_mutation_identity() {
    let admin = admin();
    let context = context();
    let published = admin
        .publish_connector_release(&context, publish_request("00000000-0000-4000-8000-000000000001"))
        .await
        .expect("published");
    let published = published.committed.as_option().expect("commit");
    let mut mutation = mutation("00000000-0000-4000-8000-000000000002");
    mutation.expected_revision = Some(published.stream_revision);
    let request = admin_v1::ChangeConnectorReleaseStandingRequest {
        resource: published.resource.clone(),
        mutation: mutation.into(),
        change: Some(Change::Deprecate(Box::new(catalog_v1::DeprecationNotice {
            reason: catalog_v1::ConnectorReleaseDeprecationReason::ProviderApiSunset.into(),
            ..Default::default()
        }))),
    };
    let response = admin
        .change_connector_release_standing(&context, request.clone())
        .await
        .expect("deprecate");
    assert_eq!(
        admin
            .change_connector_release_standing(&context, request.clone())
            .await
            .expect("replay"),
        response
    );
    let changed = admin_v1::ChangeConnectorReleaseStandingRequest {
        change: Some(Change::Block(catalog_v1::ConnectorReleaseBlockReason::Defect.into())),
        ..request
    };
    assert_eq!(
        admin.change_connector_release_standing(&context, changed).await,
        Err(AdminError::IdempotencyConflict)
    );
    assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn publishes_reads_and_lists_releases() {
    let admin = admin();
    let response = admin
        .publish_connector_release(&context(), publish_request("00000000-0000-4000-8000-000000000001"))
        .await
        .expect("publish");
    assert_eq!(response.committed.as_option().map(|c| c.stream_revision), Some(1));

    let resource = resources_v1::ConnectorReleaseResourceName {
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
        }
        .into(),
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
    };
    let fetched = admin
        .get_connector_release(
            &context(),
            resources_v1::GetConnectorReleaseRequest {
                resource: resource.into(),
            },
        )
        .await
        .expect("get");
    assert_eq!(
        fetched
            .resource
            .as_option()
            .and_then(|r| r.state.as_option())
            .map(|state| state.standing.to_i32()),
        Some(catalog_v1::ConnectorReleaseStanding::Published as i32)
    );

    let listed = admin
        .list_connector_releases(
            &context(),
            resources_v1::ListConnectorReleasesRequest {
                parent: types::ConnectorReleaseParent {
                    connector_id: types::ConnectorId {
                        value: "linear".to_owned(),
                    }
                    .into(),
                }
                .into(),
                page: Default::default(),
            },
        )
        .await
        .expect("list");
    assert_eq!(listed.resources.len(), 1);
}

#[tokio::test]
async fn duplicate_publish_recovers_the_same_response() {
    let admin = admin();
    let request = publish_request("00000000-0000-4000-8000-000000000002");
    let first = admin
        .publish_connector_release(&context(), request.clone())
        .await
        .expect("first");
    let second = admin
        .publish_connector_release(&context(), request)
        .await
        .expect("second");
    assert_eq!(first, second);
}

#[tokio::test]
async fn changed_intent_under_the_same_request_id_conflicts() {
    let admin = admin();
    let request = publish_request("00000000-0000-4000-8000-000000000003");
    admin
        .publish_connector_release(&context(), request.clone())
        .await
        .expect("first");
    let mut changed = request;
    changed
        .publication
        .as_option_mut()
        .expect("publication")
        .command
        .as_option_mut()
        .expect("command")
        .definition_bytes = b"changed".to_vec();
    let error = admin
        .publish_connector_release(&context(), changed)
        .await
        .expect_err("conflict");
    assert_eq!(error, AdminError::IdempotencyConflict);
}

#[tokio::test]
async fn concurrent_distinct_intents_execute_one_command() {
    let requests = BarrierMutations {
        inner: InMemoryAdminMutations::new(),
        barrier: std::sync::Arc::new(tokio::sync::Barrier::new(2)),
    };
    let admin = ProviderAdministration::new(
        MemoryStore::default(),
        AllowAll,
        requests,
        PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
    )
    .with_clock(FixedClock);
    let first = publish_request("00000000-0000-4000-8000-000000000004");
    let mut second = publish_request("00000000-0000-4000-8000-000000000004");
    second
        .publication
        .as_option_mut()
        .expect("publication")
        .command
        .as_option_mut()
        .expect("command")
        .release_id = types::ConnectorReleaseId { value: "v2".to_owned() }.into();

    let context = context();
    let (first, second) = tokio::join!(
        admin.publish_connector_release(&context, first),
        admin.publish_connector_release(&context, second)
    );

    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    assert_eq!(
        usize::from(first == Err(AdminError::IdempotencyConflict))
            + usize::from(second == Err(AdminError::IdempotencyConflict)),
        1
    );
    assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn lost_receipt_recovers_the_persisted_command_without_redispatch() {
    let requests = FailCompletionMutations {
        inner: InMemoryAdminMutations::new(),
        fail: std::sync::Arc::new(AtomicBool::new(true)),
    };
    let admin = ProviderAdministration::new(
        MemoryStore::default(),
        AllowAll,
        requests.clone(),
        PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
    )
    .with_clock(FixedClock);
    let request = publish_request("00000000-0000-4000-8000-000000000005");

    let error = admin
        .publish_connector_release(&context(), request.clone())
        .await
        .expect_err("lost receipt");
    assert!(matches!(error, AdminError::Unavailable(_)));
    assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 1);

    requests.fail.store(false, Ordering::SeqCst);
    let recovered = admin
        .publish_connector_release(&context(), request)
        .await
        .expect("recover persisted command");
    assert_eq!(recovered.committed.as_option().map(|c| c.stream_revision), Some(1));
    assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stale_claim_without_a_persisted_command_is_uncertain_and_not_redispatched() {
    let request = publish_request("00000000-0000-4000-8000-000000000006");
    let context = context();
    let publication = request.publication.as_option().expect("publication");
    let parent = publication.parent.as_option().expect("parent");
    let command = publication.command.as_option().expect("command");
    let parent_key = release_parent_key(parent);
    let target = AdminMutationTarget {
        kind: AdminMutationTargetKind::Release,
        parent: parent_key.clone(),
        resource_id: command
            .release_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default(),
    };
    let key = AdminMutationKey {
        owner: namespace_key(&context),
        principal: context.principal.clone(),
        method: "PublishRelease".to_owned(),
        parent: parent_key.clone(),
        request_id: "00000000-0000-4000-8000-000000000006".to_owned(),
    };
    let requests = InMemoryAdminMutations::new();
    requests
        .create(
            &key,
            &AdminMutationClaim {
                method: format!("{:?}", AdminAction::PublishRelease),
                parent: parent_key,
                target,
                intent_digest: intent_digest(&request).expect("digest"),
                command_id: scoped_command_id(&key, CommandId::from_str(&key.request_id).expect("request command ID"))
                    .to_string(),
                phase: AdminMutationPhase::Claimed,
                response: None,
            },
        )
        .await
        .expect("seed claim");
    let admin = ProviderAdministration::new(
        MemoryStore::default(),
        AllowAll,
        requests.clone(),
        PageCursorKey::new(zeroize::Zeroizing::new([0; 32])),
    )
    .with_clock(FixedClock);

    let error = admin
        .publish_connector_release(&context, request)
        .await
        .expect_err("uncertain");
    assert_eq!(error, AdminError::OutcomeUnknown);
    assert_eq!(admin.store.command_count.load(Ordering::SeqCst), 0);
    let record = requests.load(&key).await.expect("load").expect("claim");
    assert_eq!(record.claim.phase, AdminMutationPhase::OutcomeUnknown);
}
