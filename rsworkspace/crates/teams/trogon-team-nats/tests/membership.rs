use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use buffa::MessageField;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::TeamError;
use trogon_team_nats::{TeamJetStreamStore, TeamStoreConfig};
use trogon_team_service::{
    AgentDirectory, TeamCaller, TeamOperation, TeamPolicy, TeamService, TeamServiceError as Error,
};
use trogonai_proto::teams::{
    AddMemberRequest, AgentId, AgentLifecycle, CreateTeamRequest, GetTeamRequest, ProjectId, RemoveMemberRequest,
    TeamId, TeamScope, TenantId,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Policy;

impl TeamPolicy for Policy {
    async fn authorize(
        &self,
        principal: &CommandPrincipal,
        scope: &TeamScope,
        _: TeamOperation<'_>,
    ) -> Result<(), Error> {
        if principal.kind() == PrincipalKind::Person
            && principal.id().as_str() == "admin"
            && scope.project_id.value == "shop"
        {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
}

#[derive(Clone, Default)]
struct Registry {
    archived: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

impl AgentDirectory for Registry {
    async fn lifecycle(
        &self,
        tenant: &TenantId,
        project: &ProjectId,
        agent: &AgentId,
    ) -> Result<AgentLifecycle, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(tenant.value, "tenant");
        assert_eq!(project.value, "shop");
        if agent.value == "missing" {
            return Err(Error::AgentUnavailable);
        }
        Ok(if self.archived.load(Ordering::SeqCst) {
            AgentLifecycle::Archived
        } else {
            AgentLifecycle::Active
        })
    }
}

fn caller(tenant: &str, id: &str) -> TestResult<TeamCaller> {
    Ok(TeamCaller::new(
        TenantId { value: tenant.into() },
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new(id)?),
    ))
}

fn store_config(admin: &TeamCaller) -> TestResult<TeamStoreConfig> {
    Ok(TeamStoreConfig::new(
        admin.tenant().clone(),
        NonZeroU32::new(1_048_576).ok_or("budget")?,
    )?)
}

fn get() -> GetTeamRequest {
    GetTeamRequest {
        project_id: MessageField::some(ProjectId { value: "shop".into() }),
        team_id: MessageField::some(TeamId {
            value: Some("checkout.* >".into()),
        }),
    }
}

fn create() -> CreateTeamRequest {
    let query = get();
    CreateTeamRequest {
        project_id: query.project_id,
        team_id: query.team_id,
    }
}

fn add(id: &str, revision: u64) -> AddMemberRequest {
    let query = get();
    AddMemberRequest {
        project_id: query.project_id,
        team_id: query.team_id,
        agent_id: MessageField::some(AgentId { value: id.into() }),
        expected_revision: Some(revision),
    }
}

fn remove(id: &str, revision: u64) -> RemoveMemberRequest {
    let request = add(id, revision);
    RemoveMemberRequest {
        project_id: request.project_id,
        team_id: request.team_id,
        agent_id: request.agent_id,
        expected_revision: request.expected_revision,
    }
}

#[tokio::test]
async fn reopens_without_local_state_and_rejects_delayed_removal_after_rejoin() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = store_config(&admin)?;
    let registry = Registry::default();
    let service = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        registry.clone(),
    );
    assert_eq!(service.get_team(&admin, get()).await, Err(Error::NotFound));
    assert_eq!(service.create_team(&admin, create()).await?.team.revision, Some(1));
    assert_eq!(service.add_member(&admin, add("sol", 1)).await?.team.revision, Some(2));
    registry.archived.store(true, Ordering::SeqCst);
    assert_eq!(
        service.add_member(&admin, add("kit", 2)).await,
        Err(Error::AgentUnavailable)
    );
    assert_eq!(
        service.remove_member(&admin, remove("sol", 2)).await?.team.revision,
        Some(3)
    );
    assert_eq!(registry.calls.load(Ordering::SeqCst), 2);
    registry.archived.store(false, Ordering::SeqCst);
    let rejoined = service.add_member(&admin, add("sol", 3)).await?.team;
    drop(service);

    let reopened = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        Registry::default(),
    );
    assert_eq!(
        reopened.remove_member(&admin, remove("sol", 2)).await,
        Err(Error::Membership(TeamError::StaleRevision))
    );
    let result = reopened.get_team(&admin, get()).await?;
    assert_eq!(result.team, rejoined);
    assert_eq!(result.team.revision, Some(4));
    assert_eq!(result.team.member_ids, [AgentId { value: "sol".into() }]);
    Ok(())
}

#[tokio::test]
async fn denied_or_invalid_requests_never_reach_the_agent_directory() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = store_config(&admin)?;
    let registry = Registry::default();
    let service = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        registry.clone(),
    );
    service.create_team(&admin, create()).await?;
    for denied in [caller("other", "admin")?, caller("tenant", "intruder")?] {
        assert_eq!(service.get_team(&denied, get()).await, Err(Error::Denied));
        assert_eq!(service.create_team(&denied, create()).await, Err(Error::Denied));
        assert_eq!(service.add_member(&denied, add("sol", 1)).await, Err(Error::Denied));
        assert_eq!(
            service.remove_member(&denied, remove("sol", 1)).await,
            Err(Error::Denied)
        );
    }
    let foreign = GetTeamRequest {
        project_id: MessageField::some(ProjectId { value: "other".into() }),
        ..get()
    };
    assert_eq!(service.get_team(&admin, foreign).await, Err(Error::Denied));
    assert_eq!(
        service.add_member(&admin, add("sol", 0)).await,
        Err(Error::InvalidInput)
    );
    assert_eq!(service.add_member(&admin, add("", 1)).await, Err(Error::InvalidInput));
    assert_eq!(registry.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        service.add_member(&admin, add("missing", 1)).await,
        Err(Error::AgentUnavailable)
    );
    assert_eq!(service.get_team(&admin, get()).await?.team.revision, Some(1));
    Ok(())
}

#[tokio::test]
async fn competing_writers_can_commit_only_one_edit_at_the_observed_revision() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = store_config(&admin)?;
    let left = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        Registry::default(),
    );
    let right = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        Registry::default(),
    );
    left.create_team(&admin, create()).await?;
    let (a, b) = tokio::join!(
        left.add_member(&admin, add("sol", 1)),
        right.add_member(&admin, add("kit", 1))
    );
    let (winner, loser) = if a.is_ok() { (a?, b) } else { (b?, a) };
    assert!(matches!(
        loser,
        Err(Error::Conflict | Error::Membership(TeamError::StaleRevision))
    ));
    let result = right.get_team(&admin, get()).await?;
    assert_eq!(result.team, winner.team);
    assert_eq!(result.team.revision, Some(2));
    assert_eq!(result.team.member_ids.len(), 1);
    Ok(())
}

#[tokio::test]
async fn disconnected_store_cannot_confirm_an_edit_or_serve_a_cached_roster() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let config = store_config(&admin)?;
    let connection = broker.client().await;
    let service = TeamService::new(
        TeamJetStreamStore::open(async_nats::jetstream::new(connection.clone()), &config).await?,
        Policy,
        Registry::default(),
    );
    service.create_team(&admin, create()).await?;
    let edit = add("sol", 1);
    connection.drain().await?;
    assert_eq!(service.add_member(&admin, edit.clone()).await, Err(Error::Unavailable));
    assert_eq!(service.get_team(&admin, get()).await, Err(Error::Unavailable));

    let replacement = TeamService::new(
        TeamJetStreamStore::open(broker.jetstream().await, &config).await?,
        Policy,
        Registry::default(),
    );
    assert_eq!(replacement.get_team(&admin, get()).await?.team.revision, Some(1));
    let committed = replacement.add_member(&admin, edit.clone()).await?.team;
    assert_eq!(committed.revision, Some(2));
    assert_eq!(
        replacement.add_member(&admin, edit).await,
        Err(Error::Membership(TeamError::StaleRevision))
    );
    assert_eq!(replacement.get_team(&admin, get()).await?.team, committed);
    Ok(())
}

#[tokio::test]
async fn equal_project_and_team_ids_have_independent_tenant_histories() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let admin = caller("tenant", "admin")?;
    let other = caller("other", "admin")?;
    let js = broker.jetstream().await;
    let first = TeamService::new(
        TeamJetStreamStore::open(js.clone(), &store_config(&admin)?).await?,
        Policy,
        Registry::default(),
    );
    let second = TeamService::new(
        TeamJetStreamStore::open(js, &store_config(&other)?).await?,
        Policy,
        Registry::default(),
    );
    first.create_team(&admin, create()).await?;
    let populated = first.add_member(&admin, add("sol", 1)).await?.team;
    assert_eq!(second.get_team(&other, get()).await, Err(Error::NotFound));
    let empty = second.create_team(&other, create()).await?.team;
    assert!(empty.member_ids.is_empty());
    assert_eq!(empty.scope.tenant_id.value, "other");
    assert_eq!(second.get_team(&other, get()).await?.team, empty);
    assert_eq!(first.get_team(&admin, get()).await?.team, populated);
    Ok(())
}

#[path = "membership/recovery_tests.rs"]
mod recovery_tests;
