#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::{str::FromStr as _, sync::Mutex};
use trogonai_connections_proto::catalog::v1alpha1 as catalog;
use trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionCeiling;

use async_nats::jetstream::{self, kv};
use async_trait::async_trait;
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_decider::{DecisionError, WritePrecondition};
use trogon_decider_runtime::CommandId;
use trogon_decider_testing::evaluate_decision;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{self as types, ConnectionUseMode};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::admission::v1alpha1::ResolvedConnectionUse;
use trogonai_connections_proto::grants::v1alpha1 as v1;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::{AgentConfigurationRef, AgentRevisionRef};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;
use crate::connection_grants::{ConnectionGrantReader, ConnectionGrantTerminalReason};

const PREFIX: &str = "connections.grants.events.v1alpha1";
const NOW: i64 = 1_000_000;

#[derive(Clone)]
struct TestClock(Arc<Mutex<Timestamp>>);

impl TestClock {
    fn new(now: Timestamp) -> Self {
        Self(Arc::new(Mutex::new(now)))
    }

    fn set(&self, now: Timestamp) {
        *self.0.lock().unwrap() = now;
    }
}

impl ConnectionGrantClock for TestClock {
    fn now(&self) -> Timestamp {
        self.0.lock().unwrap().clone()
    }
}

#[derive(Clone)]
struct StaticAuthority(AuthoritativeConnectionGrant);

#[async_trait]
impl ConnectionGrantAuthority for StaticAuthority {
    async fn authorize_prepare(
        &self,
        _scope: &ConnectionGrantScope,
        _command: &v1::PrepareConnectionGrant,
    ) -> Result<AuthoritativeConnectionGrant, ConnectionGrantAuthorityError> {
        Ok(self.0.clone())
    }

    async fn authorize_existing(
        &self,
        _scope: &ConnectionGrantScope,
        _request: ConnectionGrantAuthorityRequest,
        _grant: &state_v1::ConnectionGrant,
    ) -> Result<AuthoritativeConnectionGrant, ConnectionGrantAuthorityError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct StaticWorkloadAuthority(WorkloadGrantFacts);

#[async_trait]
impl WorkloadConnectionGrantAuthority for StaticWorkloadAuthority {
    async fn authorize_workload_prepare(
        &self,
        _scope: &ConnectionGrantScope,
        _caller: &WorkloadCaller,
        request: &WorkloadGrantRequest,
    ) -> Result<WorkloadGrantFacts, ConnectionGrantAuthorityError> {
        if request.connection_ref != self.0.connection.connection_ref
            || self.0.proxy_binding.binding_id.as_option() != Some(&request.proxy_binding_id)
        {
            return Err(ConnectionGrantAuthorityError::Denied);
        }
        Ok(self.0.clone())
    }

    async fn authorize_workload_existing(
        &self,
        _scope: &ConnectionGrantScope,
        _caller: &WorkloadCaller,
        _request: ConnectionGrantAuthorityRequest,
        grant: &state_v1::ConnectionGrant,
    ) -> Result<WorkloadGrantFacts, ConnectionGrantAuthorityError> {
        let terms = grant.terms.as_option().ok_or(ConnectionGrantAuthorityError::Denied)?;
        if terms.connection_ref.as_option() != Some(&self.0.connection.connection_ref)
            || terms
                .proxy_binding
                .as_option()
                .and_then(|binding| binding.binding_id.as_option())
                != self.0.proxy_binding.binding_id.as_option()
        {
            return Err(ConnectionGrantAuthorityError::Denied);
        }
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct MismatchedWorkloadAuthority(WorkloadGrantFacts);

#[async_trait]
impl WorkloadConnectionGrantAuthority for MismatchedWorkloadAuthority {
    async fn authorize_workload_prepare(
        &self,
        _scope: &ConnectionGrantScope,
        _caller: &WorkloadCaller,
        _request: &WorkloadGrantRequest,
    ) -> Result<WorkloadGrantFacts, ConnectionGrantAuthorityError> {
        Ok(self.0.clone())
    }

    async fn authorize_workload_existing(
        &self,
        _scope: &ConnectionGrantScope,
        _caller: &WorkloadCaller,
        _request: ConnectionGrantAuthorityRequest,
        _grant: &state_v1::ConnectionGrant,
    ) -> Result<WorkloadGrantFacts, ConnectionGrantAuthorityError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct StaticWorkloadSystemAuthority;

#[async_trait]
impl WorkloadConnectionGrantSystemAuthority for StaticWorkloadSystemAuthority {
    async fn authorize_system_action(
        &self,
        _scope: &ConnectionGrantScope,
        _action: WorkloadSystemAction,
        _grant: &state_v1::ConnectionGrant,
    ) -> Result<(), ConnectionGrantAuthorityError> {
        Ok(())
    }
}

#[derive(Clone)]
struct DenyWorkloadSystemAuthority;

#[async_trait]
impl WorkloadConnectionGrantSystemAuthority for DenyWorkloadSystemAuthority {
    async fn authorize_system_action(
        &self,
        _scope: &ConnectionGrantScope,
        _action: WorkloadSystemAction,
        _grant: &state_v1::ConnectionGrant,
    ) -> Result<(), ConnectionGrantAuthorityError> {
        Err(ConnectionGrantAuthorityError::Denied)
    }
}

fn timestamp(seconds: i64) -> Timestamp {
    Timestamp {
        seconds,
        ..Default::default()
    }
}

fn digest(byte: u8) -> types::Digest {
    types::Digest {
        algorithm: "sha256".to_owned(),
        value: vec![byte; 32],
    }
}

fn workload_provider_account(value: &str) -> types::ProviderAccountRef {
    types::ProviderAccountRef {
        account: Some(types::provider_account_ref::Account::SlackTeamId(value.to_owned())),
    }
}

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "session-project".to_owned(),
        }
        .into(),
    }
}

fn custody_parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "custody-project".to_owned(),
        }
        .into(),
    }
}

fn scope() -> ConnectionGrantScope {
    ConnectionGrantScope::new(ConnectionGrantTenantId::new("tenant-a").unwrap(), parent()).unwrap()
}

fn workload_scope() -> ConnectionGrantScope {
    ConnectionGrantScope::new(ConnectionGrantTenantId::new("tenant-a").unwrap(), custody_parent()).unwrap()
}

fn workload_connection_ref() -> types::ConnectionRef {
    types::ConnectionRef {
        connection_id: MessageField::some(types::ConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration_digest: MessageField::some(digest(3)),
        connector_release_ref: MessageField::some(types::ConnectorReleaseRef {
            release_id: MessageField::some(types::ConnectorReleaseId {
                value: "release-1".to_owned(),
            }),
            definition_digest: MessageField::some(digest(4)),
            resource_parent: MessageField::some(types::ConnectorReleaseParent {
                connector_id: MessageField::some(types::ConnectorId {
                    value: "slack".to_owned(),
                }),
            }),
        }),
        resource_parent: MessageField::some(custody_parent()),
    }
}

fn workload_facts() -> WorkloadGrantFacts {
    WorkloadGrantFacts {
        tenant_id: "tenant-a".to_owned(),
        resource_parent: custody_parent(),
        workload_project: "files-project".to_owned(),
        connection: crate::connection_grants::workload::WorkloadConnectionFacts {
            connection_ref: workload_connection_ref(),
            authorization_generation: 3,
            active: true,
            anonymous: false,
            provider_account: Some(workload_provider_account("T123")),
            granted_scopes: Vec::new(),
        },
        owner: types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                project_id: custody_parent().project_id,
            }))),
        },
        release: crate::connection_grants::workload::WorkloadReleaseFacts {
            connector_release_ref: workload_connection_ref()
                .connector_release_ref
                .as_option()
                .unwrap()
                .clone(),
            connector_id: types::ConnectorId {
                value: "slack".to_owned(),
            },
            api_destination_id: types::ApiDestinationId {
                value: "api".to_owned(),
            },
            transport_profile: types::HttpTransportProfile::FiniteBufferedHttpsV1,
            model: None,
            file_import_rules: vec![types::HttpRequestRule {
                host: MessageField::some(EgressHost {
                    host: "api.linear.app".to_owned(),
                    port: 443,
                }),
                methods: vec![types::HttpMethod::Get.into()],
                path_prefix: "/api/files.info".to_owned(),
            }],
        },
        permit: Some(crate::connection_grants::workload::WorkloadPermitFacts {
            subject: PolicySubject {
                subject: Some(policy_subject::Subject::Workload(
                    trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole::Files
                        .into(),
                )),
            },
            target: trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionTarget {
                target: Some(
                    trogonai_policy_proto::connection_permissions::v1alpha1::connection_target::Target::ConnectionId(
                        Box::new(types::ConnectionId {
                            value: "connection-1".to_owned(),
                        }),
                    ),
                ),
            },
            modes: vec![types::ConnectionUseMode::HttpProxy],
            purposes: vec![WorkloadPurpose::FileImport],
            ceiling: None,
            rule_ref: PolicyRuleRef {
                kind: PolicyRuleKind::ConnectionPermission.into(),
                subject: MessageField::some(PolicySubject {
                    subject: Some(policy_subject::Subject::Workload(
                        trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole::Files
                            .into(),
                    )),
                }),
                stream_revision: 7,
            },
            grantor: None,
        }),
        proxy_binding: proxy_binding(),
    }
}

fn workload_caller() -> WorkloadCaller {
    WorkloadCaller {
        principal: trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadPrincipal {
            spiffe_id: "spiffe://example.test/ns/files/sa/worker".to_owned(),
            tenant: "tenant-a".to_owned(),
            project: "files-project".to_owned(),
            role: trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole::Files.into(),
            application_id: None,
        },
        registration_expires_at: timestamp(NOW + 10_000),
        confirmation_key_thumbprint: digest(9),
    }
}

fn workload_request(grant_id: types::ConnectionGrantId, expires_at: Timestamp) -> WorkloadGrantRequest {
    WorkloadGrantRequest {
        grant_id,
        connection_ref: workload_connection_ref(),
        proxy_binding_id: types::ProxyBindingId {
            value: "linear-api".to_owned(),
        },
        purpose: WorkloadPurpose::FileImport,
        provider_account: Some(workload_provider_account("T123")),
        expires_at,
    }
}

fn session_id() -> SessionId {
    SessionId {
        value: "session-1".to_owned(),
    }
}

fn agent_revision() -> AgentRevisionRef {
    AgentRevisionRef {
        agent_id: "agent-1".to_owned(),
        revision_number: 1,
        configuration: MessageField::some(AgentConfigurationRef::default()),
    }
}

fn connection_ref() -> types::ConnectionRef {
    types::ConnectionRef {
        connection_id: MessageField::some(types::ConnectionId {
            value: "linear-connection".to_owned(),
        }),
        configuration_digest: MessageField::some(digest(3)),
        connector_release_ref: MessageField::some(types::ConnectorReleaseRef {
            release_id: MessageField::some(types::ConnectorReleaseId {
                value: "linear-v1".to_owned(),
            }),
            definition_digest: MessageField::some(digest(4)),
            resource_parent: MessageField::some(types::ConnectorReleaseParent {
                connector_id: MessageField::some(types::ConnectorId {
                    value: "linear".to_owned(),
                }),
            }),
        }),
        resource_parent: MessageField::some(custody_parent()),
    }
}

fn ceiling() -> types::AuthorityCeiling {
    types::AuthorityCeiling {
        scopes: vec![types::ProviderScope {
            value: "read".to_owned(),
        }],
        ..Default::default()
    }
}

fn permit() -> PolicyRuleRef {
    PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: MessageField::some(PolicySubject {
            subject: Some(policy_subject::Subject::Node(Box::new(NodeId {
                value: "node-1".to_owned(),
            }))),
        }),
        stream_revision: 7,
    }
}

fn proxy_binding() -> types::ProxyBinding {
    types::ProxyBinding {
        binding_id: MessageField::some(types::ProxyBindingId {
            value: "linear-api".to_owned(),
        }),
        relay_origin: "https://relay.example.invalid".to_owned(),
        upstream: MessageField::some(EgressHost {
            host: "api.linear.app".to_owned(),
            port: 443,
        }),
        credential_role: MessageField::some(types::CredentialRoleName {
            value: "access".to_owned(),
        }),
        api_destination_id: MessageField::some(types::ApiDestinationId {
            value: "api".to_owned(),
        }),
        transport_profile: types::HttpTransportProfile::FiniteBufferedHttpsV1.into(),
    }
}

fn terms() -> v1::ConnectionGrantTerms {
    v1::ConnectionGrantTerms {
        connection_ref: MessageField::some(connection_ref()),
        authorization_generation: 3,
        authority_ceiling: MessageField::some(ceiling()),
        mode: ConnectionUseMode::HttpProxy.into(),
        confirmation_key_thumbprint: MessageField::some(digest(9)),
        audience: v1::ConnectionGrantAudience::HttpProxy.into(),
        admitting_permit_ref: MessageField::some(permit()),
        expires_at: MessageField::some(timestamp(NOW + 60)),
        proxy_binding: MessageField::some(proxy_binding()),
        mcp_binding: MessageField::none(),
        resource_parent: MessageField::some(parent()),
        holder: Some(v1::connection_grant_terms::Holder::SessionAttempt(Box::new(
            v1::SessionAttemptHolder {
                session_id: MessageField::some(session_id()),
                execution_attempt_id: "attempt-1".to_owned(),
                agent_revision_ref: MessageField::some(agent_revision()),
                plan_digest: MessageField::some(digest(7)),
            },
        ))),
    }
}

fn resolved_use() -> ResolvedConnectionUse {
    ResolvedConnectionUse {
        binding_name: "linear".to_owned(),
        connection_ref: MessageField::some(connection_ref()),
        authorization_generation: 3,
        authority_ceiling: MessageField::some(ceiling()),
        mode: ConnectionUseMode::HttpProxy.into(),
        admitting_permit_ref: MessageField::some(permit()),
        proxy_binding: MessageField::some(proxy_binding()),
        mcp_binding: MessageField::none(),
    }
}

fn authority() -> AuthoritativeConnectionGrant {
    let attempt = AuthoritativeExecutionAttempt::new(
        "attempt-1",
        digest(7),
        AuthoritativeAttemptReadiness::Ready {
            attested_confirmation_key_thumbprint: digest(9),
            attempt_ends_at: timestamp(NOW + 240),
        },
    )
    .unwrap();
    AuthoritativeConnectionGrant::new(
        ConnectionGrantTenantId::new("tenant-a").unwrap(),
        parent(),
        session_id(),
        agent_revision(),
        digest(7),
        resolved_use(),
        Some(attempt),
    )
    .unwrap()
}

fn prepare_command(grant_id: &str) -> PrepareConnectionGrant {
    PrepareConnectionGrant::try_from(v1::PrepareConnectionGrant {
        grant_id: MessageField::some(types::ConnectionGrantId {
            value: grant_id.to_owned(),
        }),
        terms: MessageField::some(terms()),
        resource_parent: MessageField::some(parent()),
    })
    .unwrap()
}

fn activate_command(grant_id: &str) -> ActivateConnectionGrant {
    ActivateConnectionGrant::try_from(v1::ActivateConnectionGrant {
        grant_id: MessageField::some(types::ConnectionGrantId {
            value: grant_id.to_owned(),
        }),
        resource_parent: MessageField::some(parent()),
    })
    .unwrap()
}

fn renew_command(grant_id: &str, expires_at: i64) -> RenewConnectionGrant {
    RenewConnectionGrant::try_from(v1::RenewConnectionGrant {
        grant_id: MessageField::some(types::ConnectionGrantId {
            value: grant_id.to_owned(),
        }),
        expires_at: MessageField::some(timestamp(expires_at)),
        resource_parent: MessageField::some(parent()),
    })
    .unwrap()
}

fn revoke_command(grant_id: &str, reason: v1::ConnectionGrantRevocationReason) -> RevokeConnectionGrant {
    RevokeConnectionGrant::try_from(v1::RevokeConnectionGrant {
        grant_id: MessageField::some(types::ConnectionGrantId {
            value: grant_id.to_owned(),
        }),
        reason: reason.into(),
        resource_parent: MessageField::some(parent()),
    })
    .unwrap()
}

fn expire_command(grant_id: &str) -> ExpireConnectionGrant {
    ExpireConnectionGrant::try_from(v1::ExpireConnectionGrant {
        grant_id: MessageField::some(types::ConnectionGrantId {
            value: grant_id.to_owned(),
        }),
        resource_parent: MessageField::some(parent()),
    })
    .unwrap()
}

fn orphan_command(grant_id: &str) -> RevokeOrphanedConnectionGrant {
    RevokeOrphanedConnectionGrant::try_from(v1::RevokeOrphanedConnectionGrant {
        grant_id: MessageField::some(types::ConnectionGrantId {
            value: grant_id.to_owned(),
        }),
        resource_parent: MessageField::some(parent()),
    })
    .unwrap()
}

fn command_id(value: u128) -> CommandId {
    CommandId::from_str(&format!("00000000-0000-4000-8000-{value:012x}")).unwrap()
}

fn apply<C: Decider>(state: C::State, command: &C) -> C::State {
    let (state, events) = evaluate_decision(state, command).expect("command succeeds");
    assert_eq!(events.len(), 1);
    state
}

async fn fixture(
    authority: Arc<dyn ConnectionGrantAuthority>,
    clock: Arc<dyn ConnectionGrantClock>,
    orphan_timeout: Duration,
) -> (
    JetStreamTestServer,
    ConnectionGrantWriter,
    jetstream::Context,
    jetstream::stream::Stream,
    kv::Store,
) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CONNECTION_GRANT_EVENTS".to_owned(),
            subjects: vec![format!("{PREFIX}.>")],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CONNECTION_GRANT_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let writer = ConnectionGrantWriter::new(
        js.clone(),
        events.clone(),
        snapshots.clone(),
        PREFIX,
        authority,
        clock,
        orphan_timeout,
    )
    .expect("writer");
    (server, writer, js, events, snapshots)
}

#[test]
fn deciders_follow_the_generated_lifecycle_and_preconditions() {
    assert_eq!(PrepareConnectionGrant::WRITE_PRECONDITION, WritePrecondition::NoStream);
    assert_eq!(
        ActivateConnectionGrant::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );

    let prepared = apply(ConnectionGrantState::default(), &prepare_command("grant-1"));
    assert_eq!(
        prepared.present().unwrap().lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Prepared)
    );

    let activated = apply(prepared.clone(), &activate_command("grant-1"));
    assert_eq!(
        activated.present().unwrap().lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Activated)
    );

    let renewed = apply(activated, &renew_command("grant-1", NOW + 120));
    assert_eq!(
        renewed
            .present()
            .unwrap()
            .terms
            .as_option()
            .and_then(|terms| terms.expires_at.as_option())
            .map(|expires| expires.seconds),
        Some(NOW + 120)
    );

    let revoked = apply(
        renewed,
        &revoke_command("grant-1", v1::ConnectionGrantRevocationReason::ConnectionRevoked),
    );
    assert_eq!(
        revoked.present().unwrap().lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Revoked)
    );
    assert!(matches!(
        evaluate_decision(revoked, &expire_command("grant-1")),
        Err(DecisionError::Terminal {
            reason: ConnectionGrantTerminalReason::Revoked,
            ..
        })
    ));

    let expired = apply(prepared.clone(), &expire_command("grant-1"));
    assert_eq!(
        expired.present().unwrap().lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Expired)
    );
    assert!(matches!(
        evaluate_decision(
            expired,
            &revoke_command("grant-1", v1::ConnectionGrantRevocationReason::ConnectionRevoked)
        ),
        Err(DecisionError::Terminal {
            reason: ConnectionGrantTerminalReason::Expired,
            ..
        })
    ));

    let orphaned = apply(prepared.clone(), &orphan_command("grant-1"));
    assert_eq!(
        orphaned
            .present()
            .unwrap()
            .revocation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(v1::ConnectionGrantRevocationReason::Orphaned)
    );

    assert!(matches!(
        RevokeConnectionGrant::try_from(v1::RevokeConnectionGrant {
            grant_id: types::ConnectionGrantId {
                value: "grant-1".to_owned()
            }
            .into(),
            resource_parent: parent().into(),
            reason: v1::ConnectionGrantRevocationReason::Orphaned.into(),
        }),
        Err(ConnectionGrantCommandError::Invalid("revocation reason is invalid"))
    ));
}

#[tokio::test]
async fn prepare_activate_revoke_and_exact_recovery_use_the_protected_reader() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, js, events, snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let scope = scope();
    let prepare = prepare_command("grant-1");
    let prepare_id = command_id(1);

    let first = writer.prepare(&scope, prepare_id, &prepare).await.unwrap();
    assert_eq!(first.outcome, ConnectionGrantWriteOutcome::Appended);
    assert_eq!(writer.prepare(&scope, prepare_id, &prepare).await.unwrap(), first);

    let mut changed = prepare.0.clone();
    changed.terms.as_option_mut().unwrap().expires_at = MessageField::some(timestamp(NOW + 61));
    let changed = PrepareConnectionGrant::try_from(changed).unwrap();
    assert!(matches!(
        writer.prepare(&scope, prepare_id, &changed).await,
        Err(ConnectionGrantWriteError::CommandIdConflict)
    ));

    let activate = activate_command("grant-1");
    let activate_id = command_id(2);
    let activated = writer
        .activate(&scope, activate_id, &activate, first.stream_revision)
        .await
        .unwrap();
    assert_eq!(
        writer
            .activate(&scope, activate_id, &activate, first.stream_revision)
            .await
            .unwrap(),
        activated
    );
    assert!(matches!(
        writer
            .activate(&scope, activate_id, &activate, activated.stream_revision)
            .await,
        Err(ConnectionGrantWriteError::CommandIdConflict)
    ));

    let stale_revoke = revoke_command("grant-1", v1::ConnectionGrantRevocationReason::ConnectionRevoked);
    assert!(matches!(
        writer
            .revoke(&scope, command_id(3), &stale_revoke, first.stream_revision)
            .await,
        Err(ConnectionGrantWriteError::RevisionConflict)
    ));

    let revoke = revoke_command("grant-1", v1::ConnectionGrantRevocationReason::ConnectionRevoked);
    let revoke_id = command_id(4);
    let revoked = writer
        .revoke(&scope, revoke_id, &revoke, activated.stream_revision)
        .await
        .unwrap();
    assert_eq!(
        writer
            .revoke(&scope, revoke_id, &revoke, activated.stream_revision)
            .await
            .unwrap(),
        revoked
    );
    assert_eq!(
        writer
            .revoke(&scope, command_id(5), &revoke, revoked.stream_revision)
            .await
            .unwrap()
            .outcome,
        ConnectionGrantWriteOutcome::Unchanged
    );

    let reader = ConnectionGrantReader::new(js, events, snapshots, PREFIX).unwrap();
    let read = reader.load(&parent(), "grant-1").await.unwrap();
    assert_eq!(read.stream_revision, revoked.stream_revision);
    assert_eq!(
        read.present().unwrap().lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Revoked)
    );
}

#[tokio::test]
async fn renewal_expiry_and_orphan_bounds_are_enforced() {
    let clock = TestClock::new(timestamp(NOW));
    let clock_handle = clock.clone();
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let scope = scope();
    let prepare = prepare_command("grant-1");
    let prepared = writer.prepare(&scope, command_id(10), &prepare).await.unwrap();
    let activate = activate_command("grant-1");
    let activated = writer
        .activate(&scope, command_id(11), &activate, prepared.stream_revision)
        .await
        .unwrap();

    let renew = renew_command("grant-1", NOW + 120);
    let renew_id = command_id(12);
    let renewed = writer
        .renew(&scope, renew_id, &renew, activated.stream_revision)
        .await
        .unwrap();
    assert!(matches!(
        writer
            .renew(
                &scope,
                renew_id,
                &renew_command("grant-1", NOW + 60),
                activated.stream_revision
            )
            .await,
        Err(ConnectionGrantWriteError::CommandIdConflict)
    ));
    assert!(matches!(
        writer
            .renew(
                &scope,
                command_id(13),
                &renew_command("grant-1", NOW + 60),
                renewed.stream_revision
            )
            .await,
        Err(ConnectionGrantWriteError::Command(
            ConnectionGrantCommandError::RenewalOutOfBounds
        ))
    ));
    assert!(matches!(
        writer
            .renew(
                &scope,
                command_id(14),
                &renew_command("grant-1", NOW + 400),
                renewed.stream_revision
            )
            .await,
        Err(ConnectionGrantWriteError::Command(
            ConnectionGrantCommandError::RenewalOutOfBounds
        ))
    ));
    assert!(matches!(
        writer
            .expire(
                &scope,
                command_id(15),
                &expire_command("grant-1"),
                renewed.stream_revision
            )
            .await,
        Err(ConnectionGrantWriteError::Command(
            ConnectionGrantCommandError::NotYetExpired
        ))
    ));

    clock_handle.set(timestamp(NOW + 121));
    let expired = writer
        .expire(
            &scope,
            command_id(16),
            &expire_command("grant-1"),
            renewed.stream_revision,
        )
        .await
        .unwrap();
    assert_eq!(
        writer
            .expire(
                &scope,
                command_id(16),
                &expire_command("grant-1"),
                renewed.stream_revision
            )
            .await
            .unwrap(),
        expired
    );
    assert_eq!(
        writer
            .expire(
                &scope,
                command_id(17),
                &expire_command("grant-1"),
                expired.stream_revision
            )
            .await
            .unwrap()
            .outcome,
        ConnectionGrantWriteOutcome::Unchanged
    );

    clock_handle.set(timestamp(NOW));
    let orphan = prepare_command("orphan-1");
    let orphan_prepared = writer.prepare(&scope, command_id(18), &orphan).await.unwrap();
    let history = writer.read_history(&scope, "orphan-1").await.unwrap();
    let genesis = history.genesis_recorded_at.unwrap();
    clock_handle.set(timestamp(genesis.0));
    assert!(matches!(
        writer
            .revoke_orphaned(
                &scope,
                command_id(19),
                &orphan_command("orphan-1"),
                orphan_prepared.stream_revision
            )
            .await,
        Err(ConnectionGrantWriteError::Command(
            ConnectionGrantCommandError::NotOrphaned
        ))
    ));
    clock_handle.set(Timestamp {
        seconds: genesis.0 + 60,
        nanos: genesis.1 as i32,
        ..Default::default()
    });
    let orphaned = writer
        .revoke_orphaned(
            &scope,
            command_id(19),
            &orphan_command("orphan-1"),
            orphan_prepared.stream_revision,
        )
        .await
        .unwrap();
    assert_eq!(orphaned.outcome, ConnectionGrantWriteOutcome::Appended);
}

#[tokio::test]
async fn session_failure_cleanup_closes_multiple_grants_without_claiming_atomicity() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let scope = scope();

    let mut closures = Vec::new();
    for (index, grant_id) in ["grant-1", "grant-2"].into_iter().enumerate() {
        let prepared = writer
            .prepare(&scope, command_id(100 + index as u128), &prepare_command(grant_id))
            .await
            .unwrap();
        let activated = writer
            .activate(
                &scope,
                command_id(110 + index as u128),
                &activate_command(grant_id),
                prepared.stream_revision,
            )
            .await
            .unwrap();
        closures.push(AttemptGrantClosure {
            grant_id: grant_id.to_owned(),
            expected_revision: activated.stream_revision,
        });
    }

    let cleanup_id = command_id(120);
    let results = writer
        .close_attempt_grants(
            &scope,
            cleanup_id,
            &session_id(),
            "attempt-1",
            AttemptGrantClosureReason::ActivationFailed,
            &closures,
        )
        .await;
    assert_eq!(results.len(), 2);
    let first = results[0].1.as_ref().unwrap();
    let second = results[1].1.as_ref().unwrap();
    assert_eq!(first.outcome, ConnectionGrantWriteOutcome::Appended);
    assert_eq!(second.outcome, ConnectionGrantWriteOutcome::Appended);

    let retried = writer
        .close_attempt_grants(
            &scope,
            cleanup_id,
            &session_id(),
            "attempt-1",
            AttemptGrantClosureReason::ActivationFailed,
            &closures,
        )
        .await;
    assert_eq!(retried[0].1.as_ref().unwrap(), first);
    assert_eq!(retried[1].1.as_ref().unwrap(), second);
}

#[tokio::test]
async fn missing_or_mismatched_authority_denies_before_any_append() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(DenyAllConnectionGrantAuthority),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let scope = scope();
    assert!(matches!(
        writer
            .prepare(&scope, command_id(200), &prepare_command("grant-1"))
            .await,
        Err(ConnectionGrantWriteError::Authority(
            ConnectionGrantAuthorityError::Denied
        ))
    ));
    let history = writer.read_history(&scope, "grant-1").await.unwrap();
    assert!(history.state.is_missing());

    let mut wrong_tenant = authority();
    wrong_tenant = AuthoritativeConnectionGrant::new(
        ConnectionGrantTenantId::new("tenant-b").unwrap(),
        wrong_tenant.resource_parent().clone(),
        wrong_tenant.session_id().clone(),
        wrong_tenant.agent_revision_ref().clone(),
        wrong_tenant.plan_digest().clone(),
        wrong_tenant.resolved_use().clone(),
        wrong_tenant.active_attempt().cloned(),
    )
    .unwrap();
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(wrong_tenant)),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    assert!(matches!(
        writer
            .prepare(&scope, command_id(201), &prepare_command("grant-1"))
            .await,
        Err(ConnectionGrantWriteError::AuthorityMismatch("tenant"))
    ));

    let mut wrong_key = authority();
    let attempt = AuthoritativeExecutionAttempt::new(
        "attempt-1",
        digest(7),
        AuthoritativeAttemptReadiness::Ready {
            attested_confirmation_key_thumbprint: digest(8),
            attempt_ends_at: timestamp(NOW + 240),
        },
    )
    .unwrap();
    wrong_key = AuthoritativeConnectionGrant::new(
        wrong_key.tenant_id().clone(),
        wrong_key.resource_parent().clone(),
        wrong_key.session_id().clone(),
        wrong_key.agent_revision_ref().clone(),
        wrong_key.plan_digest().clone(),
        wrong_key.resolved_use().clone(),
        Some(attempt),
    )
    .unwrap();
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(wrong_key)),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    assert!(matches!(
        writer
            .prepare(&scope, command_id(202), &prepare_command("grant-1"))
            .await,
        Err(ConnectionGrantWriteError::Command(
            ConnectionGrantCommandError::IssuanceRefused
        ))
    ));
}

#[tokio::test]
async fn workload_issuance_renewal_and_revocation_use_the_protected_reader() {
    let clock = TestClock::new(timestamp(NOW));
    let clock_handle = clock.clone();
    let (_server, writer, js, events, snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer
        .with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())))
        .with_workload_system_authority(Arc::new(StaticWorkloadSystemAuthority));
    let scope = workload_scope();
    let caller = workload_caller();
    let grant_id = types::ConnectionGrantId {
        value: "workload-grant-1".to_owned(),
    };
    let request = workload_request(grant_id.clone(), timestamp(NOW + 60));
    let command = WorkloadGrantCommand {
        grant_id: grant_id.clone(),
    };

    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(10), &request)
        .await
        .unwrap();
    assert_eq!(prepared.outcome, ConnectionGrantWriteOutcome::Appended);
    assert_eq!(
        writer
            .prepare_workload(&scope, &caller, command_id(10), &request)
            .await
            .unwrap(),
        prepared
    );
    clock_handle.set(timestamp(NOW + 20_000));
    assert_eq!(
        writer
            .prepare_workload(&scope, &caller, command_id(10), &request)
            .await
            .unwrap(),
        prepared
    );
    clock_handle.set(timestamp(NOW));

    let activated = writer
        .activate_workload(&scope, &caller, command_id(11), &command, prepared.stream_revision)
        .await
        .unwrap();
    let renewed = writer
        .renew_workload(
            &scope,
            &caller,
            command_id(12),
            &WorkloadGrantRenewal {
                grant_id: grant_id.clone(),
                expires_at: timestamp(NOW + 120),
            },
            activated.stream_revision,
        )
        .await
        .unwrap();
    assert_eq!(renewed.outcome, ConnectionGrantWriteOutcome::Appended);

    let revoked = writer
        .revoke_workload_for_registration(&scope, command_id(13), &command, renewed.stream_revision)
        .await
        .unwrap();
    assert_eq!(revoked.outcome, ConnectionGrantWriteOutcome::Appended);

    let reader = ConnectionGrantReader::new(js, events, snapshots, PREFIX).unwrap();
    let read = reader.load(&custody_parent(), &grant_id.value).await.unwrap();
    let grant = read.present().unwrap();
    assert_eq!(grant.lifecycle.as_known(), Some(v1::ConnectionGrantLifecycle::Revoked));
    let terms = grant.terms.as_option().unwrap();
    assert!(session_attempt_holder(terms).is_none());
    let holder = workload::workload_holder(terms).unwrap();
    assert_eq!(holder.purpose.as_known(), Some(WorkloadPurpose::FileImport));
    assert_eq!(
        holder.provider_account.as_option(),
        Some(&workload_provider_account("T123"))
    );
    assert_eq!(terms.expires_at.as_option(), Some(&timestamp(NOW + 120)));
}

#[tokio::test]
async fn workload_prepare_refuses_target_mismatches_without_appending() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer.with_workload_authority(Arc::new(MismatchedWorkloadAuthority(workload_facts())));
    let scope = workload_scope();
    let caller = workload_caller();

    let connection_request = workload_request(
        types::ConnectionGrantId {
            value: "workload-target-connection".to_owned(),
        },
        timestamp(NOW + 60),
    );
    let mut request = connection_request.clone();
    request.connection_ref.configuration_digest = MessageField::some(digest(8));
    assert!(matches!(
        writer.prepare_workload(&scope, &caller, command_id(90), &request).await,
        Err(ConnectionGrantWriteError::Workload(
            WorkloadGrantError::ConnectionTargetMismatch
        ))
    ));
    assert!(
        writer
            .read_history(&scope, &connection_request.grant_id.value)
            .await
            .unwrap()
            .events
            .is_empty()
    );

    let binding_request = workload_request(
        types::ConnectionGrantId {
            value: "workload-target-binding".to_owned(),
        },
        timestamp(NOW + 60),
    );
    let mut request = binding_request.clone();
    request.proxy_binding_id.value = "other-binding".to_owned();
    assert!(matches!(
        writer.prepare_workload(&scope, &caller, command_id(91), &request).await,
        Err(ConnectionGrantWriteError::Workload(
            WorkloadGrantError::BindingTargetMismatch
        ))
    ));
    assert!(
        writer
            .read_history(&scope, &binding_request.grant_id.value)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[tokio::test]
async fn workload_activation_and_renewal_refuse_changed_generation_and_binding() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer.with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())));
    let scope = workload_scope();
    let caller = workload_caller();
    let request = workload_request(
        types::ConnectionGrantId {
            value: "workload-target-existing".to_owned(),
        },
        timestamp(NOW + 60),
    );
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(92), &request)
        .await
        .unwrap();
    let command = WorkloadGrantCommand {
        grant_id: request.grant_id.clone(),
    };

    let mut changed_binding = workload_facts();
    changed_binding.proxy_binding.binding_id = MessageField::some(types::ProxyBindingId {
        value: "other-binding".to_owned(),
    });
    let changed_writer = writer
        .clone()
        .with_workload_authority(Arc::new(MismatchedWorkloadAuthority(changed_binding)));
    assert!(matches!(
        changed_writer
            .activate_workload(&scope, &caller, command_id(93), &command, prepared.stream_revision)
            .await,
        Err(ConnectionGrantWriteError::Workload(
            WorkloadGrantError::BindingTargetMismatch
        ))
    ));
    assert_eq!(
        writer
            .read_history(&scope, &request.grant_id.value)
            .await
            .unwrap()
            .stream_revision,
        prepared.stream_revision
    );

    let activated = writer
        .activate_workload(&scope, &caller, command_id(94), &command, prepared.stream_revision)
        .await
        .unwrap();
    let renewal = WorkloadGrantRenewal {
        grant_id: request.grant_id.clone(),
        expires_at: timestamp(NOW + 120),
    };
    let mut changed_generation = workload_facts();
    changed_generation.connection.authorization_generation += 1;
    let changed_writer = writer
        .clone()
        .with_workload_authority(Arc::new(MismatchedWorkloadAuthority(changed_generation)));
    assert!(matches!(
        changed_writer
            .renew_workload(&scope, &caller, command_id(95), &renewal, activated.stream_revision)
            .await,
        Err(ConnectionGrantWriteError::Workload(
            WorkloadGrantError::RenewalChangedTerms
        ))
    ));
    assert_eq!(
        writer
            .read_history(&scope, &request.grant_id.value)
            .await
            .unwrap()
            .stream_revision,
        activated.stream_revision
    );
}

#[tokio::test]
async fn workload_prepare_recovery_uses_the_original_prepared_event_after_renewal() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer.with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())));
    let scope = workload_scope();
    let caller = workload_caller();
    let request = workload_request(
        types::ConnectionGrantId {
            value: "workload-recovery-original".to_owned(),
        },
        timestamp(NOW + 60),
    );
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(96), &request)
        .await
        .unwrap();
    let command = WorkloadGrantCommand {
        grant_id: request.grant_id.clone(),
    };
    let activated = writer
        .activate_workload(&scope, &caller, command_id(97), &command, prepared.stream_revision)
        .await
        .unwrap();
    let renewed = writer
        .renew_workload(
            &scope,
            &caller,
            command_id(98),
            &WorkloadGrantRenewal {
                grant_id: request.grant_id.clone(),
                expires_at: timestamp(NOW + 120),
            },
            activated.stream_revision,
        )
        .await
        .unwrap();
    assert_eq!(renewed.outcome, ConnectionGrantWriteOutcome::Appended);

    assert_eq!(
        writer
            .prepare_workload(&scope, &caller, command_id(96), &request)
            .await
            .unwrap(),
        prepared
    );
    let history = writer.read_history(&scope, &request.grant_id.value).await.unwrap();
    assert_eq!(history.events.len(), 3);
    assert_eq!(history.stream_revision, renewed.stream_revision);

    let mut altered_target = request.clone();
    altered_target.connection_ref.configuration_digest = MessageField::some(digest(8));
    altered_target.expires_at = timestamp(NOW + 120);
    assert!(matches!(
        writer
            .prepare_workload(&scope, &caller, command_id(96), &altered_target)
            .await,
        Err(ConnectionGrantWriteError::CommandIdConflict)
    ));

    let mut altered_binding = request.clone();
    altered_binding.proxy_binding_id.value = "other-binding".to_owned();
    altered_binding.expires_at = timestamp(NOW + 120);
    assert!(matches!(
        writer
            .prepare_workload(&scope, &caller, command_id(96), &altered_binding)
            .await,
        Err(ConnectionGrantWriteError::CommandIdConflict)
    ));

    let mut altered_expiry = request.clone();
    altered_expiry.expires_at = timestamp(NOW + 121);
    assert!(matches!(
        writer
            .prepare_workload(&scope, &caller, command_id(96), &altered_expiry)
            .await,
        Err(ConnectionGrantWriteError::CommandIdConflict)
    ));

    let mut altered_account = request.clone();
    altered_account.provider_account = Some(workload_provider_account("T999"));
    assert!(matches!(
        writer
            .prepare_workload(&scope, &caller, command_id(96), &altered_account)
            .await,
        Err(ConnectionGrantWriteError::CommandIdConflict)
    ));

    let altered_purpose = WorkloadGrantRequest {
        purpose: WorkloadPurpose::Unspecified,
        ..request.clone()
    };
    assert!(matches!(
        writer
            .prepare_workload(&scope, &caller, command_id(96), &altered_purpose)
            .await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::WrongPurpose))
    ));

    let mut other = caller.clone();
    other.confirmation_key_thumbprint = digest(8);
    assert!(matches!(
        writer.prepare_workload(&scope, &other, command_id(96), &request).await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::CallerMismatch))
    ));

    let history = writer.read_history(&scope, &request.grant_id.value).await.unwrap();
    assert_eq!(history.events.len(), 3);
    assert_eq!(history.stream_revision, renewed.stream_revision);
}

#[tokio::test]
async fn workload_prepare_recovery_still_checks_caller_and_purpose() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer.with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())));
    let scope = workload_scope();
    let caller = workload_caller();
    let request = workload_request(
        types::ConnectionGrantId {
            value: "workload-recovery-caller".to_owned(),
        },
        timestamp(NOW + 60),
    );
    writer
        .prepare_workload(&scope, &caller, command_id(70), &request)
        .await
        .unwrap();

    let wrong_purpose = WorkloadGrantRequest {
        purpose: WorkloadPurpose::Unspecified,
        ..request.clone()
    };
    assert!(matches!(
        writer
            .prepare_workload(&scope, &caller, command_id(70), &wrong_purpose)
            .await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::WrongPurpose))
    ));

    let mut other = caller.clone();
    other.principal.spiffe_id = "spiffe://example.test/ns/files/sa/worker-2".to_owned();
    assert!(matches!(
        writer.prepare_workload(&scope, &other, command_id(70), &request).await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::CallerMismatch))
    ));
}

#[tokio::test]
async fn workload_activation_and_renewal_recovery_require_the_same_caller() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer.with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())));
    let scope = workload_scope();
    let caller = workload_caller();
    let grant_id = types::ConnectionGrantId {
        value: "workload-recovery-existing".to_owned(),
    };
    let request = workload_request(grant_id.clone(), timestamp(NOW + 60));
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(71), &request)
        .await
        .unwrap();
    let command = WorkloadGrantCommand {
        grant_id: grant_id.clone(),
    };
    let activated = writer
        .activate_workload(&scope, &caller, command_id(72), &command, prepared.stream_revision)
        .await
        .unwrap();
    let renewal = WorkloadGrantRenewal {
        grant_id: grant_id.clone(),
        expires_at: timestamp(NOW + 120),
    };
    let renewed = writer
        .renew_workload(&scope, &caller, command_id(73), &renewal, activated.stream_revision)
        .await
        .unwrap();

    let mut other = caller.clone();
    other.confirmation_key_thumbprint = digest(8);
    assert!(matches!(
        writer
            .activate_workload(&scope, &other, command_id(72), &command, prepared.stream_revision,)
            .await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::CallerMismatch))
    ));
    assert!(matches!(
        writer
            .renew_workload(&scope, &other, command_id(73), &renewal, activated.stream_revision,)
            .await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::CallerMismatch))
    ));
    assert_eq!(renewed.outcome, ConnectionGrantWriteOutcome::Appended);
}

#[tokio::test]
async fn workload_system_lifecycle_requires_a_workload_holder_and_system_authority() {
    let clock = TestClock::new(timestamp(NOW));
    let clock_handle = clock.clone();
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let scope = scope();
    let session_writer = writer
        .clone()
        .with_workload_system_authority(Arc::new(StaticWorkloadSystemAuthority));
    let prepared = writer
        .prepare(&scope, command_id(74), &prepare_command("session-workload-reason"))
        .await
        .unwrap();
    let activated = writer
        .activate(
            &scope,
            command_id(75),
            &activate_command("session-workload-reason"),
            prepared.stream_revision,
        )
        .await
        .unwrap();
    let command = WorkloadGrantCommand {
        grant_id: types::ConnectionGrantId {
            value: "session-workload-reason".to_owned(),
        },
    };
    for result in [
        session_writer
            .revoke_workload_for_connection(&scope, command_id(76), &command, activated.stream_revision)
            .await,
        session_writer
            .revoke_workload_for_generation(&scope, command_id(176), &command, activated.stream_revision)
            .await,
        session_writer
            .revoke_workload_for_permit(&scope, command_id(276), &command, activated.stream_revision)
            .await,
        session_writer
            .revoke_workload_for_registration(&scope, command_id(376), &command, activated.stream_revision)
            .await,
        session_writer
            .expire_workload(&scope, command_id(476), &command, activated.stream_revision)
            .await,
        session_writer
            .revoke_orphaned_workload(&scope, command_id(576), &command, activated.stream_revision)
            .await,
    ] {
        assert!(matches!(
            result,
            Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::NotWorkloadHeld))
        ));
    }

    let writer = writer.with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())));
    let scope = workload_scope();
    let caller = workload_caller();
    let request = workload_request(
        types::ConnectionGrantId {
            value: "workload-system-authority".to_owned(),
        },
        timestamp(NOW + 60),
    );
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(77), &request)
        .await
        .unwrap();
    let command = WorkloadGrantCommand {
        grant_id: request.grant_id.clone(),
    };
    assert!(matches!(
        writer
            .revoke_workload_for_registration(&scope, command_id(78), &command, prepared.stream_revision,)
            .await,
        Err(ConnectionGrantWriteError::Authority(
            ConnectionGrantAuthorityError::Denied
        ))
    ));

    let writer = writer.with_workload_system_authority(Arc::new(StaticWorkloadSystemAuthority));
    clock_handle.set(timestamp(NOW + 20_000));
    let revoked = writer
        .revoke_workload_for_registration(&scope, command_id(78), &command, prepared.stream_revision)
        .await
        .unwrap();
    assert_eq!(revoked.outcome, ConnectionGrantWriteOutcome::Appended);
}

#[tokio::test]
async fn workload_system_recovery_still_requires_a_workload_holder() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer.with_workload_system_authority(Arc::new(StaticWorkloadSystemAuthority));
    let scope = scope();
    let grant_id = "session-recovery-holder";
    let prepared = writer
        .prepare(&scope, command_id(80), &prepare_command(grant_id))
        .await
        .unwrap();
    let activated = writer
        .activate(
            &scope,
            command_id(81),
            &activate_command(grant_id),
            prepared.stream_revision,
        )
        .await
        .unwrap();
    let revoke = revoke_command(grant_id, v1::ConnectionGrantRevocationReason::ConnectionRevoked);
    writer
        .revoke(&scope, command_id(82), &revoke, activated.stream_revision)
        .await
        .unwrap();

    assert!(matches!(
        writer
            .revoke_workload_for_registration(
                &scope,
                command_id(82),
                &WorkloadGrantCommand {
                    grant_id: types::ConnectionGrantId {
                        value: grant_id.to_owned(),
                    },
                },
                activated.stream_revision,
            )
            .await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::NotWorkloadHeld))
    ));
}

#[tokio::test]
async fn workload_system_recovery_still_requires_system_authority() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer
        .with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())))
        .with_workload_system_authority(Arc::new(StaticWorkloadSystemAuthority));
    let scope = workload_scope();
    let caller = workload_caller();
    let request = workload_request(
        types::ConnectionGrantId {
            value: "workload-recovery-system".to_owned(),
        },
        timestamp(NOW + 60),
    );
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(83), &request)
        .await
        .unwrap();
    let command = WorkloadGrantCommand {
        grant_id: request.grant_id.clone(),
    };
    writer
        .revoke_workload_for_registration(&scope, command_id(84), &command, prepared.stream_revision)
        .await
        .unwrap();

    let denied = writer.with_workload_system_authority(Arc::new(DenyWorkloadSystemAuthority));
    assert!(matches!(
        denied
            .revoke_workload_for_registration(&scope, command_id(84), &command, prepared.stream_revision,)
            .await,
        Err(ConnectionGrantWriteError::Authority(
            ConnectionGrantAuthorityError::Denied
        ))
    ));
}

#[tokio::test]
async fn workload_expiry_and_orphan_cleanup_use_system_authority() {
    let clock = TestClock::new(timestamp(NOW));
    let clock_handle = clock.clone();
    let (_server, writer, js, events, snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer
        .with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())))
        .with_workload_system_authority(Arc::new(StaticWorkloadSystemAuthority));
    let scope = workload_scope();
    let caller = workload_caller();
    let expiring = types::ConnectionGrantId {
        value: "workload-expiring".to_owned(),
    };
    let request = workload_request(expiring.clone(), timestamp(NOW + 60));
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(20), &request)
        .await
        .unwrap();
    clock_handle.set(timestamp(NOW + 61));
    let expired = writer
        .expire_workload(
            &scope,
            command_id(21),
            &WorkloadGrantCommand {
                grant_id: expiring.clone(),
            },
            prepared.stream_revision,
        )
        .await
        .unwrap();
    assert_eq!(expired.outcome, ConnectionGrantWriteOutcome::Appended);

    clock_handle.set(timestamp(NOW));
    let orphan = types::ConnectionGrantId {
        value: "workload-orphan".to_owned(),
    };
    let request = workload_request(orphan.clone(), timestamp(NOW + 60));
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(22), &request)
        .await
        .unwrap();
    let history = writer.read_history(&scope, &orphan.value).await.unwrap();
    let genesis = history.genesis_recorded_at.unwrap();
    clock_handle.set(Timestamp {
        seconds: genesis.0 + 60,
        nanos: genesis.1 as i32,
        ..Default::default()
    });
    let orphaned = writer
        .revoke_orphaned_workload(
            &scope,
            command_id(23),
            &WorkloadGrantCommand {
                grant_id: orphan.clone(),
            },
            prepared.stream_revision,
        )
        .await
        .unwrap();
    assert_eq!(orphaned.outcome, ConnectionGrantWriteOutcome::Appended);

    let reader = ConnectionGrantReader::new(js, events, snapshots, PREFIX).unwrap();
    let expired = reader.load(&custody_parent(), &expiring.value).await.unwrap();
    assert_eq!(
        expired.present().unwrap().lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Expired)
    );
    let orphaned = reader.load(&custody_parent(), &orphan.value).await.unwrap();
    assert_eq!(
        orphaned.present().unwrap().lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Revoked)
    );
}

#[tokio::test]
async fn workload_permit_and_connection_revocation_use_system_authority() {
    let clock = TestClock::new(timestamp(NOW));
    let (_server, writer, _js, _events, _snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(clock),
        Duration::from_secs(60),
    )
    .await;
    let writer = writer
        .with_workload_authority(Arc::new(StaticWorkloadAuthority(workload_facts())))
        .with_workload_system_authority(Arc::new(StaticWorkloadSystemAuthority));
    let scope = workload_scope();
    let caller = workload_caller();
    for (index, reason) in [
        v1::ConnectionGrantRevocationReason::PermitRemoved,
        v1::ConnectionGrantRevocationReason::ConnectionRevoked,
    ]
    .into_iter()
    .enumerate()
    {
        let grant_id = types::ConnectionGrantId {
            value: format!("workload-revoke-{index}"),
        };
        let request = workload_request(grant_id.clone(), timestamp(NOW + 60));
        let prepared = writer
            .prepare_workload(&scope, &caller, command_id(30 + index as u128), &request)
            .await
            .unwrap();
        let command = WorkloadGrantCommand {
            grant_id: grant_id.clone(),
        };
        let write = if reason == v1::ConnectionGrantRevocationReason::PermitRemoved {
            writer
                .revoke_workload_for_permit(
                    &scope,
                    command_id(40 + index as u128),
                    &command,
                    prepared.stream_revision,
                )
                .await
        } else {
            writer
                .revoke_workload_for_connection(
                    &scope,
                    command_id(40 + index as u128),
                    &command,
                    prepared.stream_revision,
                )
                .await
        }
        .unwrap();
        assert_eq!(write.outcome, ConnectionGrantWriteOutcome::Appended);
    }
}

fn model_workload() -> (WorkloadGrantFacts, WorkloadCaller, WorkloadGrantRequest) {
    let mut facts = workload_facts();
    facts.workload_project = custody_parent().project_id.value.clone();
    facts.connection.provider_account = None;
    let owner = types::PrincipalId {
        value: "owner".to_owned(),
    };
    facts.owner.owner = Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
        principal_id: MessageField::some(owner.clone()),
    })));
    let transport = types::HttpTransportProfile::ModelSseHttpsV1;
    facts.proxy_binding.transport_profile = transport.into();
    let binding = &facts.proxy_binding;
    let role = binding.credential_role.as_option().unwrap().clone();
    let restrictions = types::HttpRequestRestrictions {
        rules: ["/v1/messages", "/v1/messages/count_tokens"]
            .into_iter()
            .map(|path| types::HttpRequestRule {
                host: binding.upstream.clone(),
                methods: vec![types::HttpMethod::Post.into()],
                path_prefix: path.to_owned(),
            })
            .collect(),
    };
    facts.release.transport_profile = transport;
    facts.release.file_import_rules.clear();
    facts.release.model = Some(workload::WorkloadModelReleaseFacts {
        role: catalog::CredentialRoleDefinition {
            role: MessageField::some(role.clone()),
            kind: catalog::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog::AuthenticationMethod::OauthAuthorizationCode.into(),
        },
        injection: catalog::CredentialInjection {
            role: MessageField::some(role.clone()),
            placement: Some(catalog::credential_injection::Placement::Bearer(Box::default())),
        },
        destination: catalog::ApiDestination {
            id: binding.api_destination_id.clone(),
            upstream: binding.upstream.clone(),
            authentication: Some(catalog::api_destination::Authentication::CredentialRole(Box::new(role))),
            ..Default::default()
        },
        restrictions: restrictions.clone(),
    });
    let permit = facts.permit.as_mut().unwrap();
    permit.subject.subject = Some(policy_subject::Subject::Workload(WorkloadRole::LlmGateway.into()));
    permit.rule_ref.subject = MessageField::some(permit.subject.clone());
    permit.purposes = vec![WorkloadPurpose::ModelInference];
    permit.grantor = Some(owner);
    permit.ceiling = Some(ConnectionCeiling {
        connector_id: MessageField::some(facts.release.connector_id.clone()),
        http_requests: MessageField::some(restrictions),
        ..Default::default()
    });
    let mut caller = workload_caller();
    caller.principal.role = WorkloadRole::LlmGateway.into();
    caller.principal.project = facts.workload_project.clone();
    caller.principal.spiffe_id = "spiffe://example.test/ns/gateway/sa/replica".to_owned();
    let mut request = workload_request(
        types::ConnectionGrantId {
            value: "gateway-model".to_owned(),
        },
        timestamp(NOW + 60),
    );
    request.purpose = WorkloadPurpose::ModelInference;
    request.provider_account = None;
    (facts, caller, request)
}

#[test]
fn responses_workload_requires_a_distinct_exact_permit_and_release() {
    let (mut facts, caller, request) = model_workload();
    let decide =
        |facts: &WorkloadGrantFacts| workload::decide_workload_grant(facts, &caller, &request, &timestamp(NOW));
    let ceiling = facts.permit.as_mut().unwrap().ceiling.as_mut().unwrap();
    let restrictions = ceiling.http_requests.as_option_mut().unwrap();
    restrictions.rules[0].path_prefix = "/v1/responses".into();
    assert!(!workload::valid_model_permit_ceiling(Some(ceiling)));
    let restrictions = ceiling.http_requests.as_option_mut().unwrap();
    restrictions.rules.truncate(1);
    let approved = restrictions.clone();
    assert_eq!(decide(&facts), Err(WorkloadGrantError::ReleaseRuleInvalid));
    facts.release.model.as_mut().unwrap().restrictions = approved;
    let terms = decide(&facts).unwrap();
    assert!(workload::valid_model_grant_terms(&terms));
    assert_eq!(
        terms.authority_ceiling.http_requests.rules[0].path_prefix,
        "/v1/responses"
    );
    let ceiling = facts.permit.as_mut().unwrap().ceiling.as_mut().unwrap();
    ceiling.http_requests.as_option_mut().unwrap().rules[0].path_prefix = "/v1/responses/extra".into();
    assert!(!workload::valid_model_permit_ceiling(Some(ceiling)));
}

#[test]
fn inference_requires_exact_live_owner_authority_oauth_bearer_and_release_paths() {
    let (facts, caller, request) = model_workload();
    let decide =
        |facts: &WorkloadGrantFacts| workload::decide_workload_grant(facts, &caller, &request, &timestamp(NOW));
    let terms = decide(&facts).unwrap();
    assert!(workload::valid_model_grant_terms(&terms));
    assert_eq!(terms.authority_ceiling.http_requests.rules.len(), 2);
    assert_eq!(
        workload::decide_file_import_grant(&facts, &caller, &request, &timestamp(NOW)),
        Err(WorkloadGrantError::WrongPurpose)
    );
    let mut wrong = facts.clone();
    wrong.permit.as_mut().unwrap().grantor = None;
    assert_eq!(decide(&wrong), Err(WorkloadGrantError::PermitOwnerMismatch));
    wrong = facts.clone();
    wrong.owner = workload_facts().owner;
    assert_eq!(decide(&wrong), Err(WorkloadGrantError::PermitOwnerMismatch));
    wrong = facts.clone();
    wrong.release.model.as_mut().unwrap().injection.placement =
        Some(catalog::credential_injection::Placement::Basic(Box::default()));
    assert_eq!(decide(&wrong), Err(WorkloadGrantError::BindingMismatch));
    wrong = facts.clone();
    wrong.release.model.as_mut().unwrap().role.authentication_method = catalog::AuthenticationMethod::ApiKey.into();
    assert_eq!(decide(&wrong), Err(WorkloadGrantError::BindingMismatch));
    wrong = facts.clone();
    wrong.release.model.as_mut().unwrap().restrictions.rules.truncate(1);
    assert_eq!(decide(&wrong), Err(WorkloadGrantError::ReleaseRuleInvalid));
    wrong
        .permit
        .as_mut()
        .unwrap()
        .ceiling
        .as_mut()
        .unwrap()
        .http_requests
        .as_option_mut()
        .unwrap()
        .rules
        .truncate(1);
    assert_eq!(decide(&wrong).unwrap().authority_ceiling.http_requests.rules.len(), 1);
    wrong = facts.clone();
    wrong
        .permit
        .as_mut()
        .unwrap()
        .purposes
        .push(WorkloadPurpose::FileImport);
    assert_eq!(decide(&wrong), Err(WorkloadGrantError::PermitPurposeMissing));
    let mut foreign = caller.clone();
    foreign.principal.project = "other".to_owned();
    wrong = facts.clone();
    wrong.workload_project = foreign.principal.project.clone();
    assert_eq!(
        workload::decide_workload_grant(&wrong, &foreign, &request, &timestamp(NOW)),
        Err(WorkloadGrantError::RegistrationProjectMismatch)
    );
    let mut malformed = terms.clone();
    malformed
        .authority_ceiling
        .as_option_mut()
        .unwrap()
        .http_requests
        .as_option_mut()
        .unwrap()
        .rules[0]
        .path_prefix = "/v1/messages/extra".to_owned();
    assert!(!workload::valid_model_grant_terms(&malformed));
    assert!(validate_terms(&malformed, &custody_parent()).is_err());
    malformed = terms;
    malformed
        .authority_ceiling
        .as_option_mut()
        .unwrap()
        .http_requests
        .as_option_mut()
        .unwrap()
        .rules[0]
        .methods
        .push(types::HttpMethod::Get.into());
    assert!(!workload::valid_model_grant_terms(&malformed));
}

#[tokio::test]
async fn inference_grants_replay_and_recheck_the_same_holder_and_authority_at_renewal() {
    let (_server, writer, js, events, snapshots) = fixture(
        Arc::new(StaticAuthority(authority())),
        Arc::new(TestClock::new(timestamp(NOW))),
        Duration::from_secs(60),
    )
    .await;
    let (mut facts, caller, request) = model_workload();
    let writer = writer.with_workload_authority(Arc::new(StaticWorkloadAuthority(facts.clone())));
    let scope = workload_scope();
    let grant_id = request.grant_id.clone();
    let command = WorkloadGrantCommand {
        grant_id: grant_id.clone(),
    };
    let prepared = writer
        .prepare_workload(&scope, &caller, command_id(21), &request)
        .await
        .unwrap();
    assert_eq!(
        writer
            .prepare_workload(&scope, &caller, command_id(21), &request)
            .await
            .unwrap(),
        prepared
    );
    let active = writer
        .activate_workload(&scope, &caller, command_id(22), &command, prepared.stream_revision)
        .await
        .unwrap();
    let renewal = WorkloadGrantRenewal {
        grant_id: grant_id.clone(),
        expires_at: timestamp(NOW + 120),
    };
    let mut other = caller.clone();
    other.confirmation_key_thumbprint = digest(8);
    assert!(matches!(
        writer
            .renew_workload(&scope, &other, command_id(23), &renewal, active.stream_revision)
            .await,
        Err(ConnectionGrantWriteError::Workload(WorkloadGrantError::CallerMismatch))
    ));
    let renewed = writer
        .renew_workload(&scope, &caller, command_id(24), &renewal, active.stream_revision)
        .await
        .unwrap();
    facts.permit.as_mut().unwrap().rule_ref.stream_revision += 1;
    let writer = writer.with_workload_authority(Arc::new(StaticWorkloadAuthority(facts)));
    let next = WorkloadGrantRenewal {
        grant_id: grant_id.clone(),
        expires_at: timestamp(NOW + 180),
    };
    assert!(matches!(
        writer
            .renew_workload(&scope, &caller, command_id(25), &next, renewed.stream_revision)
            .await,
        Err(ConnectionGrantWriteError::Workload(
            WorkloadGrantError::RenewalChangedTerms
        ))
    ));
    let reader = ConnectionGrantReader::new(js, events, snapshots, PREFIX).unwrap();
    let read = reader.load(&custody_parent(), &grant_id.value).await.unwrap();
    let grant = read.present().unwrap();
    assert_eq!(
        grant.lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Activated)
    );
    assert!(workload::valid_model_grant_terms(&grant.terms));
    assert_eq!(grant.terms.expires_at.as_option(), Some(&timestamp(NOW + 120)));
}
