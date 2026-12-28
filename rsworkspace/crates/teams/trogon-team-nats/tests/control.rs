use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_nats::{
    ControlCommand, ControlDecision, ControlError, ControlHistoryPage, ControlState, HandoffControls,
};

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
            approved_turn: None,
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
            approved_turn: None,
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
    for (revision, key) in [(3, pause_id.as_str()), (2, "new-retirement")] {
        assert_eq!(
            controls
                .check_retirement("shop", "checkout", "handoff-1", revision, key)
                .await,
            Err(ControlError::Conflict)
        );
    }
    controls
        .check_retirement("shop", "checkout", "handoff-1", 3, "new-retirement")
        .await?;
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
            approved_turn: None,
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
            approved_turn: None,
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
            approved_turn: None,
        }
    );
    assert_eq!(
        right.read("shop", "checkout", "handoff-1").await?,
        ControlState {
            revision: 2,
            status: "cancelled".into(),
            approved_turn: None,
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
            approved_turn: None,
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

#[tokio::test]
async fn history_is_newest_first_survives_restart_and_ignores_idempotent_retries() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(
        controls.history("shop", "checkout", "handoff-1", None).await?,
        ControlHistoryPage {
            decisions: Vec::new(),
            next_before_revision: 0,
        }
    );

    let pause = command("admin", 1, &uuid_request(0x50), "pause");
    controls.decide("shop", "checkout", "handoff-1", pause.clone()).await?;
    controls.decide("shop", "checkout", "handoff-1", pause).await?;
    let resumed = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("admin", 2, &uuid_request(0x51), "resume"),
        )
        .await?;
    let cancelled = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("reviewer", 3, &uuid_request(0x52), "cancel"),
        )
        .await?;
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(resumed.revision, 3);

    let page = controls.history("shop", "checkout", "handoff-1", None).await?;
    assert_eq!(page.next_before_revision, 0);
    assert_eq!(
        page.decisions
            .iter()
            .map(|decision| (decision.revision, decision.action.as_str(), decision.actor_id.as_str()))
            .collect::<Vec<_>>(),
        vec![(4, "cancel", "reviewer"), (3, "resume", "admin"), (2, "pause", "admin")]
    );
    assert!(page.decisions.iter().all(|decision| {
        decision.timestamp_ms > 0 && decision.reason == "operator review" && !decision.actor_id.is_empty()
    }));

    let reopened = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(reopened.history("shop", "checkout", "handoff-1", None).await?, page);
    assert_eq!(
        reopened.history("shop", "checkout", "handoff-1", Some(4)).await?,
        ControlHistoryPage {
            decisions: page.decisions[1..].to_vec(),
            next_before_revision: 0,
        }
    );
    assert_eq!(
        reopened.history("shop", "checkout", "handoff-1", Some(2)).await?,
        ControlHistoryPage {
            decisions: Vec::new(),
            next_before_revision: 0,
        }
    );
    Ok(())
}

#[tokio::test]
async fn history_pages_newest_first_with_exclusive_before_revision() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    let mut expected = Vec::new();
    let mut revision = 1;
    for index in 0..25u8 {
        let action = if index % 2 == 0 { "pause" } else { "resume" };
        let actor = format!("admin-{index}");
        let reason = format!("cycle-{index}");
        let state = controls
            .decide(
                "shop",
                "checkout",
                "paged",
                ControlCommand {
                    actor: actor.clone(),
                    expected_revision: revision,
                    request_id: uuid_request(0x60 + index),
                    action: action.into(),
                    reason: reason.clone(),
                },
            )
            .await?;
        revision = state.revision;
        expected.push(ControlDecision {
            revision,
            action: action.into(),
            actor_id: actor,
            reason,
            timestamp_ms: 0,
        });
    }
    expected.reverse();

    let first = controls.history("shop", "checkout", "paged", None).await?;
    assert_eq!(first.decisions.len(), 20);
    assert_eq!(first.next_before_revision, expected[19].revision);
    assert_eq!(
        first
            .decisions
            .iter()
            .map(|decision| (
                decision.revision,
                decision.action.as_str(),
                decision.actor_id.as_str(),
                decision.reason.as_str()
            ))
            .collect::<Vec<_>>(),
        expected[..20]
            .iter()
            .map(|decision| (
                decision.revision,
                decision.action.as_str(),
                decision.actor_id.as_str(),
                decision.reason.as_str()
            ))
            .collect::<Vec<_>>()
    );
    assert!(first.decisions.iter().all(|decision| decision.timestamp_ms > 0));

    let second = controls
        .history("shop", "checkout", "paged", Some(first.next_before_revision))
        .await?;
    assert_eq!(second.decisions.len(), 5);
    assert_eq!(second.next_before_revision, 0);
    assert_eq!(
        second
            .decisions
            .iter()
            .map(|decision| (
                decision.revision,
                decision.action.as_str(),
                decision.actor_id.as_str(),
                decision.reason.as_str()
            ))
            .collect::<Vec<_>>(),
        expected[20..]
            .iter()
            .map(|decision| (
                decision.revision,
                decision.action.as_str(),
                decision.actor_id.as_str(),
                decision.reason.as_str()
            ))
            .collect::<Vec<_>>()
    );

    let oldest = second
        .decisions
        .last()
        .ok_or("expected a final history page with decisions")?
        .revision;
    let empty = controls.history("shop", "checkout", "paged", Some(oldest)).await?;
    assert_eq!(
        empty,
        ControlHistoryPage {
            decisions: Vec::new(),
            next_before_revision: 0,
        }
    );
    assert!(matches!(
        controls.history("", "checkout", "paged", None).await,
        Err(ControlError::Invalid)
    ));
    Ok(())
}

#[tokio::test]
async fn second_administrator_must_approve_delivery_before_resume_or_pause() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;

    let requested = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("admin", 1, &uuid_request(0x70), "request_review"),
        )
        .await?;
    assert_eq!(
        requested,
        ControlState {
            revision: 2,
            status: "awaiting_review".into(),
            approved_turn: None,
        }
    );
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("admin", 2, &uuid_request(0x71), "resume")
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
                command("admin", 2, &uuid_request(0x72), "pause")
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
                command("admin", 2, &uuid_request(0x73), "approve_delivery")
            )
            .await,
        Err(ControlError::Conflict)
    ));
    assert_eq!(
        controls.read("shop", "checkout", "handoff-1").await?,
        requested,
        "same-actor approval must not write"
    );

    let approve = command("reviewer", 2, &uuid_request(0x74), "approve_delivery");
    let approved = controls
        .decide("shop", "checkout", "handoff-1", approve.clone())
        .await?;
    assert_eq!(
        approved,
        ControlState {
            revision: 3,
            status: "active".into(),
            approved_turn: None,
        }
    );
    assert_eq!(
        controls
            .decide("shop", "checkout", "handoff-1", approve.clone())
            .await?,
        approved
    );

    let page = controls.history("shop", "checkout", "handoff-1", None).await?;
    assert_eq!(
        page.decisions
            .iter()
            .map(|decision| (decision.revision, decision.action.as_str(), decision.actor_id.as_str()))
            .collect::<Vec<_>>(),
        vec![(3, "approve_delivery", "reviewer"), (2, "request_review", "admin")]
    );

    let reopened = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(reopened.read("shop", "checkout", "handoff-1").await?, approved);
    assert_eq!(reopened.history("shop", "checkout", "handoff-1", None).await?, page);
    Ok(())
}

#[tokio::test]
async fn review_can_start_from_paused_and_cancel_while_awaiting_review() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    let paused = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("admin", 1, &uuid_request(0x80), "pause"),
        )
        .await?;
    assert_eq!(paused.status, "paused");

    let requested = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("admin", 2, &uuid_request(0x81), "request_review"),
        )
        .await?;
    assert_eq!(requested.status, "awaiting_review");
    assert_eq!(requested.revision, 3);

    let request = command("admin", 2, &uuid_request(0x81), "request_review");
    assert_eq!(
        controls.decide("shop", "checkout", "handoff-1", request).await?,
        requested
    );

    let cancelled = controls
        .decide(
            "shop",
            "checkout",
            "handoff-1",
            command("other-admin", 3, &uuid_request(0x82), "cancel"),
        )
        .await?;
    assert_eq!(
        cancelled,
        ControlState {
            revision: 4,
            status: "cancelled".into(),
            approved_turn: None,
        }
    );
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("reviewer", 4, &uuid_request(0x83), "approve_delivery")
            )
            .await,
        Err(ControlError::Invalid)
    ));

    let page = controls.history("shop", "checkout", "handoff-1", None).await?;
    assert_eq!(
        page.decisions
            .iter()
            .map(|decision| (decision.action.as_str(), decision.actor_id.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("cancel", "other-admin"),
            ("request_review", "admin"),
            ("pause", "admin")
        ]
    );
    Ok(())
}

#[tokio::test]
async fn turn_approvals_stay_active_are_monotonic_and_expose_approved_turn() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;

    let approve_two = command("admin", 1, &uuid_request(0x90), "approve_turn_2");
    let approved = controls
        .decide("shop", "checkout", "handoff-1", approve_two.clone())
        .await?;
    assert_eq!(
        approved,
        ControlState {
            revision: 2,
            status: "active".into(),
            approved_turn: Some(2),
        }
    );
    assert_eq!(
        controls
            .decide("shop", "checkout", "handoff-1", approve_two.clone())
            .await?,
        approved
    );
    controls
        .check_applied("shop", "checkout", "handoff-1", &approve_two)
        .await?;
    assert_eq!(
        controls
            .check_applied(
                "shop",
                "checkout",
                "handoff-1",
                &ControlCommand {
                    reason: "different".into(),
                    ..approve_two.clone()
                },
            )
            .await,
        Err(ControlError::Conflict)
    );
    assert_eq!(
        controls
            .check_applied(
                "shop",
                "checkout",
                "handoff-1",
                &command("admin", 1, &uuid_request(0x91), "approve_turn_3"),
            )
            .await,
        Err(ControlError::Conflict)
    );

    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("admin", 2, &uuid_request(0x92), "approve_turn_2")
            )
            .await,
        Err(ControlError::Conflict)
    ));

    let approve_three = command("other", 2, &uuid_request(0x93), "approve_turn_3");
    let upgraded = controls
        .decide("shop", "checkout", "handoff-1", approve_three.clone())
        .await?;
    assert_eq!(
        upgraded,
        ControlState {
            revision: 3,
            status: "active".into(),
            approved_turn: Some(3),
        }
    );
    assert_eq!(controls.read("shop", "checkout", "handoff-1").await?, upgraded);
    controls
        .check_applied("shop", "checkout", "handoff-1", &approve_three)
        .await?;

    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "handoff-1",
                command("admin", 3, &uuid_request(0x94), "approve_turn_3")
            )
            .await,
        Err(ControlError::Conflict)
    ));

    let page = controls.history("shop", "checkout", "handoff-1", None).await?;
    assert_eq!(
        page.decisions
            .iter()
            .map(|decision| (decision.revision, decision.action.as_str(), decision.actor_id.as_str()))
            .collect::<Vec<_>>(),
        vec![(3, "approve_turn_3", "other"), (2, "approve_turn_2", "admin")]
    );

    let reopened = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert_eq!(reopened.read("shop", "checkout", "handoff-1").await?, upgraded);
    Ok(())
}

#[tokio::test]
async fn approve_turn_three_may_skip_turn_two_for_legacy_histories() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let controls = HandoffControls::open(broker.jetstream().await, "tenant", budget()?).await?;

    let approve_three = command("admin", 1, &uuid_request(0xa0), "approve_turn_3");
    let approved = controls
        .decide("shop", "checkout", "legacy", approve_three.clone())
        .await?;
    assert_eq!(
        approved,
        ControlState {
            revision: 2,
            status: "active".into(),
            approved_turn: Some(3),
        }
    );
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "legacy",
                command("admin", 2, &uuid_request(0xa1), "approve_turn_2")
            )
            .await,
        Err(ControlError::Conflict)
    ));
    controls
        .check_applied("shop", "checkout", "legacy", &approve_three)
        .await?;

    let paused = controls
        .decide(
            "shop",
            "checkout",
            "paused",
            command("admin", 1, &uuid_request(0xa2), "pause"),
        )
        .await?;
    assert_eq!(paused.status, "paused");
    assert!(matches!(
        controls
            .decide(
                "shop",
                "checkout",
                "paused",
                command("admin", 2, &uuid_request(0xa3), "approve_turn_2")
            )
            .await,
        Err(ControlError::Invalid)
    ));
    Ok(())
}
