#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;

use async_nats::jetstream::{self, kv};
use buffa::MessageField;
use trogon_connector_control::connection_permissions::{ConnectionPermissionReadError, ConnectionPermissionReader};
use trogon_connector_control::connection_permissions_writer::{
    AuthorityDecision, ConnectionOwnerAdministration, ConnectionOwnerFacts, ConnectionOwnerReader,
    ConnectionPermissionAuthorities, ConnectionPermissionWriteError, ConnectionPermissionWriter,
    ConnectionScopeAdministration, OwnerAdministrationOperation, PolicySubjectBinding, PolicySubjectBindingAuthority,
};
use trogon_decider_runtime::CommandId;
use trogon_identity_types::{PrincipalId as IdentityPrincipalId, SubjectPrincipalId};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{self as types, ConnectionUseMode};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicySubject, policy_subject};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::v1alpha1 as v1;

const PREFIX: &str = "policy.permissions";

#[derive(Clone)]
struct SubjectAuthority(AuthorityDecision);

#[async_trait::async_trait]
impl PolicySubjectBindingAuthority for SubjectAuthority {
    type Error = Infallible;

    async fn authorize_bind(
        &self,
        _actor: &trogon_connector_control::admin::AdminContext,
        subject: &PolicySubject,
    ) -> Result<PolicySubjectBinding, Self::Error> {
        Ok(PolicySubjectBinding {
            subject: subject.clone(),
            decision: self.0,
        })
    }
}

#[derive(Clone)]
struct Owners(Vec<ConnectionOwnerFacts>);

#[async_trait::async_trait]
impl ConnectionOwnerReader for Owners {
    type Error = Infallible;

    async fn load_owner(
        &self,
        connection_id: &types::ConnectionId,
    ) -> Result<Option<ConnectionOwnerFacts>, Self::Error> {
        Ok(self
            .0
            .iter()
            .find(|facts| &facts.connection_id == connection_id)
            .cloned())
    }
}

#[derive(Clone)]
struct OwnerAdministration(AuthorityDecision);

#[async_trait::async_trait]
impl ConnectionOwnerAdministration for OwnerAdministration {
    type Error = Infallible;

    async fn authorize_owner(
        &self,
        _actor: &trogon_connector_control::admin::AdminContext,
        _authority: &trogon_connector_control::connection_control::ConnectionAuthority,
        _operation: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error> {
        Ok(self.0)
    }
}

#[derive(Clone)]
struct ScopeAdministration(AuthorityDecision);

#[async_trait::async_trait]
impl ConnectionScopeAdministration for ScopeAdministration {
    type Error = Infallible;

    async fn authorize_scope(
        &self,
        _actor: &trogon_connector_control::admin::AdminContext,
        _project_id: &ProjectId,
        _operation: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error> {
        Ok(self.0)
    }
}

type TestWriter = ConnectionPermissionWriter<SubjectAuthority, Owners, OwnerAdministration, ScopeAdministration>;

fn actor(principal: &str) -> trogon_connector_control::admin::AdminContext {
    trogon_connector_control::admin::AdminContext {
        namespace: trogon_connector_control::admin::AdminNamespace::Tenant("tenant-1".to_owned()),
        principal: principal.to_owned(),
    }
}

fn subject_token(principal: &str) -> String {
    let principal = IdentityPrincipalId::new(principal).expect("valid principal");
    SubjectPrincipalId::from(&principal).as_str().to_owned()
}

fn agent_subject(value: &str) -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::AgentId(Box::new(AgentId {
            value: value.to_owned(),
        }))),
    }
}

fn node_subject(value: &str) -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::Node(Box::new(NodeId {
            value: value.to_owned(),
        }))),
    }
}

fn workload_subject(role: WorkloadRole) -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::Workload(role.into())),
    }
}

fn parent(subject: &PolicySubject) -> v1::ConnectionPermissionParent {
    v1::ConnectionPermissionParent {
        subject: MessageField::some(subject.clone()),
    }
}

fn connection_id(value: &str) -> types::ConnectionId {
    types::ConnectionId {
        value: value.to_owned(),
    }
}

fn project_id(value: &str) -> ProjectId {
    ProjectId {
        value: value.to_owned(),
    }
}

fn project_parent(value: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: MessageField::some(project_id(value)),
    }
}

fn project_owner(project: &str) -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: MessageField::some(project_id(project)),
        }))),
    }
}

fn person_owner(principal: &str) -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: MessageField::some(types::PrincipalId {
                value: principal.to_owned(),
            }),
        }))),
    }
}

fn owner_facts(connection: &str, custody_project: &str, owner: types::ConnectionOwner) -> ConnectionOwnerFacts {
    ConnectionOwnerFacts {
        connection_id: connection_id(connection),
        authority: trogon_connector_control::connection_control::ConnectionAuthority {
            resource_parent: project_parent(custody_project),
            owner,
        },
    }
}

fn exact_target(connection: &str) -> v1::ConnectionTarget {
    v1::ConnectionTarget {
        target: Some(v1::connection_target::Target::ConnectionId(Box::new(connection_id(
            connection,
        )))),
    }
}

fn under_target(project: &str) -> v1::ConnectionTarget {
    v1::ConnectionTarget {
        target: Some(v1::connection_target::Target::Under(Box::new(v1::ConnectionsUnder {
            project_id: MessageField::some(project_id(project)),
        }))),
    }
}

fn policy(target: v1::ConnectionTarget) -> v1::ConnectionPermissionPolicy {
    v1::ConnectionPermissionPolicy {
        permitted: vec![v1::ConnectionPermit {
            target: MessageField::some(target),
            ..Default::default()
        }],
    }
}

fn initialize(subject: &PolicySubject, policy: v1::ConnectionPermissionPolicy) -> v1::InitializeConnectionPermission {
    v1::InitializeConnectionPermission {
        subject: MessageField::some(subject.clone()),
        policy: MessageField::some(policy),
        provisioning_id: Some("provisioning-1".to_owned()),
        resource_parent: MessageField::some(parent(subject)),
    }
}

fn set(subject: &PolicySubject, policy: v1::ConnectionPermissionPolicy) -> v1::SetConnectionPermission {
    v1::SetConnectionPermission {
        subject: MessageField::some(subject.clone()),
        policy: MessageField::some(policy),
        resource_parent: MessageField::some(parent(subject)),
    }
}

fn clear(subject: &PolicySubject) -> v1::ClearConnectionPermission {
    v1::ClearConnectionPermission {
        subject: MessageField::some(subject.clone()),
        resource_parent: MessageField::some(parent(subject)),
    }
}

async fn fixture() -> (
    JetStreamTestServer,
    jetstream::Context,
    jetstream::stream::Stream,
    kv::Store,
) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CONNECTION_PERMISSION_WRITES".to_owned(),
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
            bucket: "CONNECTION_PERMISSION_WRITE_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    (server, js, events, snapshots)
}

fn writer(
    js: jetstream::Context,
    events: jetstream::stream::Stream,
    snapshots: kv::Store,
    subject_authority: AuthorityDecision,
    owners: Vec<ConnectionOwnerFacts>,
    owner_administration: AuthorityDecision,
    scope_administration: AuthorityDecision,
) -> TestWriter {
    ConnectionPermissionWriter::new(
        js,
        events,
        snapshots,
        PREFIX,
        ConnectionPermissionAuthorities::new(
            SubjectAuthority(subject_authority),
            Owners(owners),
            OwnerAdministration(owner_administration),
            ScopeAdministration(scope_administration),
        ),
    )
    .expect("writer")
}

fn reader(
    js: jetstream::Context,
    events: jetstream::stream::Stream,
    snapshots: kv::Store,
) -> ConnectionPermissionReader {
    ConnectionPermissionReader::new(js, events, snapshots, PREFIX).expect("reader")
}

#[tokio::test]
async fn replacement_and_clear_are_visible_from_the_real_protected_reader() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js.clone(),
        events.clone(),
        snapshots.clone(),
        AuthorityDecision::Authorized,
        vec![
            owner_facts("connection-1", "project-1", project_owner("project-1")),
            owner_facts("connection-2", "project-1", project_owner("project-1")),
        ],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let reader = reader(js, events, snapshots);
    let subject = agent_subject("agent-1");

    let initialized_revision = writer
        .initialize(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&subject, policy(exact_target("connection-1"))),
        )
        .await
        .expect("initialize");
    let initialized = reader.load(&subject).await.expect("initialized read");
    assert_eq!(initialized.stream_revision, initialized_revision);
    assert_eq!(initialized.policy().map(|policy| policy.permitted.len()), Some(1));
    assert_eq!(
        initialized
            .initialized()
            .and_then(|state| state.provisioning_id.as_deref()),
        Some("provisioning-1")
    );

    let replacement = policy(exact_target("connection-2"));
    let replaced_revision = writer
        .set(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialized_revision,
            set(&subject, replacement.clone()),
        )
        .await
        .expect("replace");
    assert!(replaced_revision > initialized_revision);
    let replaced = reader.load(&subject).await.expect("replacement read");
    assert_eq!(replaced.stream_revision, replaced_revision);
    assert_eq!(replaced.policy(), Some(&replacement));
    assert_eq!(
        replaced
            .initialized()
            .and_then(|state| state.provisioning_id.as_deref()),
        Some("provisioning-1")
    );

    let cleared_revision = writer
        .clear(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            replaced_revision,
            clear(&subject),
        )
        .await
        .expect("clear");
    assert!(cleared_revision > replaced_revision);
    let cleared = reader.load(&subject).await.expect("clear read");
    assert_eq!(cleared.stream_revision, cleared_revision);
    assert!(cleared.initialized().is_some());
    assert!(cleared.policy().is_none());
    assert!(cleared.permits().is_empty());
    assert_eq!(
        cleared.initialized().and_then(|state| state.provisioning_id.as_deref()),
        Some("provisioning-1")
    );

    let restored_revision = writer
        .set(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            cleared_revision,
            set(&subject, policy(exact_target("connection-1"))),
        )
        .await
        .expect("restore after clear");
    assert!(restored_revision > cleared_revision);
    let restored = reader.load(&subject).await.expect("restored read");
    assert_eq!(restored.stream_revision, restored_revision);
    assert_eq!(restored.policy(), Some(&policy(exact_target("connection-1"))));
    assert_eq!(
        restored
            .initialized()
            .and_then(|state| state.provisioning_id.as_deref()),
        Some("provisioning-1")
    );
}

#[tokio::test]
async fn stable_command_retries_recover_the_exact_event_without_advancing_history() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js.clone(),
        events.clone(),
        snapshots.clone(),
        AuthorityDecision::Authorized,
        vec![
            owner_facts("connection-1", "project-1", project_owner("project-1")),
            owner_facts("connection-2", "project-1", project_owner("project-1")),
        ],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let reader = reader(js, events, snapshots);
    let subject = agent_subject("agent-1");
    let initialize_id = CommandId::new(uuid::Uuid::new_v4());
    let initialize_command = initialize(&subject, policy(exact_target("connection-1")));

    let initialized_revision = writer
        .initialize(&actor("operator-1"), initialize_id, initialize_command.clone())
        .await
        .expect("initialize");
    assert_eq!(
        writer
            .initialize(&actor("operator-1"), initialize_id, initialize_command)
            .await
            .expect("initialize retry"),
        initialized_revision
    );
    assert_eq!(
        reader.load(&subject).await.expect("read").stream_revision,
        initialized_revision
    );

    assert_eq!(
        writer
            .set(
                &actor("operator-1"),
                CommandId::new(uuid::Uuid::new_v4()),
                initialized_revision,
                set(&subject, policy(exact_target("connection-1")))
            )
            .await
            .expect("no-op set"),
        initialized_revision
    );
    assert_eq!(
        reader.load(&subject).await.expect("read").stream_revision,
        initialized_revision
    );

    let set_id = CommandId::new(uuid::Uuid::new_v4());
    let set_command = set(&subject, policy(exact_target("connection-2")));
    let replaced_revision = writer
        .set(&actor("operator-1"), set_id, initialized_revision, set_command.clone())
        .await
        .expect("replace");
    assert_eq!(
        writer
            .set(&actor("operator-1"), set_id, initialized_revision, set_command.clone())
            .await
            .expect("replace retry"),
        replaced_revision
    );

    let later_revision = writer
        .set(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            replaced_revision,
            set(&subject, policy(under_target("project-1"))),
        )
        .await
        .expect("later replacement");
    assert!(later_revision > replaced_revision);
    assert_eq!(
        writer
            .set(&actor("operator-1"), set_id, initialized_revision, set_command)
            .await
            .expect("original retry after a later replacement"),
        replaced_revision
    );
    assert_eq!(
        reader.load(&subject).await.expect("read").stream_revision,
        later_revision
    );

    let clear_id = CommandId::new(uuid::Uuid::new_v4());
    let clear_command = clear(&subject);
    let cleared_revision = writer
        .clear(&actor("operator-1"), clear_id, later_revision, clear_command.clone())
        .await
        .expect("clear");
    assert_eq!(
        writer
            .clear(&actor("operator-1"), clear_id, later_revision, clear_command)
            .await
            .expect("clear retry"),
        cleared_revision
    );
    assert_eq!(
        reader.load(&subject).await.expect("read").stream_revision,
        cleared_revision
    );
    assert_eq!(
        writer
            .clear(
                &actor("operator-1"),
                CommandId::new(uuid::Uuid::new_v4()),
                cleared_revision,
                clear(&subject),
            )
            .await
            .expect("already clear"),
        cleared_revision
    );

    let conflict = writer
        .set(
            &actor("operator-1"),
            set_id,
            initialized_revision,
            set(&subject, policy(exact_target("connection-1"))),
        )
        .await;
    assert!(matches!(conflict, Err(ConnectionPermissionWriteError::CommandConflict)));
}

#[tokio::test]
async fn stale_expected_revision_is_a_concurrency_conflict() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js,
        events,
        snapshots,
        AuthorityDecision::Authorized,
        vec![
            owner_facts("connection-1", "project-1", project_owner("project-1")),
            owner_facts("connection-2", "project-1", project_owner("project-1")),
        ],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let subject = agent_subject("agent-1");
    let initialized_revision = writer
        .initialize(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&subject, policy(exact_target("connection-1"))),
        )
        .await
        .expect("initialize");
    let replaced_revision = writer
        .set(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialized_revision,
            set(&subject, policy(exact_target("connection-2"))),
        )
        .await
        .expect("replace");

    let stale = writer
        .set(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialized_revision,
            set(&subject, policy(exact_target("connection-1"))),
        )
        .await;
    assert!(matches!(stale, Err(ConnectionPermissionWriteError::RevisionConflict)));
    assert!(replaced_revision > initialized_revision);
}

#[tokio::test]
async fn broad_custody_scope_cannot_be_used_for_personal_delegation() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js.clone(),
        events.clone(),
        snapshots.clone(),
        AuthorityDecision::Authorized,
        vec![
            owner_facts("connection-project", "project-1", project_owner("project-1")),
            owner_facts(
                "connection-personal",
                "project-1",
                person_owner("alice.smith@example.com"),
            ),
        ],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let subject = agent_subject("agent-1");
    let base_revision = writer
        .initialize(
            &actor("project-admin"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&subject, policy(exact_target("connection-project"))),
        )
        .await
        .expect("project permit");

    let denied = writer
        .initialize(
            &actor("project-admin"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&subject, policy(exact_target("connection-personal"))),
        )
        .await;
    assert!(matches!(
        denied,
        Err(ConnectionPermissionWriteError::PersonalDelegationNotInstallable)
    ));

    let under_subject = agent_subject("agent-under");
    let under_revision = writer
        .initialize(
            &actor("project-admin"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&under_subject, policy(under_target("project-1"))),
        )
        .await
        .expect("under permit uses scope authority");
    assert!(under_revision > 0);

    let owning_person = actor(&subject_token("alice.smith@example.com"));
    let denied_owner_initialize = writer
        .initialize(
            &owning_person,
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&subject, policy(exact_target("connection-personal"))),
        )
        .await;
    assert!(matches!(
        denied_owner_initialize,
        Err(ConnectionPermissionWriteError::PersonalDelegationNotInstallable)
    ));

    let personal_revision = writer
        .set(
            &owning_person,
            CommandId::new(uuid::Uuid::new_v4()),
            base_revision,
            set(&subject, policy(exact_target("connection-personal"))),
        )
        .await
        .expect("owner delegates");
    assert!(personal_revision > 0);

    let tenant_administrator = actor("tenant-admin");
    let cleared = writer
        .clear(
            &tenant_administrator,
            CommandId::new(uuid::Uuid::new_v4()),
            personal_revision,
            clear(&subject),
        )
        .await;
    assert!(cleared.is_ok(), "owner admin port may authorize tenant-admin removal");
}

#[tokio::test]
async fn personal_delegation_requires_agent_subject_and_never_token_issuance() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js,
        events,
        snapshots,
        AuthorityDecision::Authorized,
        vec![
            owner_facts("connection-project", "project-1", project_owner("project-1")),
            owner_facts("connection-personal", "project-1", person_owner("alice")),
        ],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );

    let node = node_subject("node-1");
    let node_base = writer
        .initialize(
            &actor(&subject_token("alice")),
            CommandId::new(uuid::Uuid::new_v4()),
            v1::InitializeConnectionPermission {
                provisioning_id: None,
                ..initialize(&node, policy(exact_target("connection-project")))
            },
        )
        .await
        .expect("node project permit");
    let node_result = writer
        .set(
            &actor(&subject_token("alice")),
            CommandId::new(uuid::Uuid::new_v4()),
            node_base,
            set(&node, policy(exact_target("connection-personal"))),
        )
        .await;
    assert!(
        matches!(
            node_result,
            Err(ConnectionPermissionWriteError::PersonalDelegationRequiresAgent)
        ),
        "{node_result:?}"
    );

    let agent = agent_subject("agent-1");
    let agent_base = writer
        .initialize(
            &actor(&subject_token("alice")),
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&agent, policy(exact_target("connection-project"))),
        )
        .await
        .expect("agent project permit");
    let mut token_policy = policy(exact_target("connection-personal"));
    token_policy.permitted[0].modes = vec![ConnectionUseMode::TokenIssuance.into()];
    let token_result = writer
        .set(
            &actor(&subject_token("alice")),
            CommandId::new(uuid::Uuid::new_v4()),
            agent_base,
            set(&agent, token_policy),
        )
        .await;
    assert!(
        matches!(
            token_result,
            Err(ConnectionPermissionWriteError::PersonalDelegationTokenIssuance)
        ),
        "{token_result:?}"
    );
}

#[tokio::test]
async fn personal_delegation_accepts_the_files_workload_subject() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js,
        events,
        snapshots,
        AuthorityDecision::Authorized,
        vec![
            owner_facts("connection-project", "project-1", project_owner("project-1")),
            owner_facts("connection-personal", "project-1", person_owner("alice")),
        ],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let subject = workload_subject(WorkloadRole::WORKLOAD_ROLE_FILES);
    let mut project_policy = policy(exact_target("connection-project"));
    project_policy.permitted[0].workload_purposes = vec![v1::WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT.into()];
    let base_revision = writer
        .initialize(
            &actor(&subject_token("alice")),
            CommandId::new(uuid::Uuid::new_v4()),
            v1::InitializeConnectionPermission {
                provisioning_id: None,
                ..initialize(&subject, project_policy)
            },
        )
        .await
        .expect("Files workload project permit");

    let mut personal_policy = policy(exact_target("connection-personal"));
    personal_policy.permitted[0].workload_purposes = vec![v1::WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT.into()];
    let personal_revision = writer
        .set(
            &actor(&subject_token("alice")),
            CommandId::new(uuid::Uuid::new_v4()),
            base_revision,
            set(&subject, personal_policy),
        )
        .await
        .expect("owner delegates to the Files workload");
    assert!(personal_revision > base_revision);
}

#[tokio::test]
async fn denied_subject_binding_writes_no_history() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js.clone(),
        events.clone(),
        snapshots.clone(),
        AuthorityDecision::Denied,
        vec![owner_facts("connection-1", "project-1", project_owner("project-1"))],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let reader = reader(js, events, snapshots);
    let subject = agent_subject("agent-1");

    let denied = writer
        .initialize(
            &actor("operator-1"),
            CommandId::new(uuid::Uuid::new_v4()),
            initialize(&subject, policy(exact_target("connection-1"))),
        )
        .await;
    assert!(matches!(
        denied,
        Err(ConnectionPermissionWriteError::PolicySubjectBindDenied)
    ));
    let read = reader.load(&subject).await;
    assert!(
        matches!(read, Err(ConnectionPermissionReadError::Read(_))) || read.is_ok_and(|read| read.stream_revision == 0)
    );
}

#[tokio::test]
async fn inference_permit_requires_the_owner_and_explicit_messages_routes() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js.clone(),
        events.clone(),
        snapshots.clone(),
        AuthorityDecision::Authorized,
        vec![owner_facts("personal", "project-1", person_owner("owner-1"))],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let subject = workload_subject(WorkloadRole::LlmGateway);
    let mut permit = policy(exact_target("personal"));
    permit.permitted[0].modes = vec![ConnectionUseMode::HttpProxy.into()];
    permit.permitted[0].workload_purposes = vec![v1::WorkloadPurpose::ModelInference.into()];
    permit.permitted[0].ceiling = MessageField::some(v1::ConnectionCeiling {
        connector_id: MessageField::some(types::ConnectorId {
            value: "messages".to_owned(),
        }),
        http_requests: MessageField::some(types::HttpRequestRestrictions {
            rules: vec![types::HttpRequestRule {
                host: MessageField::some(EgressHost {
                    host: "model.example.test".to_owned(),
                    port: 443,
                }),
                methods: vec![types::HttpMethod::Post.into()],
                path_prefix: "/v1/messages".to_owned(),
            }],
        }),
        ..Default::default()
    });
    let owner = actor(&subject_token("owner-1"));
    let command_id = || CommandId::new(uuid::Uuid::new_v4());
    let mut command = initialize(&subject, permit.clone());
    assert!(writer.initialize(&owner, command_id(), command.clone()).await.is_err());
    command.provisioning_id = None;
    assert!(matches!(
        writer
            .initialize(&actor("administrator"), command_id(), command.clone())
            .await,
        Err(ConnectionPermissionWriteError::PersonalDelegationRequiresOwner)
    ));
    let revision = writer.initialize(&owner, command_id(), command).await.unwrap();
    let mut wrong = permit.clone();
    wrong.permitted[0].workload_purposes = vec![v1::WorkloadPurpose::FileImport.into()];
    assert!(
        writer
            .set(&owner, command_id(), revision, set(&subject, wrong))
            .await
            .is_err()
    );
    let mut broad = permit.clone();
    broad.permitted[0]
        .ceiling
        .as_option_mut()
        .unwrap()
        .http_requests
        .as_option_mut()
        .unwrap()
        .rules[0]
        .path_prefix = "/v1".to_owned();
    assert!(
        writer
            .set(&owner, command_id(), revision, set(&subject, broad))
            .await
            .is_err()
    );
    let reader = reader(js, events, snapshots);
    let read = reader.load(&subject).await.unwrap();
    assert_eq!(read.stream_revision, revision);
    assert_eq!(read.policy(), Some(&permit));
}

#[tokio::test]
async fn first_personal_http_delegation_is_exclusive_and_requires_the_exact_owner_and_agent() {
    let (_server, js, events, snapshots) = fixture().await;
    let writer = writer(
        js.clone(),
        events.clone(),
        snapshots.clone(),
        AuthorityDecision::Authorized,
        vec![
            owner_facts("account", "project", person_owner("owner")),
            owner_facts("company", "project", project_owner("project")),
        ],
        AuthorityDecision::Authorized,
        AuthorityDecision::Authorized,
    );
    let subject = agent_subject("worker-a");
    let owner = actor(&subject_token("owner"));
    let id = || CommandId::new(uuid::Uuid::new_v4());
    let narrow = |target| {
        let mut permit = policy(target);
        permit.permitted[0].modes = vec![ConnectionUseMode::HttpProxy.into()];
        permit.permitted[0].ceiling = MessageField::some(v1::ConnectionCeiling {
            connector_id: MessageField::some(types::ConnectorId {
                value: "provider".into(),
            }),
            http_requests: MessageField::some(types::HttpRequestRestrictions {
                rules: vec![types::HttpRequestRule {
                    host: MessageField::some(EgressHost {
                        host: "models.example.test".into(),
                        port: 443,
                    }),
                    methods: vec![types::HttpMethod::Post.into()],
                    path_prefix: "/v1/responses".into(),
                }],
            }),
            ..Default::default()
        });
        permit
    };
    let permit = narrow(exact_target("account"));
    let command = set(&subject, permit.clone());
    assert!(
        writer
            .initialize(&owner, id(), initialize(&subject, permit.clone()))
            .await
            .is_err()
    );
    assert!(
        writer
            .delegate_personal_http(&actor("admin"), id(), command.clone())
            .await
            .is_err()
    );
    let mut token = permit.clone();
    token.permitted[0].modes = vec![ConnectionUseMode::TokenIssuance.into()];
    let mut broad = permit.clone();
    broad.permitted[0]
        .ceiling
        .get_or_insert_default()
        .http_requests
        .get_or_insert_default()
        .rules[0]
        .path_prefix = "/".into();
    let mut empty = permit.clone();
    empty.permitted[0]
        .ceiling
        .get_or_insert_default()
        .http_requests
        .get_or_insert_default()
        .rules[0]
        .methods
        .clear();
    for invalid in [
        set(&subject, broad),
        set(&subject, empty),
        set(&node_subject("node"), permit.clone()),
        set(&subject, narrow(under_target("project"))),
        set(&subject, narrow(exact_target("company"))),
        set(&subject, token),
        set(&subject, policy(exact_target("account"))),
    ] {
        assert!(writer.delegate_personal_http(&owner, id(), invalid).await.is_err());
    }
    let cmd = id();
    let revision = writer
        .delegate_personal_http(&owner, cmd, command.clone())
        .await
        .unwrap();
    assert_eq!(
        writer
            .delegate_personal_http(&owner, cmd, command.clone())
            .await
            .unwrap(),
        revision
    );
    assert!(
        writer
            .delegate_personal_http(&actor("admin"), cmd, command.clone())
            .await
            .is_err()
    );
    assert!(writer.delegate_personal_http(&owner, id(), command).await.is_err());
    let reader = ConnectionPermissionReader::new(js, events, snapshots, PREFIX).unwrap();
    assert_eq!(reader.load(&subject).await.unwrap().policy(), Some(&permit));
    writer.clear(&owner, id(), revision, clear(&subject)).await.unwrap();
    assert!(reader.load(&subject).await.unwrap().policy().is_none());
}
