mod support;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use async_nats::{Client, Message, jetstream};
use buffa::{Message as ProtoMessage, MessageField};
use futures::StreamExt;
use grpc_nats_micro::constants::HEADER_ERROR_CODE;
use support::{Broker, TestResult};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventEncode, EventType, Headers};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::wire::agent::__buffa::oneof::agent_event::Event as RegistryChange;
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionReader, AgentRevisionStreamId,
    provision_agent_revision_history_stream, wire::agent,
};
use trogon_team_nats::{
    LiveTeamHierarchy, ProjectAgentDirectory, ProjectTeamPolicy, TeamJetStreamStore, TeamStoreConfig,
};
use trogon_team_rpc::serve_team_rpc;
use trogon_team_service::TeamService;
use trogonai_proto::teams::{
    AddMemberRequest, AddMemberResponse, AgentId, CreateTeamRequest, CreateTeamResponse, GetTeamRequest,
    GetTeamResponse, ProjectId, RemoveMemberRequest, RemoveMemberResponse, TeamId, TenantId,
};

async fn register(client: &Client, registry: &AgentRevisionHistoryConfig) -> TestResult<async_nats::service::Service> {
    let js = jetstream::new(client.clone());
    let tenant = TenantId { value: "demo".into() };
    let project = ProjectId { value: "shop".into() };
    let hierarchy = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
    let policy = ProjectTeamPolicy::open(tenant.clone(), &js, hierarchy).await?;
    let reader = AgentRevisionReader::open(js.clone(), registry.clone()).await?;
    let directory = ProjectAgentDirectory::new(tenant.clone(), project, reader)?;
    let config = TeamStoreConfig::new(tenant.clone(), NonZeroU32::new(1_048_576).ok_or("budget")?)?;
    let store = TeamJetStreamStore::open(js.clone(), &config).await?;
    let registration = serve_team_rpc(client, tenant, Arc::new(TeamService::new(store, policy, directory))).await?;
    // Wait for the broker to process the subscriptions before a second connection publishes.
    js.query_account().await?;
    Ok(registration)
}

async fn request(client: &Client, actor: &str, method: &str, body: &impl ProtoMessage) -> TestResult<Message> {
    let reply = format!("_INBOX.demo.person.{actor}.conn.response");
    let mut replies = client.subscribe(reply.clone()).await?;
    client
        .publish_with_reply(
            format!("demo.teams.v1.person.{actor}.TeamService.{method}"),
            reply,
            body.encode_to_vec().into(),
        )
        .await?;
    let message = tokio::time::timeout(Duration::from_secs(10), replies.next())
        .await?
        .ok_or("missing response")?;
    replies.unsubscribe().await?;
    assert_eq!(message.status, None, "unexpected broker response to {method}");
    Ok(message)
}

fn error_code(reply: &Message) -> Option<&str> {
    reply
        .headers
        .as_ref()?
        .get(HEADER_ERROR_CODE)
        .map(|value| value.as_str())
}

fn get() -> GetTeamRequest {
    GetTeamRequest {
        project_id: MessageField::some(ProjectId { value: "shop".into() }),
        team_id: MessageField::some(TeamId {
            value: Some("checkout".into()),
        }),
    }
}

async fn record_agent(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    previous: u64,
    change: RegistryChange,
) -> TestResult {
    let subject = StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new("sol")?))?;
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    append_stream(
        js,
        subject,
        Some(previous),
        &[Event {
            id: format!("{:032x}", previous + 1).parse()?,
            r#type: event.event_type()?.to_owned(),
            content: event.encode()?,
            headers: Headers::empty(),
        }],
    )
    .await?;
    Ok(())
}

async fn provision_agent(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig) -> TestResult {
    provision_agent_revision_history_stream(js, registry).await?;
    record_agent(
        js,
        registry,
        0,
        RegistryChange::AgentProvisioned(Box::new(agent::AgentProvisioned {
            agent_id: "sol".into(),
            parent: "shop".into(),
            revision: 1,
            configuration_ref: agent::AgentConfigurationRef {
                configuration_digest: agent::Digest {
                    algorithm: "sha256".into(),
                    value: vec![1; 32],
                }
                .into(),
            }
            .into(),
            public_identity_key: agent::Ed25519PublicJwk { x: "A".repeat(43) }.into(),
            ..Default::default()
        })),
    )
    .await
}

#[tokio::test]
async fn authenticated_clients_recover_checkout_and_lose_access_on_revocation() -> TestResult {
    let broker = Broker::start().await;
    broker.assert_impersonation_denied().await?;
    let service = broker.service().await?;
    let js = jetstream::new(broker.service().await?);
    let registry = AgentRevisionHistoryConfig::new("TEAM_AGENT_REGISTRY", "fixture.team.registry", 1)?;
    provision_agent(&js, &registry).await?;
    let placements = js
        .create_key_value(jetstream::kv::Config {
            bucket: "RESOURCE_HIERARCHY".into(),
            ..Default::default()
        })
        .await?;
    placements.put("projects.64656d6f.73686f70", "live".into()).await?;
    let sol = "agents.64656d6f.736f6c";
    placements.put(sol, "other".into()).await?;
    let roles = js
        .create_key_value(jetstream::kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let admin_key = membership_key_for("shop", "quinn");
    let reader_key = membership_key_for("shop", "remy");
    roles
        .put(&admin_key, ProjectRole::Administrator.as_str().into())
        .await?;
    roles.put(&reader_key, ProjectRole::Member.as_str().into()).await?;

    let (quinn, _errors) = broker.quinn().await?;
    let registration = register(&service, &registry).await?;
    let create = CreateTeamRequest {
        project_id: get().project_id,
        team_id: get().team_id,
    };
    let reply = request(&quinn, "quinn", "CreateTeam", &create).await?;
    assert_eq!(error_code(&reply), None);
    assert_eq!(
        CreateTeamResponse::decode_from_slice(&reply.payload)?.team.revision,
        Some(1)
    );

    assert_eq!(
        error_code(&request(&quinn, "quinn", "CreateTeam", &create).await?),
        Some("6")
    );
    let mut add = AddMemberRequest {
        project_id: get().project_id,
        team_id: get().team_id,
        agent_id: MessageField::some(AgentId { value: "sol".into() }),
        expected_revision: Some(1),
    };
    assert_eq!(
        error_code(&request(&quinn, "quinn", "AddMember", &add).await?),
        Some("7")
    );
    placements.put(sol, "shop".into()).await?;
    let reply = request(&quinn, "quinn", "AddMember", &add).await?;
    assert_eq!(error_code(&reply), None);
    let team = AddMemberResponse::decode_from_slice(&reply.payload)?.team;
    assert_eq!(team.member_ids, [AgentId { value: "sol".into() }]);
    assert_eq!(team.revision, Some(2));
    assert_eq!(team.scope.tenant_id.value, "demo");
    assert_eq!(
        error_code(&request(&quinn, "quinn", "AddMember", &add).await?),
        Some("10")
    );
    let (remy, _errors) = broker.remy().await?;
    let reply = request(&remy, "remy", "GetTeam", &get()).await?;
    assert_eq!(GetTeamResponse::decode_from_slice(&reply.payload)?.team, team);

    registration.stop().await?;
    service.drain().await?;
    let replacement = broker.service().await?;
    let restarted = register(&replacement, &registry).await?;
    let reply = request(&remy, "remy", "GetTeam", &get()).await?;
    assert_eq!(error_code(&reply), None);
    assert_eq!(GetTeamResponse::decode_from_slice(&reply.payload)?.team, team);

    placements.delete("projects.64656d6f.73686f70").await?;
    assert_eq!(error_code(&request(&remy, "remy", "GetTeam", &get()).await?), Some("7"));
    placements.put("projects.64656d6f.73686f70", "live".into()).await?;
    roles.delete(&reader_key).await?;
    assert_eq!(error_code(&request(&remy, "remy", "GetTeam", &get()).await?), Some("7"));
    record_agent(
        &js,
        &registry,
        1,
        RegistryChange::AgentArchived(Box::new(agent::AgentArchived { agent_id: "sol".into() })),
    )
    .await?;
    let remove = RemoveMemberRequest {
        project_id: get().project_id,
        team_id: get().team_id,
        agent_id: add.agent_id.clone(),
        expected_revision: team.revision,
    };
    roles.put(&admin_key, ProjectRole::Member.as_str().into()).await?;
    assert_eq!(
        error_code(&request(&quinn, "quinn", "RemoveMember", &remove).await?),
        Some("7")
    );
    roles
        .put(&admin_key, ProjectRole::Administrator.as_str().into())
        .await?;
    let reply = request(&quinn, "quinn", "RemoveMember", &remove).await?;
    assert_eq!(error_code(&reply), None);
    let removed = RemoveMemberResponse::decode_from_slice(&reply.payload)?.team;
    assert_eq!(removed.revision, Some(3));
    assert!(removed.member_ids.is_empty());
    add.expected_revision = removed.revision;
    assert_eq!(
        error_code(&request(&quinn, "quinn", "AddMember", &add).await?),
        Some("9")
    );
    let reply = request(&quinn, "quinn", "GetTeam", &get()).await?;
    assert_eq!(GetTeamResponse::decode_from_slice(&reply.payload)?.team, removed);
    restarted.stop().await?;
    Ok(())
}
