use std::time::Duration;

use async_nats::jetstream::{self, kv, stream};
use buffa::{Message as _, MessageField, MessageName as _};
use trogon_agent_placement_domain::{AgentId as PlacementAgentId, PlacementStreamId, TenantId as PlacementTenantId};
use trogon_decider_nats::require_protected_history;
use trogon_decider_runtime::{
    AppendStreamRequest, Event as StreamEvent, EventId, Headers, StreamAppend, StreamWritePrecondition,
};
use trogon_nats::{
    NatsAuth,
    test_support::{JetStreamTestServer, TlsTestServer},
};
use trogon_team_service::TeamServiceError;
use trogonai_proto::hierarchy_agent_placements::{
    agents_v1alpha1, hierarchy_v1alpha1, projects_v1alpha1,
    v1alpha1::{AgentPlaced, AgentPlacementEvent},
};
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};
use uuid::Uuid;

use super::{AgentPlacementOwner, PlacementHistoryConfig, PlacementView};
use crate::constants::RESOURCE_HIERARCHY;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const EVENTS: &str = "AGENT_PLACEMENT_HISTORY";
const SNAPSHOTS: &str = "AGENT_PLACEMENT_SNAPSHOTS";
const PREFIX: &str = "agent-placement";
const LIVE: &[u8] = b"live";

fn tenant() -> TenantId {
    TenantId { value: "demo".into() }
}

fn project() -> ProjectId {
    ProjectId { value: "shop".into() }
}

fn other_project() -> ProjectId {
    ProjectId { value: "labs".into() }
}

fn agent() -> AgentId {
    AgentId { value: "sol".into() }
}

fn history_config() -> PlacementHistoryConfig {
    PlacementHistoryConfig {
        events_stream: EVENTS.into(),
        snapshots_bucket: SNAPSHOTS.into(),
        subject_prefix: PREFIX.into(),
    }
}

enum BrokerHold {
    Plain { _server: JetStreamTestServer },
    Tls { _server: TlsTestServer },
}

struct Fixture {
    _broker: BrokerHold,
    js: jetstream::Context,
    owner: AgentPlacementOwner,
    history: trogon_decider_nats::JetStreamStore<super::subjects::PlacementSubjects>,
    hierarchy: kv::Store,
}

impl Fixture {
    async fn open() -> TestResult<Self> {
        let broker = JetStreamTestServer::start_with_atomic_batches().await;
        let js = broker.jetstream().await;
        Self::build(BrokerHold::Plain { _server: broker }, js).await
    }

    async fn open_over_tls() -> TestResult<Self> {
        let server = TlsTestServer::start_with_configuration("jetstream {store_dir: \"/data\"}").await;
        let client = server
            .connect_options(NatsAuth::None)
            .await?
            .connect(server.address())
            .await?;
        assert!(client.server_info().tls_required);
        let js = jetstream::new(client);
        Self::build(BrokerHold::Tls { _server: server }, js).await
    }

    async fn build(_broker: BrokerHold, js: jetstream::Context) -> TestResult<Self> {
        provision_history(&js).await?;
        let hierarchy = js
            .create_key_value(kv::Config {
                bucket: RESOURCE_HIERARCHY.into(),
                history: 5,
                ..Default::default()
            })
            .await?;
        let owner = AgentPlacementOwner::open(&js, tenant(), history_config()).await?;
        let events = js.get_stream(EVENTS).await?;
        let snapshots = js.get_key_value(SNAPSHOTS).await?;
        let scope = trogon_decider_nats::SubjectScope::new(PREFIX)?;
        let history = trogon_decider_nats::JetStreamStore::builder(js.clone(), events, snapshots)
            .with_subject_resolver(super::subjects::PlacementSubjects {
                tenant: tenant().value,
                scope,
            });
        Ok(Self {
            _broker,
            js,
            owner,
            history,
            hierarchy,
        })
    }

    async fn mark_live(&self, project: &ProjectId) -> TestResult<u64> {
        let key = super::super::project_key(&tenant(), project);
        Ok(self.hierarchy.put(key, LIVE.into()).await?)
    }
}

async fn provision_history(js: &jetstream::Context) -> TestResult {
    let config = stream::Config {
        name: EVENTS.into(),
        subjects: vec![format!("{PREFIX}.>")],
        storage: stream::StorageType::File,
        persist_mode: Some(stream::PersistenceMode::Default),
        retention: stream::RetentionPolicy::Limits,
        discard: stream::DiscardPolicy::New,
        max_age: Duration::ZERO,
        deny_delete: true,
        deny_purge: true,
        allow_rollup: false,
        allow_atomic_publish: true,
        no_ack: false,
        sealed: false,
        allow_message_ttl: false,
        allow_message_counter: false,
        ..Default::default()
    };
    require_protected_history(&config)?;
    js.create_stream(config).await?;
    js.create_key_value(kv::Config {
        bucket: SNAPSHOTS.into(),
        ..Default::default()
    })
    .await?;
    Ok(())
}

fn stream_for(agent: &str) -> Result<PlacementStreamId, Box<dyn std::error::Error>> {
    Ok(PlacementStreamId::new(
        PlacementTenantId::parse(tenant().value)?,
        PlacementAgentId::parse(agent.to_owned())?,
    ))
}

fn placed_event(tenant_value: &str, agent_value: &str, project: &ProjectId) -> AgentPlacementEvent {
    AgentPlacementEvent {
        event: Some(
            AgentPlaced {
                tenant: MessageField::some(hierarchy_v1alpha1::NodeId {
                    value: tenant_value.into(),
                }),
                agent_id: MessageField::some(agents_v1alpha1::AgentId {
                    value: agent_value.into(),
                }),
                project_id: MessageField::some(projects_v1alpha1::ProjectId {
                    value: project.value.clone(),
                }),
            }
            .into(),
        ),
    }
}

async fn inject(
    history: &trogon_decider_nats::JetStreamStore<super::subjects::PlacementSubjects>,
    stream: &PlacementStreamId,
    event: AgentPlacementEvent,
    event_type: &str,
    content: Vec<u8>,
) -> TestResult {
    history
        .append_stream(AppendStreamRequest {
            stream_id: stream,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![StreamEvent {
                id: EventId::new(Uuid::now_v7()),
                r#type: event_type.to_owned(),
                content: if content.is_empty() {
                    event.encode_to_vec()
                } else {
                    content
                },
                headers: Headers::empty(),
            }],
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn place_move_remove_over_tls_with_live_project_authority() -> TestResult {
    let fixture = Fixture::open_over_tls().await?;
    assert_eq!(
        fixture.owner.place(&agent(), &project(), None).await,
        Err(TeamServiceError::Denied)
    );
    fixture.mark_live(&project()).await?;
    fixture.mark_live(&other_project()).await?;

    let placed = fixture.owner.place(&agent(), &project(), None).await?;
    assert_eq!(
        placed,
        PlacementView {
            tenant: tenant(),
            agent: agent(),
            project: Some(project()),
            revision: Some(1),
        }
    );
    assert_eq!(fixture.owner.get(&agent()).await?, placed);
    let records = trogon_decider_nats::read_stream_range(fixture.history.events_stream(), 1, 1).await?;
    let [record] = records.as_slice() else {
        return Err("missing placement record".into());
    };
    let headers = &record.event.headers;
    assert_eq!(headers.get_str("actor-kind"), Some("service"));
    assert_eq!(headers.get_str("actor-id"), Some("hierarchy-agent-placement"));
    let command = headers
        .get_str("command-id")
        .ok_or("missing id")?
        .parse::<trogon_decider_runtime::CommandId>()?;
    assert_eq!(record.event.id, command.event_id(0));
    for key in ["issued-at-ms", "produced-at-ms", "occurred-at-ms"] {
        assert!(headers.get_str(key).ok_or("missing timestamp")?.parse::<u64>()? > 0);
    }
    assert_eq!(
        fixture.owner.place(&agent(), &other_project(), None).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.owner.place(&agent(), &other_project(), Some(1)).await,
        Err(TeamServiceError::Denied)
    );

    let moved = fixture
        .owner
        .move_agent(&agent(), &project(), &other_project(), 1)
        .await?;
    assert_eq!(moved.project, Some(other_project()));
    assert_eq!(moved.revision, Some(2));

    let confirmed = fixture
        .owner
        .move_agent(&agent(), &other_project(), &other_project(), 2)
        .await?;
    assert_eq!(confirmed, moved);

    let removed = fixture.owner.remove(&agent(), &other_project(), 2).await?;
    assert_eq!(removed.project, None);
    assert_eq!(removed.revision, Some(3));
    let missing = fixture.owner.remove(&agent(), &other_project(), 3).await?;
    assert_eq!(missing.project, None);
    assert_eq!(missing.revision, Some(3));
    Ok(())
}

#[tokio::test]
async fn stale_writers_and_foreign_or_malformed_history_are_refused() -> TestResult {
    let fixture = Fixture::open().await?;
    fixture.mark_live(&project()).await?;
    fixture.mark_live(&other_project()).await?;
    let placed = fixture.owner.place(&agent(), &project(), None).await?;
    let revision = placed.revision.ok_or("placed revision")?;

    let moving = agent();
    let source = project();
    let destination = other_project();
    let results = tokio::join!(
        fixture.owner.move_agent(&moving, &source, &destination, revision),
        fixture.owner.move_agent(&moving, &source, &destination, revision),
    );
    match results {
        (Ok(view), Err(TeamServiceError::Conflict)) | (Err(TeamServiceError::Conflict), Ok(view)) => {
            assert_eq!(view.project, Some(other_project()));
            assert!(view.revision.is_some_and(|next| next > revision));
        }
        other => return Err(format!("expected exactly one accepted move, got {other:?}").into()),
    }

    let foreign_agent = AgentId { value: "kit".into() };
    inject(
        &fixture.history,
        &stream_for("kit")?,
        placed_event("elsewhere", "kit", &project()),
        AgentPlacementEvent::FULL_NAME,
        Vec::new(),
    )
    .await?;
    assert_eq!(
        fixture.owner.get(&foreign_agent).await,
        Err(TeamServiceError::InvalidHistory)
    );

    inject(
        &fixture.history,
        &stream_for("nova")?,
        AgentPlacementEvent::default(),
        "not.a.placement.event",
        b"garbage".to_vec(),
    )
    .await?;
    assert_eq!(
        fixture.owner.get(&AgentId { value: "nova".into() }).await,
        Err(TeamServiceError::InvalidHistory)
    );

    assert_eq!(
        fixture
            .owner
            .move_agent(&agent(), &project(), &other_project(), revision)
            .await,
        Err(TeamServiceError::Conflict)
    );
    Ok(())
}

#[tokio::test]
async fn place_fails_when_project_closes_between_observation_and_write() -> TestResult {
    let fixture = Fixture::open().await?;
    let _live = fixture.mark_live(&project()).await?;
    let gate = fixture.owner.arm_after_observation();
    let placing = agent();
    let destination = project();

    let (placed, closed) = tokio::join!(fixture.owner.place(&placing, &destination, None), async {
        tokio::time::timeout(Duration::from_secs(5), gate.wait_until_entered())
            .await
            .map_err(|_| "place never reached the observation gate")?;
        let key = super::super::project_key(&tenant(), &destination);
        let closed = fixture.hierarchy.delete(&key).await;
        gate.release();
        Ok::<_, Box<dyn std::error::Error>>(closed?)
    });
    closed?;
    assert_eq!(placed, Err(TeamServiceError::Conflict));
    Ok(())
}

#[tokio::test]
async fn open_refuses_missing_live_authority_and_unsafe_history() -> TestResult {
    let fixture = Fixture::open().await?;
    let foreign = AgentPlacementOwner::open(
        &fixture.js,
        TenantId {
            value: "elsewhere".into(),
        },
        history_config(),
    )
    .await?;
    fixture.mark_live(&project()).await?;
    assert_eq!(
        foreign.place(&agent(), &project(), None).await,
        Err(TeamServiceError::Denied)
    );

    fixture.js.delete_stream(EVENTS).await?;
    let config = stream::Config {
        name: EVENTS.into(),
        subjects: vec![format!("{PREFIX}.>")],
        storage: stream::StorageType::File,
        retention: stream::RetentionPolicy::Limits,
        discard: stream::DiscardPolicy::Old,
        deny_delete: false,
        deny_purge: false,
        allow_atomic_publish: true,
        ..Default::default()
    };
    fixture.js.create_stream(config).await?;
    assert_eq!(
        AgentPlacementOwner::open(&fixture.js, tenant(), history_config())
            .await
            .map(|_| ()),
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn aba_and_stale_remove_replace_require_exact_revisions() -> TestResult {
    let fixture = Fixture::open().await?;
    fixture.mark_live(&project()).await?;
    fixture.mark_live(&other_project()).await?;

    assert_eq!(
        fixture.owner.place(&agent(), &project(), Some(0)).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture
            .owner
            .move_agent(&agent(), &project(), &other_project(), 0)
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.owner.remove(&agent(), &project(), 0).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.owner.remove(&agent(), &project(), 1).await,
        Err(TeamServiceError::Conflict)
    );

    let placed = fixture.owner.place(&agent(), &project(), None).await?;
    let moved = fixture
        .owner
        .move_agent(&agent(), &project(), &other_project(), 1)
        .await?;
    let back = fixture
        .owner
        .move_agent(&agent(), &other_project(), &project(), 2)
        .await?;
    assert_eq!(back.project, Some(project()));
    assert_eq!(back.revision, Some(3));
    assert_eq!(
        fixture
            .owner
            .move_agent(&agent(), &project(), &other_project(), 1)
            .await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture
            .owner
            .remove(&agent(), &project(), placed.revision.ok_or("placed revision")?)
            .await,
        Err(TeamServiceError::Conflict)
    );
    let confirmed = fixture.owner.move_agent(&agent(), &project(), &project(), 3).await?;
    assert_eq!(confirmed, back);
    assert_eq!(moved.revision, Some(2));

    let removed = fixture.owner.remove(&agent(), &project(), 3).await?;
    assert_eq!(removed.project, None);
    assert_eq!(removed.revision, Some(4));
    assert_eq!(
        fixture.owner.remove(&agent(), &project(), 3).await,
        Err(TeamServiceError::Conflict)
    );
    assert_eq!(
        fixture.owner.place(&agent(), &project(), None).await,
        Err(TeamServiceError::Conflict)
    );
    let replaced = fixture.owner.place(&agent(), &project(), Some(4)).await?;
    assert_eq!(replaced.project, Some(project()));
    assert_eq!(replaced.revision, Some(5));
    let confirm_removed = fixture.owner.remove(&agent(), &project(), 5).await?;
    assert_eq!(confirm_removed.revision, Some(6));
    let missing = fixture.owner.remove(&agent(), &project(), 6).await?;
    assert_eq!(missing.project, None);
    assert_eq!(missing.revision, Some(6));
    Ok(())
}

#[test]
fn history_limit_reserves_final_event_for_removal() {
    let limit = super::HISTORY_LIMIT.get();
    assert_eq!(super::require_history_room(limit - 2, super::REMOVAL_RESERVE), Ok(()));
    assert_eq!(
        super::require_history_room(limit - 1, super::REMOVAL_RESERVE),
        Err(TeamServiceError::HistoryLimit)
    );
    assert_eq!(super::require_history_room(limit - 1, 0), Ok(()));
    assert_eq!(
        super::require_history_room(limit, 0),
        Err(TeamServiceError::HistoryLimit)
    );
}
