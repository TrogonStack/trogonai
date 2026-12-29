use std::num::NonZeroU32;

use buffa::MessageField;
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, Event, EventEncode, EventType, Headers, ReadStreamRequest,
    ReadStreamResponse, StreamAppend, StreamRead, StreamWritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{TeamError, TeamStreamId};
use trogon_team_nats::{TeamJetStreamStore, TeamStoreConfig};
use trogon_team_service::{ScopedTeamStore, TeamService, TeamServiceError as Error};
use trogonai_proto::teams::{AgentId, MemberAdded, MemberRemoved, TeamCreated, TeamEvent, TeamScope, TenantId};

use super::{Policy, Registry, TestResult, add, caller, create, get, remove, store_config};

#[tokio::test]
async fn same_add_member_recovers_once_after_disconnect_at_append() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = store_config(&admin)?;
    let connection = broker.client().await;
    let store = TeamJetStreamStore::open(async_nats::jetstream::new(connection.clone()), &config).await?;
    let service = TeamService::new(store.clone(), Policy, Registry::default());
    service.create_team(&admin, create()).await?;
    drop(service);

    // Load the real history and decide normally. Only the append loses access.
    let interrupted = TeamService::new(
        InterruptedAppend(store, Interruption::DisconnectBeforeWrite(connection)),
        Policy,
        Registry::default(),
    );
    let edit = add("sol", 1);
    assert_eq!(
        interrupted.add_member(&admin, edit.clone()).await,
        Err(Error::Unavailable)
    );
    assert_eq!(interrupted.get_team(&admin, get()).await, Err(Error::Unavailable));
    drop(interrupted);

    let js = broker.jetstream().await;
    let recovered = TeamService::new(
        TeamJetStreamStore::open(js.clone(), &config).await?,
        Policy,
        Registry::default(),
    );
    assert_eq!(recovered.get_team(&admin, get()).await?.team.revision, Some(1));
    let committed = recovered.add_member(&admin, edit.clone()).await?.team;
    assert_eq!(committed.revision, Some(2));
    assert_eq!(committed.member_ids, [AgentId { value: "sol".into() }]);
    let stream = js.get_stream(config.stream_name()).await?;
    assert_eq!(stream.get_info().await?.state.messages, 2);
    assert_eq!(
        recovered.add_member(&admin, edit).await,
        Err(Error::Membership(TeamError::StaleRevision))
    );
    assert_eq!(stream.get_info().await?.state.messages, 2);
    assert_eq!(recovered.get_team(&admin, get()).await?.team, committed);
    Ok(())
}

enum Interruption {
    DisconnectBeforeWrite(async_nats::Client),
    LoseAcknowledgment,
}

struct InterruptedAppend(TeamJetStreamStore, Interruption);

impl ScopedTeamStore for InterruptedAppend {
    fn tenant(&self) -> &TenantId {
        self.0.tenant()
    }
}

impl StreamRead<TeamStreamId> for InterruptedAppend {
    type Error = <TeamJetStreamStore as StreamRead<TeamStreamId>>::Error;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, TeamStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.0.read_stream(request).await
    }
}

impl StreamAppend<TeamStreamId> for InterruptedAppend {
    type Error = std::io::Error;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, TeamStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        if let Interruption::DisconnectBeforeWrite(client) = &self.1 {
            client.drain().await.map_err(std::io::Error::other)?;
            return self.0.append_stream(request).await.map_err(std::io::Error::other);
        }
        self.0.append_stream(request).await.map_err(std::io::Error::other)?;
        Err(std::io::ErrorKind::TimedOut.into())
    }
}

#[tokio::test]
async fn lost_removal_ack_never_restores_membership_or_removes_a_later_rejoin() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = store_config(&admin)?;
    let store = TeamJetStreamStore::open(broker.jetstream().await, &config).await?;
    let service = TeamService::new(store.clone(), Policy, Registry::default());
    service.create_team(&admin, create()).await?;
    service.add_member(&admin, add("sol", 1)).await?;
    drop(service);

    let interrupted = TeamService::new(
        InterruptedAppend(store, Interruption::LoseAcknowledgment),
        Policy,
        Registry::default(),
    );
    let edit = remove("sol", 2);
    assert_eq!(
        interrupted.remove_member(&admin, edit.clone()).await,
        Err(Error::Unavailable)
    );
    drop(interrupted);

    let reopened = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        Registry::default(),
    );
    let recovered = reopened.get_team(&admin, get()).await?.team;
    assert_eq!(recovered.revision, Some(3));
    assert!(recovered.member_ids.is_empty());
    let rejoined = reopened.add_member(&admin, add("sol", 3)).await?.team;
    assert_eq!(rejoined.revision, Some(4));
    assert_eq!(
        reopened.remove_member(&admin, edit).await,
        Err(Error::Membership(TeamError::StaleRevision))
    );
    assert_eq!(reopened.get_team(&admin, get()).await?.team, rejoined);
    Ok(())
}

#[tokio::test]
async fn full_history_refuses_the_next_edit_and_preserves_every_accepted_event() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = TeamStoreConfig::new(admin.tenant().clone(), NonZeroU32::new(4096).ok_or("budget")?)?;
    let js = broker.jetstream().await;
    let service = TeamService::new(
        TeamJetStreamStore::open(js.clone(), &config).await?,
        Policy,
        Registry::default(),
    );
    let mut accepted = service.create_team(&admin, create()).await?.team;
    let refused = loop {
        let revision = accepted.revision.ok_or("missing revision")?;
        assert!(revision < 64, "history capacity was not enforced");
        let edit = add(&format!("agent-{revision}"), revision);
        match service.add_member(&admin, edit.clone()).await {
            Ok(reply) => accepted = reply.team,
            Err(Error::Unavailable) => break edit,
            Err(other) => return Err(other.into()),
        }
    };
    assert!(!accepted.member_ids.is_empty());
    drop(service);
    let reopened = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        Registry::default(),
    );
    assert_eq!(reopened.get_team(&admin, get()).await?.team, accepted);
    assert_eq!(reopened.add_member(&admin, refused).await, Err(Error::Unavailable));
    let state = js.get_stream(config.stream_name()).await?.get_info().await?.state;
    assert_eq!(Some(state.messages), accepted.revision);
    assert_eq!(state.first_sequence, 1);
    assert!(state.bytes > 3072 && state.bytes <= 4096);
    assert_eq!(reopened.get_team(&admin, get()).await?.team, accepted);
    Ok(())
}

fn change(stream: &TeamStreamId, revision: u64, addition: Option<&str>) -> TestResult<Event> {
    let scope = MessageField::some(stream.scope().clone());
    let agent_id = MessageField::some(AgentId {
        value: addition.unwrap_or("sol").into(),
    });
    let event = TeamEvent {
        event: match revision {
            1 => TeamCreated {
                scope,
                revision: Some(1),
            }
            .into(),
            n if n.is_multiple_of(2) || addition.is_some() => MemberAdded {
                scope,
                revision: Some(n),
                agent_id,
            }
            .into(),
            n => MemberRemoved {
                scope,
                revision: Some(n),
                agent_id,
            }
            .into(),
        },
    };
    Ok(Event {
        id: format!("{revision:032x}").parse()?,
        r#type: event.event_type()?.to_owned(),
        content: event.encode()?,
        headers: Headers::empty(),
    })
}

async fn append_batches(
    store: &TeamJetStreamStore,
    stream: &TeamStreamId,
    through: u64,
    mut event_for: impl FnMut(u64) -> TestResult<Event>,
) -> TestResult {
    let mut precondition = StreamWritePrecondition::NoStream;
    for start in (1..=through).step_by(256) {
        let end = (start + 255).min(through);
        let events = (start..=end).map(&mut event_for).collect::<TestResult<Vec<_>>>()?;
        let result = store
            .append_stream(AppendStreamRequest {
                stream_id: stream,
                stream_write_precondition: precondition,
                events,
            })
            .await?;
        precondition = StreamWritePrecondition::At(result.stream_position);
    }
    Ok(())
}

#[tokio::test]
async fn last_removal_at_the_replay_limit_is_readable_after_restart() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = TeamStoreConfig::new(
        admin.tenant().clone(),
        NonZeroU32::new(32 * 1024 * 1024).ok_or("budget")?,
    )?;
    let store = TeamJetStreamStore::open(broker.jetstream().await, &config).await?;
    let query = get();
    let stream = TeamStreamId::try_from(TeamScope {
        tenant_id: MessageField::some(admin.tenant().clone()),
        project_id: query.project_id,
        team_id: query.team_id,
    })?;
    // Seed a valid alternating history in batches so only the boundary commands replay the full stream.
    let limit = 16_384;
    append_batches(&store, &stream, limit, |revision| change(&stream, revision, None)).await?;
    let service = TeamService::new(store, Policy, Registry::default());
    let removed = service.remove_member(&admin, remove("sol", limit)).await?.team;
    assert_eq!(removed.revision, Some(limit + 1));
    assert!(removed.member_ids.is_empty());
    drop(service);

    let history = TeamJetStreamStore::open(broker.jetstream().await, &config).await?;
    let reopened = TeamService::new(history.clone(), Policy, Registry::default());
    assert_eq!(reopened.get_team(&admin, get()).await?.team, removed);
    assert_eq!(
        reopened.add_member(&admin, add("sol", limit + 1)).await,
        Err(Error::HistoryLimit)
    );
    assert_eq!(reopened.get_team(&admin, get()).await?.team, removed);

    // A longer history from another writer must never yield a truncated roster.
    history
        .append_stream(AppendStreamRequest {
            stream_id: &stream,
            stream_write_precondition: StreamWritePrecondition::StreamExists,
            events: vec![change(&stream, limit + 2, None)?],
        })
        .await?;
    assert_eq!(reopened.get_team(&admin, get()).await, Err(Error::HistoryLimit));
    let outsider = caller("tenant", "intruder")?;
    assert_eq!(reopened.get_team(&outsider, get()).await, Err(Error::Denied));
    Ok(())
}

#[tokio::test]
async fn remaining_members_at_the_replay_limit_revoke_across_service_replacements() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = TeamStoreConfig::new(
        admin.tenant().clone(),
        NonZeroU32::new(32 * 1024 * 1024).ok_or("budget")?,
    )?;
    let store = TeamJetStreamStore::open(broker.jetstream().await, &config).await?;
    let query = get();
    let stream = TeamStreamId::try_from(TeamScope {
        tenant_id: MessageField::some(admin.tenant().clone()),
        project_id: query.project_id,
        team_id: query.team_id,
    })?;
    // Alternating history leaves Sol enrolled at 16,382. Add three more members.
    let populated = 16_385;
    append_batches(&store, &stream, populated, |revision| {
        let agent = match revision {
            16_383 => Some("kit"),
            16_384 => Some("remy"),
            16_385 => Some("ada"),
            _ => None,
        };
        change(&stream, revision, agent)
    })
    .await?;

    let members = [
        AgentId { value: "ada".into() },
        AgentId { value: "kit".into() },
        AgentId { value: "remy".into() },
        AgentId { value: "sol".into() },
    ];
    let service = TeamService::new(store, Policy, Registry::default());
    let roster = service.get_team(&admin, get()).await?.team;
    assert_eq!(roster.revision, Some(populated));
    assert_eq!(roster.member_ids, members);
    assert_eq!(
        service.add_member(&admin, add("new", populated)).await,
        Err(Error::HistoryLimit)
    );
    assert_eq!(service.get_team(&admin, get()).await?.team, roster);
    let mut current = service;

    let mut revision = populated;
    let mut remaining = members.to_vec();
    for agent in ["ada", "kit", "remy", "sol"] {
        let edit = remove(agent, revision);
        let removed = current.remove_member(&admin, edit.clone()).await?.team;
        revision += 1;
        remaining.retain(|member| member.value != agent);
        assert_eq!(removed.revision, Some(revision));
        assert_eq!(removed.member_ids, remaining);
        drop(current);

        let replacement = TeamService::new(
            TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
            Policy,
            Registry::default(),
        );
        assert_eq!(replacement.get_team(&admin, get()).await?.team, removed);
        assert_eq!(
            replacement.add_member(&admin, add("new", revision)).await,
            Err(Error::HistoryLimit)
        );
        assert_eq!(
            replacement.remove_member(&admin, edit).await,
            Err(Error::Membership(TeamError::StaleRevision))
        );
        assert_eq!(
            replacement.get_team(&caller("tenant", "intruder")?, get()).await,
            Err(Error::Denied)
        );
        assert_eq!(
            replacement
                .remove_member(&caller("other", "admin")?, remove(agent, revision))
                .await,
            Err(Error::Denied)
        );
        current = replacement;
    }
    assert!(remaining.is_empty());
    Ok(())
}
