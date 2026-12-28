use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_nats::{ControlCommand, ControlError, ControlState, HandoffControls};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn budget() -> TestResult<NonZeroU32> {
    NonZeroU32::new(1_048_576).ok_or_else(|| "budget".into())
}

fn command(actor: &str, revision: u64, request: &str, action: &str) -> ControlCommand {
    ControlCommand {
        actor: actor.into(),
        expected_revision: revision,
        // Console mints hyphenated UUIDs; preserve them verbatim for idempotency.
        request_id: request.into(),
        action: action.into(),
        reason: "operator review".into(),
    }
}

fn uuid_request(tag: u8) -> String {
    format!("019a0000-0000-7000-8000-0000000000{tag:02x}")
}

#[tokio::test]
async fn reads_survive_restart_and_reject_stale_or_invalid_transitions() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(
        controls.read("shop", "checkout", "handoff-1").await?,
        ControlState {
            revision: 1,
            status: "active".into(),
        }
    );

    let pause_id = uuid_request(1);
    let paused = controls
        .decide("shop", "checkout", "handoff-1", command("admin", 1, &pause_id, "pause"))
        .await?;
    assert_eq!(
        paused,
        ControlState {
            revision: 2,
            status: "paused".into(),
        }
    );
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("admin", 1, &uuid_request(2), "cancel")
            )
            .await,
        Err(ControlError::Conflict)
    ));
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("admin", 2, &uuid_request(3), "pause")
            )
            .await,
        Err(ControlError::Invalid)
    ));
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("admin", 2, &uuid_request(4), "freeze")
            )
            .await,
        Err(ControlError::Invalid)
    ));

    let resumed = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("admin", 2, &uuid_request(5), "resume"),
        )
        .await?;
    assert_eq!(resumed.status, "active");
    assert_eq!(resumed.revision, 3);
    let cancelled = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("admin", 3, &uuid_request(6), "cancel"),
        )
        .await?;
    assert_eq!(cancelled.status, "cancelled");

    let reopened = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(reopened.read("shop", "checkout", "handoff-1").await?, cancelled);
    assert!(matches!(
        reopened
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("admin", 4, &uuid_request(7), "resume")
            )
            .await,
        Err(ControlError::Invalid)
    ));
    Ok(())
}

#[tokio::test]
async fn retries_are_idempotent_and_concurrent_writers_conflict() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    let request = uuid_request(0x10);
    assert!(request.contains('-'));
    let first = command("admin", 1, &request, "pause");
    let paused = controls.decide("shop", "checkout", "handoff-1", first.clone()).await?;
    let again = controls.decide("shop", "checkout", "handoff-1", first).await?;
    assert_eq!(paused, again);
    assert_eq!(
        controls.read("shop", "checkout", "handoff-1").await?,
        ControlState {
            revision: 2,
            status: "paused".into(),
        }
    );

    let controls = Arc::new(HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?);
    let wins = Arc::new(AtomicUsize::new(0));
    let conflicts = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for index in 0..8u8 {
        let controls = controls.clone();
        let wins = wins.clone();
        let conflicts = conflicts.clone();
        tasks.push(tokio::spawn(async move {
            match controls
                .decide(
                    "shop",
                    "checkout",
                    "handoff-1",
                    command("admin", 2, &uuid_request(0x20 + index), "resume"),
                )
                .await
            {
                Ok(state) => {
                    assert_eq!(state.status, "active");
                    assert_eq!(state.revision, 3);
                    wins.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
                Err(ControlError::Conflict) => {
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
        controls.read("shop", "checkout", "handoff-1").await?,
        ControlState {
            revision: 3,
            status: "active".into(),
        }
    );
    Ok(())
}

#[tokio::test]
async fn tenants_and_handoffs_are_isolated() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let left = HandoffControls::open(broker.jetstream().await, "tenant-a", budget()?).await?;
    let right = HandoffControls::open(broker.jetstream().await, "tenant-b", budget()?).await?;
    left.decide(
        "shop",
        "checkout",
        "handoff-1",
        command("admin", 1, &uuid_request(0x30), "pause"),
    )
    .await?;
    right
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("admin", 1, &uuid_request(0x31), "cancel"),
        )
        .await?;
    assert_eq!(
        left.read("shop", "checkout", "handoff-1").await?,
        ControlState {
            revision: 2,
            status: "paused".into(),
        }
    );
    assert_eq!(
        right.read("shop", "checkout", "handoff-1").await?,
        ControlState {
            revision: 2,
            status: "cancelled".into(),
        }
    );
    left.decide(
        "shop",
        "checkout",
        "handoff-2",
        command("admin", 1, &uuid_request(0x30), "cancel"),
    )
    .await?;
    assert_eq!(left.read("shop", "checkout", "handoff-1").await?.status, "paused");
    assert_eq!(
        left.read("shop", "checkout", "handoff-2").await?,
        ControlState {
            revision: 2,
            status: "cancelled".into(),
        }
    );
    Ok(())
}

#[tokio::test]
async fn open_rejects_empty_tenant_and_decide_rejects_blank_fields() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    assert!(matches!(
        HandoffControls::open(broker.jetstream().await, "", budget()?).await,
        Err(ControlError::Invalid)
    ));
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert!(matches!(
        controls.read("", "checkout", "handoff-1").await,
        Err(ControlError::Invalid)
    ));
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                ControlCommand {
                    actor: String::new(),
                    expected_revision: 1,
                    request_id: uuid_request(0x40),
                    action: "pause".into(),
                    reason: "why".into(),
                },
            )
            .await,
        Err(ControlError::Invalid)
    ));
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                ControlCommand {
                    actor: "admin".into(),
                    expected_revision: 1,
                    request_id: uuid_request(0x41),
                    action: "pause".into(),
                    reason: "   ".into(),
                },
            )
            .await,
        Err(ControlError::Invalid)
    ));
    Ok(())
}

#[tokio::test]
async fn retry_binds_every_command_field_across_later_decisions() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    let pause = command("admin", 1, "first", "pause");
    controls.decide("shop", "checkout", "one", pause.clone()).await?;
    let active = controls
        .decide("shop", "checkout", "one", command("admin", 2, "second", "resume"))
        .await?;
    assert_eq!(controls.decide("shop", "checkout", "one", pause.clone()).await?, active);
    for changed in [
        ControlCommand {
            reason: "different".into(),
            ..pause.clone()
        },
        ControlCommand {
            actor: "other".into(),
            ..pause.clone()
        },
        ControlCommand {
            action: "cancel".into(),
            ..pause.clone()
        },
        ControlCommand {
            expected_revision: 3,
            ..pause
        },
    ] {
        assert_eq!(
            controls.decide("shop", "checkout", "one", changed).await,
            Err(ControlError::Conflict)
        );
    }
    assert_eq!(controls.read("shop", "checkout", "one").await?, active);
    Ok(())
}
