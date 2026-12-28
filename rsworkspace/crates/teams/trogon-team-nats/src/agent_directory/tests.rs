use async_nats::jetstream;
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventEncode, EventType, Headers};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_session_plan::wire::agent::__buffa::oneof::agent_event::Event as RegistryChange;
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionReader, AgentRevisionStreamId,
    provision_agent_revision_history_stream, wire::agent,
};
use trogon_team_service::{AgentDirectory, TeamServiceError};
use trogonai_proto::teams::{AgentId, AgentLifecycle, ProjectId, TenantId};

use crate::ProjectAgentDirectory;

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn append(js: &jetstream::Context, subject: &StreamSubject, sequence: u64, change: RegistryChange) -> TestResult {
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    let envelope = Event {
        id: format!("{sequence:032x}").parse()?,
        r#type: event.event_type()?.to_owned(),
        content: event.encode()?,
        headers: Headers::empty(),
    };
    append_stream(js, subject.clone(), Some(sequence - 1), &[envelope]).await?;
    Ok(())
}

#[tokio::test]
async fn lifecycle_follows_registry_history_only_inside_the_trusted_binding() -> TestResult {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let config = AgentRevisionHistoryConfig::new("TEAM_AGENT_REGISTRY", "fixture.team.registry", 1)?;
    provision_agent_revision_history_stream(&js, &config).await?;
    let reader = AgentRevisionReader::open(js.clone(), config.clone()).await?;
    let tenant = TenantId { value: "tenant".into() };
    let project = ProjectId {
        value: "checkout".into(),
    };
    let agent = AgentId {
        value: "did:key:sol".into(),
    };
    let directory = ProjectAgentDirectory::new(tenant.clone(), project.clone(), reader)?;
    let subject = StreamSubject::new(config.subject_for(&AgentRevisionStreamId::new(&agent.value)?))?;

    assert_eq!(
        directory.lifecycle(&tenant, &project, &agent).await,
        Err(TeamServiceError::AgentUnavailable)
    );

    let provisioned = agent::AgentProvisioned {
        agent_id: agent.value.clone(),
        parent: project.value.clone(),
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
    };
    append(
        &js,
        &subject,
        1,
        RegistryChange::AgentProvisioned(Box::new(provisioned)),
    )
    .await?;
    assert_eq!(
        directory.lifecycle(&tenant, &project, &agent).await?,
        AgentLifecycle::Active
    );

    let archived = agent::AgentArchived {
        agent_id: agent.value.clone(),
    };
    append(&js, &subject, 2, RegistryChange::AgentArchived(Box::new(archived))).await?;
    assert_eq!(
        directory.lifecycle(&tenant, &project, &agent).await?,
        AgentLifecycle::Archived
    );

    js.delete_stream(config.stream_name()).await?;
    assert_eq!(
        directory.lifecycle(&tenant, &project, &agent).await,
        Err(TeamServiceError::Unavailable)
    );
    let other_tenant = TenantId { value: "other".into() };
    let other_project = ProjectId { value: "other".into() };
    assert_eq!(
        directory.lifecycle(&other_tenant, &project, &agent).await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        directory.lifecycle(&tenant, &other_project, &agent).await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}
