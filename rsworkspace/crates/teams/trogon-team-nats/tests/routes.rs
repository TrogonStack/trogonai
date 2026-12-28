use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_nats::{RouteCommand, RouteError, RouteState, TeamRoutes};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn budget() -> TestResult<NonZeroU32> {
    NonZeroU32::new(1_048_576).ok_or_else(|| "budget".into())
}

fn command(
    project: &str,
    team: &str,
    actor: &str,
    revision: u64,
    request: &str,
    supervisor: Option<&str>,
) -> RouteCommand {
    RouteCommand {
        project: project.into(),
        team: team.into(),
        actor: actor.into(),
        expected_revision: revision,
        request_id: request.into(),
        supervisor: supervisor.map(str::to_owned),
    }
}

fn uuid_request(tag: u8) -> String {
    format!("019a0000-0000-7000-8000-0000000000{tag:02x}")
}

#[tokio::test]
async fn reads_survive_restart_and_reject_stale_writes() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let routes = TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(
        routes.read("shop", "checkout").await?,
        RouteState {
            revision: 1,
            supervisor: None,
        }
    );

    let supervised = routes
        .set(command(
            "shop",
            "checkout",
            "admin",
            1,
            &uuid_request(1),
            Some("lead-agent"),
        ))
        .await?;
    assert_eq!(
        supervised,
        RouteState {
            revision: 2,
            supervisor: Some("lead-agent".into()),
        }
    );
    assert!(matches!(
        routes
            .set(command("shop", "checkout", "admin", 1, &uuid_request(2), Some("other"),))
            .await,
        Err(RouteError::Conflict)
    ));

    let mesh = routes
        .set(command("shop", "checkout", "admin", 2, &uuid_request(3), None))
        .await?;
    assert_eq!(
        mesh,
        RouteState {
            revision: 3,
            supervisor: None,
        }
    );

    let reopened = TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(reopened.read("shop", "checkout").await?, mesh);
    assert!(matches!(
        reopened
            .set(command(
                "shop",
                "checkout",
                "admin",
                2,
                &uuid_request(4),
                Some("lead-agent"),
            ))
            .await,
        Err(RouteError::Conflict)
    ));
    Ok(())
}

#[tokio::test]
async fn retries_are_idempotent_and_concurrent_writers_conflict() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let routes = TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?;
    let request = uuid_request(0x10);
    assert!(request.contains('-'));
    let first = command("shop", "checkout", "admin", 1, &request, Some("lead"));
    let set = routes.set(first.clone()).await?;
    let again = routes.set(first).await?;
    assert_eq!(set, again);
    assert_eq!(
        routes.read("shop", "checkout").await?,
        RouteState {
            revision: 2,
            supervisor: Some("lead".into()),
        }
    );

    let routes = Arc::new(TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?);
    let wins = Arc::new(AtomicUsize::new(0));
    let conflicts = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for index in 0..8u8 {
        let routes = routes.clone();
        let wins = wins.clone();
        let conflicts = conflicts.clone();
        tasks.push(tokio::spawn(async move {
            match routes
                .set(command(
                    "shop",
                    "checkout",
                    "admin",
                    2,
                    &uuid_request(0x20 + index),
                    None,
                ))
                .await
            {
                Ok(state) => {
                    assert_eq!(state.supervisor, None);
                    assert_eq!(state.revision, 3);
                    wins.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
                Err(RouteError::Conflict) => {
                    conflicts.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
                Err(error) => Err(format!("unexpected {error:?}")),
            }
        }));
    }
    for task in tasks {
        task.await??;
    }
    assert_eq!(wins.load(Ordering::SeqCst), 1);
    assert_eq!(conflicts.load(Ordering::SeqCst), 7);
    assert_eq!(
        routes.read("shop", "checkout").await?,
        RouteState {
            revision: 3,
            supervisor: None,
        }
    );
    Ok(())
}

#[tokio::test]
async fn tenants_and_teams_are_isolated() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let left = TeamRoutes::open(broker.jetstream().await, "tenant-a", budget()?).await?;
    let right = TeamRoutes::open(broker.jetstream().await, "tenant-b", budget()?).await?;
    left.set(command(
        "shop",
        "checkout",
        "admin",
        1,
        &uuid_request(0x30),
        Some("lead-a"),
    ))
    .await?;
    right
        .set(command(
            "shop",
            "checkout",
            "admin",
            1,
            &uuid_request(0x31),
            Some("lead-b"),
        ))
        .await?;
    assert_eq!(
        left.read("shop", "checkout").await?,
        RouteState {
            revision: 2,
            supervisor: Some("lead-a".into()),
        }
    );
    assert_eq!(
        right.read("shop", "checkout").await?,
        RouteState {
            revision: 2,
            supervisor: Some("lead-b".into()),
        }
    );
    left.set(command(
        "shop",
        "support",
        "admin",
        1,
        &uuid_request(0x30),
        Some("support-lead"),
    ))
    .await?;
    assert_eq!(
        left.read("shop", "checkout").await?.supervisor.as_deref(),
        Some("lead-a")
    );
    assert_eq!(
        left.read("shop", "support").await?,
        RouteState {
            revision: 2,
            supervisor: Some("support-lead".into()),
        }
    );
    Ok(())
}

#[tokio::test]
async fn open_rejects_empty_tenant_and_set_rejects_blank_fields() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    assert!(matches!(
        TeamRoutes::open(broker.jetstream().await, "", budget()?).await,
        Err(RouteError::InvalidInput)
    ));
    let routes = TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert!(matches!(
        routes.read("", "checkout").await,
        Err(RouteError::InvalidInput)
    ));
    assert!(matches!(
        routes
            .set(RouteCommand {
                project: "shop".into(),
                team: "checkout".into(),
                actor: String::new(),
                expected_revision: 1,
                request_id: uuid_request(0x40),
                supervisor: Some("lead".into()),
            })
            .await,
        Err(RouteError::InvalidInput)
    ));
    assert!(matches!(
        routes
            .set(RouteCommand {
                project: "shop".into(),
                team: "checkout".into(),
                actor: "admin".into(),
                expected_revision: 1,
                request_id: uuid_request(0x41),
                supervisor: Some("   ".into()),
            })
            .await,
        Err(RouteError::InvalidInput)
    ));
    assert!(matches!(
        routes
            .set(RouteCommand {
                project: "shop".into(),
                team: "checkout".into(),
                actor: "admin".into(),
                expected_revision: 0,
                request_id: uuid_request(0x42),
                supervisor: None,
            })
            .await,
        Err(RouteError::InvalidInput)
    ));
    Ok(())
}

#[tokio::test]
async fn retry_binds_every_command_field_across_later_decisions() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let routes = TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?;
    let first = command("shop", "one", "admin", 1, "first", Some("lead"));
    routes.set(first.clone()).await?;
    let mesh = routes.set(command("shop", "one", "admin", 2, "second", None)).await?;
    assert_eq!(routes.set(first.clone()).await?, mesh);
    for changed in [
        RouteCommand {
            supervisor: Some("other".into()),
            ..first.clone()
        },
        RouteCommand {
            actor: "other".into(),
            ..first.clone()
        },
        RouteCommand {
            expected_revision: 3,
            ..first.clone()
        },
        RouteCommand {
            supervisor: None,
            ..first
        },
    ] {
        assert_eq!(routes.set(changed).await, Err(RouteError::Conflict));
    }
    assert_eq!(routes.read("shop", "one").await?, mesh);
    // Same request id under a different Team is an independent stream, not conflicting key reuse.
    let other = routes
        .set(command("shop", "two", "admin", 1, "first", Some("lead")))
        .await?;
    assert_eq!(
        other,
        RouteState {
            revision: 2,
            supervisor: Some("lead".into()),
        }
    );
    Ok(())
}

#[tokio::test]
async fn supervisor_then_mesh_transitions_are_durable() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let routes = TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?;
    let lead = routes
        .set(command(
            "shop",
            "checkout",
            "admin",
            1,
            &uuid_request(0x50),
            Some("lead"),
        ))
        .await?;
    assert_eq!(lead.supervisor.as_deref(), Some("lead"));
    let replacement = routes
        .set(command(
            "shop",
            "checkout",
            "admin",
            2,
            &uuid_request(0x51),
            Some("lead-2"),
        ))
        .await?;
    assert_eq!(replacement.supervisor.as_deref(), Some("lead-2"));
    assert_eq!(replacement.revision, 3);
    let mesh = routes
        .set(command("shop", "checkout", "ops", 3, &uuid_request(0x52), None))
        .await?;
    assert_eq!(mesh.supervisor, None);
    assert_eq!(mesh.revision, 4);
    let reopened = TeamRoutes::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(reopened.read("shop", "checkout").await?, mesh);
    Ok(())
}
