use async_nats::jetstream::{self, kv};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventEncode, EventType, Headers};
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::wire::agent::__buffa::oneof::agent_event::Event as RegistryChange;
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionStreamId, provision_agent_revision_history_stream,
    wire::agent,
};

async fn record_agent(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    previous: u64,
    change: RegistryChange,
) {
    let subject = StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new("sol").unwrap())).unwrap();
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    append_stream(
        js,
        subject,
        Some(previous),
        &[Event {
            id: format!("{:032x}", previous + 1).parse().unwrap(),
            r#type: event.event_type().unwrap().to_owned(),
            content: event.encode().unwrap(),
            headers: Headers::empty(),
        }],
    )
    .await
    .unwrap();
}

async fn provision_sol(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig) {
    provision_agent_revision_history_stream(js, registry).await.unwrap();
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
    .await;
}

pub(super) async fn provision(
    js: &async_nats::jetstream::Context,
    tenant: &str,
    person: &str,
    member: &str,
) -> (async_nats::jetstream::kv::Store, String) {
    let registry = AgentRevisionHistoryConfig::new("REGISTRY", "fixture.registry", 1).unwrap();
    provision_sol(js, &registry).await;
    js.create_key_value(kv::Config {
        bucket: "TEAM_SESSIONS".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let hierarchy = js
        .create_key_value(kv::Config {
            bucket: "RESOURCE_HIERARCHY".into(),
            history: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    hierarchy
        .put(
            format!("projects.{}.{}", hex::encode(tenant), hex::encode("shop")),
            "live".into(),
        )
        .await
        .unwrap();
    hierarchy
        .put(
            format!("agents.{}.{}", hex::encode(tenant), hex::encode("sol")),
            "shop".into(),
        )
        .await
        .unwrap();
    let roles = js
        .create_key_value(kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.into(),
            history: 5,
            ..Default::default()
        })
        .await
        .unwrap();
    let key = membership_key_for("shop", person);
    roles
        .put(membership_key_for("shop", member), ProjectRole::Member.as_str().into())
        .await
        .unwrap();
    roles
        .put(&key, ProjectRole::Administrator.as_str().into())
        .await
        .unwrap();
    (roles, key)
}
