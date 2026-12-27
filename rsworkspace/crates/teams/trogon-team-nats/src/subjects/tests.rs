use std::num::NonZeroU32;

use buffa::MessageField;
use trogon_decider_nats::{JetStreamStoreError, ProtectedHistoryError};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{TeamError, TeamStreamId};
use trogonai_proto::teams::{ProjectId, TeamId, TeamScope, TenantId};

use crate::{TeamJetStreamStore, TeamStoreConfig, TeamStoreError, TeamSubjectError};

fn id(tenant: &str, project: &str, team: &str) -> Result<TeamStreamId, TeamError> {
    TeamStreamId::try_from(TeamScope {
        tenant_id: MessageField::some(TenantId { value: tenant.into() }),
        project_id: MessageField::some(ProjectId { value: project.into() }),
        team_id: MessageField::some(TeamId {
            value: Some(team.into()),
        }),
    })
}

#[test]
fn opaque_parts_cannot_widen_or_alias_the_subject() -> Result<(), Box<dyn std::error::Error>> {
    let tenant = "t.*.>";
    let config = TeamStoreConfig::new(TenantId { value: tenant.into() }, NonZeroU32::MAX)?;
    let subjects = &config.subjects;
    let left = subjects.subject(&id(tenant, "a.b", "c")?)?;
    let right = subjects.subject(&id(tenant, "a", "b.c")?)?;
    assert_ne!(left, right);
    let wildcard = subjects.subject(&id(tenant, "*.>", "team\r\n with spaces")?)?;
    assert!(subjects.scope.contains(&wildcard));
    assert_eq!(wildcard.as_str().split('.').count(), 7);
    assert!(!wildcard.as_str().contains(['*', '>', '\r', '\n', ' ']));
    assert_eq!(config.stream_config().subjects, ["742e2a2e3e.teams.v1.team.*.*.events"]);
    assert_eq!(config.snapshot_bucket_name(), "TEAM_SNAPSHOTS_742e2a2e3e");
    Ok(())
}

#[test]
fn scope_must_identify_the_same_nonempty_tenant() -> Result<(), Box<dyn std::error::Error>> {
    assert!(matches!(
        TeamStoreConfig::new(TenantId::default(), NonZeroU32::MAX),
        Err(TeamStoreError::EmptyTenant)
    ));
    let config = TeamStoreConfig::new(TenantId { value: "a".into() }, NonZeroU32::MAX)?;
    let foreign = id("a.b", "p", "checkout")?;
    assert!(matches!(
        config.subjects.subject(&foreign),
        Err(TeamSubjectError::WrongTenant)
    ));
    Ok(())
}

#[tokio::test]
async fn protected_history_is_checked_on_open_and_on_later_reads() -> Result<(), Box<dyn std::error::Error>> {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = "tenant.>";
    let config = TeamStoreConfig::new(
        TenantId { value: tenant.into() },
        NonZeroU32::new(65_536).ok_or("budget")?,
    )?;
    let store = TeamJetStreamStore::open(js.clone(), &config).await?;
    let stream_id = id(tenant, "project.*", "checkout.>")?;
    let read = || ReadStreamRequest {
        stream_id: &stream_id,
        from: ReadFrom::Beginning,
    };
    assert!(store.read_stream(read()).await?.events.is_empty());

    let mut changed = js.get_stream(config.stream_name()).await?.get_info().await?.config;
    changed.max_messages_per_subject = 1;
    js.update_stream(changed).await?;
    assert!(matches!(
        store.read_stream(read()).await,
        Err(JetStreamStoreError::ResolveSubject(TeamSubjectError::UnsafeHistory(_)))
    ));
    assert!(matches!(
        TeamJetStreamStore::open(js, &config).await,
        Err(TeamStoreError::History(ProtectedHistoryError::Eviction))
    ));
    Ok(())
}
