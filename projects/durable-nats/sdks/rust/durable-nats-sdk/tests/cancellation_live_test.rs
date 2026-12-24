//! Live acceptance tests for durable run cancellation.
//!
//! These use the real broker and engine through the SDK's live harness.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use durable_nats_sdk::cancellation::{
    CancelEffect, CancelOptions, CancellationClient, CancellationStage, CancellationWinner,
    CleanupOutcome, EffectCertainty, ReconcileOptions, ReconcileOutcome,
};
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::NatsNetwork;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::RegistrationOptions;
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

const WAIT: Duration = Duration::from_secs(30);

async fn bounded<T>(future: impl std::future::Future<Output = T>, what: &str) -> T {
    tokio::time::timeout(WAIT, future).await.expect(what)
}

async fn live_client(
    live: &LiveHarness,
    transport: &str,
    group: &str,
    ttl: i64,
    cleanup_timeout: Duration,
) -> Client {
    let config = ClientConfig::new(live.nats_url(), live.http_url())
        .group(group)
        .pid(format!("{group}-{transport}-pid"))
        .ttl(ttl)
        .cleanup_timeout(cleanup_timeout);
    if transport == "nats" {
        let network = Arc::new(
            bounded(
                NatsNetwork::connect(live.nats_url(), group),
                "NATS network connect",
            )
            .await
            .expect("NATS network"),
        );
        Client::with_network(config, network)
    } else {
        bounded(Client::connect(config), "connect client")
            .await
            .expect("connect client")
    }
}

async fn wait_for_stage(
    client: &CancellationClient,
    id: &str,
    stage: CancellationStage,
) -> durable_nats_sdk::cancellation::CancellationStatus {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Ok(status) = bounded(client.get(id), "cancellation read").await {
                if status.cancellation.stage == stage {
                    return status;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("cancellation stage")
}

async fn wait_for_promise(
    promises: &PromiseClient,
    id: &str,
    predicate: impl Fn(&durable_nats_sdk::wire::DurablePromise) -> bool,
) -> durable_nats_sdk::wire::DurablePromise {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Ok(promise) = bounded(promises.get(id), "promise read").await {
                if predicate(&promise) {
                    return promise;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("promise state")
}

async fn exercise_never_acquired(client: &Client, label: &str) {
    let run_id = format!("never-acquired-{label}");
    let cancel_id = format!("cancel-never-{label}");
    bounded(
        client
            .promises()
            .create(CreateOptions::new(&run_id, i64::MAX)),
        "create run",
    )
    .await
    .expect("create run");

    let first = bounded(
        client.cancellations().cancel(
            &run_id,
            CancelOptions::new("user")
                .detail("stop")
                .requester("alice")
                .cancel_id(&cancel_id),
        ),
        "cancel",
    )
    .await
    .expect("cancel");
    assert!(first.created);
    assert_eq!(first.cancellation.winner, CancellationWinner::Canceled);
    assert_eq!(first.cancellation.stage, CancellationStage::Accepted);
    assert_eq!(first.cancellation.effect.certainty, EffectCertainty::None);
    assert_eq!(first.cancellation.reason.version, 1);
    assert_eq!(first.cancellation.reason.code, "user");
    assert_eq!(first.promise.state, "rejected_canceled");

    let retry = bounded(
        client.cancellations().cancel(
            &run_id,
            CancelOptions::new("user")
                .detail("stop")
                .requester("alice")
                .cancel_id(&cancel_id),
        ),
        "cancel retry",
    )
    .await
    .expect("retry");
    assert!(!retry.created);
    assert_eq!(
        retry.cancellation.accepted_at,
        first.cancellation.accepted_at
    );

    let conflict = bounded(
        client.cancellations().cancel(
            &run_id,
            CancelOptions::new("different")
                .detail("changed")
                .requester("alice")
                .cancel_id(&cancel_id),
        ),
        "conflicting cancel",
    )
    .await
    .expect_err("cancel id conflict");
    match conflict {
        ClientError::CancelIdConflict { record, .. } => {
            let record = record.expect("retained cancellation record");
            assert_eq!(record.reason.code, "user");
        }
        other => panic!("unexpected conflict: {other}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn cancel_never_acquired_run_is_idempotent_and_conflicts() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    for transport in ["connect", "nats"] {
        let client = live_client(
            &live,
            transport,
            &format!("cancel-never-{transport}"),
            30_000,
            Duration::from_secs(1),
        )
        .await;
        exercise_never_acquired(&client, transport).await;
    }
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn cancel_after_completion_records_completed_before_cancel() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let client = live_client(
        &live,
        "connect",
        "cancel-completed-first",
        30_000,
        Duration::from_secs(1),
    )
    .await;
    let run_id = "completed-before-cancel";
    bounded(
        client
            .promises()
            .create(CreateOptions::new(run_id, i64::MAX)),
        "create run",
    )
    .await
    .expect("create run");
    bounded(
        client.promises().resolve(run_id, Value::default()),
        "complete run",
    )
    .await
    .expect("complete run");

    let canceled = bounded(
        client
            .cancellations()
            .cancel(run_id, CancelOptions::new("late")),
        "cancel completed run",
    )
    .await
    .expect("cancel completed run");
    assert_eq!(
        canceled.cancellation.winner,
        CancellationWinner::CompletedBeforeCancel
    );
    assert_eq!(canceled.cancellation.root_state, "resolved");
    assert_eq!(canceled.promise.state, "resolved");

    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

async fn exercise_reconcile(client: &Client, label: &str) {
    for (index, (outcome, certainty)) in [
        (ReconcileOutcome::NoEffect, EffectCertainty::None),
        (ReconcileOutcome::EffectKept, EffectCertainty::Completed),
        (ReconcileOutcome::EffectReverted, EffectCertainty::Completed),
    ]
    .into_iter()
    .enumerate()
    {
        let run_id = format!("reconcile-{label}-{index}");
        let cancel_id = format!("cancel-reconcile-{label}-{index}");
        bounded(
            client
                .promises()
                .create(CreateOptions::new(&run_id, i64::MAX)),
            "create run",
        )
        .await
        .expect("create run");
        bounded(
            client
                .cancellations()
                .cancel(&run_id, CancelOptions::new("user").cancel_id(&cancel_id)),
            "cancel",
        )
        .await
        .expect("cancel");

        let status = bounded(
            client
                .cancellations()
                .reconcile(&run_id, ReconcileOptions::new(outcome, "provider evidence")),
            "reconcile",
        )
        .await
        .expect("reconcile");
        assert_eq!(status.cancellation.stage, CancellationStage::Reconciled);
        assert_eq!(status.cancellation.effect.certainty, certainty);
        assert_eq!(
            status.cancellation.reconciliation.as_ref().unwrap().outcome,
            outcome
        );

        let other = match outcome {
            ReconcileOutcome::NoEffect => ReconcileOutcome::EffectKept,
            _ => ReconcileOutcome::NoEffect,
        };
        let conflict = bounded(
            client
                .cancellations()
                .reconcile(&run_id, ReconcileOptions::new(other, "different evidence")),
            "conflicting reconcile",
        )
        .await
        .expect_err("reconcile conflict");
        match conflict {
            ClientError::ReconcileConflict { record, .. } => {
                let record = record.expect("retained reconciliation");
                assert_eq!(record.reconciliation.as_ref().unwrap().outcome, outcome);
            }
            other => panic!("unexpected conflict: {other}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn reconcile_records_effect_outcomes_and_conflicts() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    for transport in ["connect", "nats"] {
        let client = live_client(
            &live,
            transport,
            &format!("cancel-reconcile-{transport}"),
            30_000,
            Duration::from_secs(1),
        )
        .await;
        exercise_reconcile(&client, transport).await;
    }
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn running_handler_observes_cancellation_and_acknowledges_cleanup() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let group = "cancel-running";
    let mut client = live_client(&live, "connect", group, 1_000, Duration::from_secs(1)).await;
    let worker_subject = format!("nats://workers.{group}");
    let work_calls = Arc::new(AtomicUsize::new(0));
    let steps_at_observation = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(AtomicBool::new(false));
    let hook_calls = Arc::new(AtomicUsize::new(0));

    let calls = work_calls.clone();
    client.register("work", move |_ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Value::default())
        }
    });

    let observed_in_handler = observed.clone();
    let final_steps = steps_at_observation.clone();
    let calls_in_handler = work_calls.clone();
    let hooks = hook_calls.clone();
    client.register("loop", move |ctx, _args| {
        let observed = observed_in_handler.clone();
        let final_steps = final_steps.clone();
        let calls = calls_in_handler.clone();
        let hooks = hooks.clone();
        async move {
            ctx.on_cleanup(move || {
                let hooks = hooks.clone();
                async move {
                    hooks.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, String>(CancelEffect::new(
                        EffectCertainty::Completed,
                        "cleanup-receipt",
                    ))
                }
            })?;
            loop {
                match ctx.step("work", vec![]).await {
                    Ok(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                    Err(error) => {
                        if !ctx.is_canceled() {
                            return Err(error);
                        }
                        match ctx.now().await {
                            Err(ClientError::RunCanceled { .. }) => {
                                final_steps.store(calls.load(Ordering::SeqCst), Ordering::SeqCst);
                                observed.store(true, Ordering::SeqCst);
                                return Err(error);
                            }
                            _ => return Err(error),
                        }
                    }
                }
            }
        }
    });

    let cancellations = client.cancellations();
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let run_id = "cancel-running-run";
    bounded(
        promises.create(
            CreateOptions::new(run_id, i64::MAX)
                .tag("workflow:target", worker_subject)
                .tag("workflow:fn", "loop"),
        ),
        "create run",
    )
    .await
    .expect("create run");

    tokio::time::timeout(WAIT, async {
        while work_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("handler started");

    bounded(
        cancellations.cancel(run_id, CancelOptions::new("user").detail("stop")),
        "cancel",
    )
    .await
    .expect("cancel");
    tokio::time::timeout(WAIT, async {
        while !observed.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("worker observed cancellation");

    let status = wait_for_stage(&cancellations, run_id, CancellationStage::Acknowledged).await;
    assert_eq!(status.cancellation.winner, CancellationWinner::Canceled);
    let worker_ack = status.cancellation.worker.as_ref().expect("worker ack");
    assert_eq!(worker_ack.cleanup.outcome, CleanupOutcome::Completed);
    assert_eq!(worker_ack.effect.certainty, EffectCertainty::Completed);
    assert_eq!(
        worker_ack.effect.evidence.as_deref(),
        Some("cleanup-receipt")
    );
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        work_calls.load(Ordering::SeqCst),
        steps_at_observation.load(Ordering::SeqCst)
    );
    assert_eq!(status.promise.state, "rejected_canceled");

    worker.abort();
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn canceled_run_with_a_pending_effect_reports_unknown_certainty() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let group = "cancel-effect";
    let mut client = live_client(&live, "connect", group, 30_000, Duration::from_secs(1)).await;
    let worker_subject = format!("nats://workers.{group}");
    let started = Arc::new(AtomicBool::new(false));
    let started_in_handler = started.clone();
    client.register_with_options(
        "effect",
        move |_ctx, _args| {
            let started = started_in_handler.clone();
            async move {
                started.store(true, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(Value::default())
            }
        },
        RegistrationOptions::new().idempotent(false),
    );

    let cancellations = client.cancellations();
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let run_id = "cancel-effect-root";
    bounded(
        promises.create(
            CreateOptions::new(run_id, i64::MAX)
                .tag("workflow:target", worker_subject)
                .tag("workflow:fn", "effect"),
        ),
        "create effect run",
    )
    .await
    .expect("create effect run");
    tokio::time::timeout(WAIT, async {
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("effect handler started");

    let canceled = bounded(
        cancellations.cancel(run_id, CancelOptions::new("user")),
        "cancel effect run",
    )
    .await
    .expect("cancel effect run");
    assert_eq!(canceled.cancellation.winner, CancellationWinner::Canceled);
    assert_eq!(canceled.promise.state, "rejected_canceled");
    assert_eq!(
        canceled.cancellation.effect.certainty,
        EffectCertainty::Unknown
    );

    worker.abort();
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn cleanup_hook_outcomes_are_recorded_without_changing_the_run_state() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let group = "cancel-cleanup";
    let mut client = live_client(&live, "connect", group, 1_000, Duration::from_millis(50)).await;
    let worker_subject = format!("nats://workers.{group}");
    let started = Arc::new(AtomicUsize::new(0));

    client.register("work", |_ctx, _args| async move { Ok(Value::default()) });
    let started_in_handler = started.clone();
    client.register("cleanup-case", move |ctx, args| {
        let started = started_in_handler.clone();
        async move {
            let mode: String = codec::decode(&args[0])?.unwrap_or_default();
            match mode.as_str() {
                "throw" => ctx.on_cleanup(|| async { Err::<(), _>("cleanup failed") })?,
                "timeout" => ctx.on_cleanup(|| async {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    Ok::<_, String>(())
                })?,
                _ => {}
            }
            started.fetch_add(1, Ordering::SeqCst);
            loop {
                match ctx.step("work", vec![]).await {
                    Ok(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                    Err(error) => return Err(error),
                }
            }
        }
    });

    let cancellations = client.cancellations();
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;

    for (index, (mode, expected)) in [
        ("throw", CleanupOutcome::Failed),
        ("timeout", CleanupOutcome::TimedOut),
        ("none", CleanupOutcome::Skipped),
    ]
    .into_iter()
    .enumerate()
    {
        let run_id = format!("cleanup-{mode}");
        bounded(
            promises.create(
                CreateOptions::new(&run_id, i64::MAX)
                    .param(codec::encode(&mode).expect("encode mode"))
                    .tag("workflow:target", worker_subject.clone())
                    .tag("workflow:fn", "cleanup-case"),
            ),
            "create cleanup run",
        )
        .await
        .expect("create cleanup run");
        tokio::time::timeout(WAIT, async {
            while started.load(Ordering::SeqCst) <= index {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("cleanup handler started");

        bounded(
            cancellations.cancel(&run_id, CancelOptions::new("user")),
            "cancel cleanup run",
        )
        .await
        .expect("cancel cleanup run");
        let status = wait_for_stage(&cancellations, &run_id, CancellationStage::Acknowledged).await;
        let worker_ack = status.cancellation.worker.as_ref().expect("worker ack");
        assert_eq!(worker_ack.cleanup.outcome, expected, "{mode}");
        if expected == CleanupOutcome::Skipped {
            assert_eq!(worker_ack.effect.certainty, EffectCertainty::Unknown);
        }
        assert_eq!(status.promise.state, "rejected_canceled");
        let stored = bounded(promises.get(&run_id), "stored run")
            .await
            .expect("stored run");
        assert_eq!(stored.state, "rejected_canceled");
    }

    worker.abort();
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn cancel_propagates_to_normal_children_and_leaves_detached_children_pending() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let group = "cancel-propagation";
    let mut client = live_client(&live, "connect", group, 1_000, Duration::from_secs(1)).await;
    let worker_subject = format!("nats://workers.{group}");

    client.register("child", |_ctx, args| async move {
        let mode: String = codec::decode(&args[0])?.unwrap_or_default();
        if mode == "detached" {
            tokio::time::sleep(Duration::from_secs(3)).await;
        } else {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
        Ok(Value::default())
    });
    client.register("parent", |ctx, _args| async move {
        ctx.detached("child", vec![codec::encode(&"detached")?])
            .await?;
        ctx.step("child", vec![codec::encode(&"normal")?]).await?;
        Ok(Value::default())
    });

    let cancellations = client.cancellations();
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let run_id = "cancel-propagation-root";
    bounded(
        promises.create(
            CreateOptions::new(run_id, i64::MAX)
                .tag("workflow:target", worker_subject)
                .tag("workflow:fn", "parent"),
        ),
        "create parent",
    )
    .await
    .expect("create parent");

    wait_for_promise(&promises, "cancel-propagation-root/0", |_| true).await;
    wait_for_promise(&promises, "cancel-propagation-root/1", |_| true).await;
    let canceled = bounded(
        cancellations.cancel(run_id, CancelOptions::new("cascade")),
        "cancel parent",
    )
    .await
    .expect("cancel parent");
    assert_eq!(canceled.cancellation.winner, CancellationWinner::Canceled);

    let normal = bounded(promises.get("cancel-propagation-root/1"), "normal child")
        .await
        .expect("normal child");
    assert_eq!(normal.state, "rejected_canceled");
    let child_record = bounded(
        cancellations.get("cancel-propagation-root/1"),
        "child cancellation",
    )
    .await
    .expect("child cancellation");
    assert_eq!(
        child_record.cancellation.winner,
        CancellationWinner::Canceled
    );
    assert_eq!(child_record.cancellation.root_id, run_id);
    assert_eq!(
        child_record.cancellation.root_cancel_id,
        canceled.cancellation.cancel_id
    );

    let detached = bounded(promises.get("cancel-propagation-root/0"), "detached child")
        .await
        .expect("detached child");
    assert_eq!(detached.state, "pending");
    assert!(bounded(
        cancellations.get("cancel-propagation-root/0"),
        "detached child cancellation",
    )
    .await
    .is_err());

    let detached = wait_for_promise(&promises, "cancel-propagation-root/0", |promise| {
        promise.state == "resolved"
    })
    .await;
    assert_eq!(detached.state, "resolved");

    worker.abort();
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn late_child_create_is_fenced_with_typed_parent_canceled() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let group = "cancel-fence";
    let mut client = live_client(&live, "connect", group, 30_000, Duration::from_secs(1)).await;
    let worker_subject = format!("nats://workers.{group}");
    let started = Arc::new(AtomicBool::new(false));
    let proceed = Arc::new(Notify::new());
    let observed = Arc::new(Mutex::new(None::<(String, String)>));

    let started_in_handler = started.clone();
    let proceed_in_handler = proceed.clone();
    let observed_in_handler = observed.clone();
    client.register("fence", move |ctx, _args| {
        let started = started_in_handler.clone();
        let proceed = proceed_in_handler.clone();
        let observed = observed_in_handler.clone();
        async move {
            started.store(true, Ordering::SeqCst);
            proceed.notified().await;
            let parent_error = match ctx.step("child", vec![]).await {
                Err(ClientError::ParentCanceled { parent_id }) => parent_id,
                Err(other) => panic!("unexpected child error: {other}"),
                Ok(_) => panic!("child create unexpectedly succeeded"),
            };
            let next = match ctx.now().await {
                Err(ClientError::RunCanceled { .. }) => "run_canceled".to_owned(),
                Err(other) => panic!("unexpected next operation error: {other}"),
                Ok(_) => panic!("next operation unexpectedly succeeded"),
            };
            *observed.lock().unwrap() = Some((parent_error, next));
            Ok(Value::default())
        }
    });

    let cancellations = client.cancellations();
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let run_id = "cancel-fence-root";
    bounded(
        promises.create(
            CreateOptions::new(run_id, i64::MAX)
                .tag("workflow:target", worker_subject)
                .tag("workflow:fn", "fence"),
        ),
        "create fence run",
    )
    .await
    .expect("create fence run");

    tokio::time::timeout(WAIT, async {
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fence handler started");
    bounded(
        cancellations.cancel(run_id, CancelOptions::new("user")),
        "cancel fence run",
    )
    .await
    .expect("cancel fence run");
    proceed.notify_one();

    let observed = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(observed) = observed.lock().unwrap().clone() {
                return observed;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fenced child observation");
    assert_eq!(observed.0, run_id);
    assert_eq!(observed.1, "run_canceled");
    assert!(
        bounded(promises.get("cancel-fence-root/0"), "fenced child absence",)
            .await
            .is_err()
    );

    worker.abort();
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live broker and pre-built durable-nats binary"]
async fn late_completion_discovers_cancellation_and_acknowledges_once() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let group = "cancel-late";
    let mut client = live_client(&live, "connect", group, 30_000, Duration::from_secs(1)).await;
    let worker_subject = format!("nats://workers.{group}");
    let started = Arc::new(AtomicBool::new(false));
    let finish = Arc::new(Notify::new());

    let started_in_handler = started.clone();
    let finish_in_handler = finish.clone();
    client.register("finish-late", move |_ctx, _args| {
        let started = started_in_handler.clone();
        let finish = finish_in_handler.clone();
        async move {
            started.store(true, Ordering::SeqCst);
            finish.notified().await;
            codec::encode(&"finished")
        }
    });

    let cancellations = client.cancellations();
    let promises = client.promises();
    let worker = tokio::spawn(async move { client.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let run_id = "cancel-late-root";
    bounded(
        promises.create(
            CreateOptions::new(run_id, i64::MAX)
                .tag("workflow:target", worker_subject)
                .tag("workflow:fn", "finish-late"),
        ),
        "create late run",
    )
    .await
    .expect("create late run");

    tokio::time::timeout(WAIT, async {
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("late handler started");
    bounded(
        cancellations.cancel(run_id, CancelOptions::new("user")),
        "cancel late run",
    )
    .await
    .expect("cancel late run");
    finish.notify_one();

    let status = wait_for_stage(&cancellations, run_id, CancellationStage::Acknowledged).await;
    let worker_ack = status.cancellation.worker.as_ref().expect("worker ack");
    assert_eq!(worker_ack.cleanup.outcome, CleanupOutcome::Skipped);
    assert_eq!(worker_ack.effect.certainty, EffectCertainty::Unknown);
    assert!(status.cancellation.ack_digest.is_some());
    assert_eq!(status.promise.state, "rejected_canceled");
    let first_ack = status.cancellation.acknowledged_at;
    let reread = bounded(cancellations.get(run_id), "reread cancellation")
        .await
        .expect("reread cancellation");
    assert_eq!(reread.cancellation.acknowledged_at, first_ack);

    worker.abort();
    bounded(live.close(), "live harness cleanup")
        .await
        .expect("live harness cleanup");
}
