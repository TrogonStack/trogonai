//! `ctx.now()`, `ctx.random()` and `ctx.uuid()`: recorded values, replay,
//! identity checks, the replay debugger and the reserved name prefix. All run
//! against `LocalNetwork`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::{CallKind, DependencyMap};
use durable_nats_sdk::durable::ChildIdentity;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::{
    EpochMillis, UnitInterval, Uuid, NOW_FUNCTION, RANDOM_FUNCTION, UUID_FUNCTION,
};
use durable_nats_sdk::replay::{replay, ReplayOutcome, StoredOutcome};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, RegistrationOptions, Registry};

struct Harness {
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
        Self {
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    async fn start(&self, id: &str, fn_name: &str) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", fn_name),
            )
            .await
            .expect("create root");
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) {
        let resp = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        let version = resp.data["task"]["version"].as_i64().unwrap() as i32;
        process_task(
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
        .expect("process_task");
    }

    async fn promise(&self, id: &str) -> durable_nats_sdk::wire::DurablePromise {
        self.promises.get(id).await.expect("get promise")
    }
}

fn no_retry() -> RegistrationOptions {
    RegistrationOptions::new().retry_policy(RetryPolicy::no_retry())
}

fn text(s: &str) -> Value {
    codec::encode(&s).unwrap()
}

type Seen = Arc<Mutex<Vec<(EpochMillis, UnitInterval)>>>;

fn recording_registry(seen: Seen) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register_with_options(
        "wf",
        move |ctx, _| {
            let seen = seen.clone();
            async move {
                let now = ctx.now().await?;
                let random = ctx.random().await?;
                seen.lock().unwrap().push((now, random));
                ctx.sleep(Duration::from_secs(3600)).await?;
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    Arc::new(registry)
}

fn uuid_registry(seen: Arc<Mutex<Vec<Uuid>>>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register_with_options(
        "wf",
        move |ctx, _| {
            let seen = seen.clone();
            async move {
                let value = ctx.uuid().await?;
                seen.lock().unwrap().push(value);
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    Arc::new(registry)
}

#[tokio::test]
async fn first_run_records_both_values_as_child_promises() {
    let h = Harness::new();
    let seen: Seen = Default::default();
    h.start("rec", "wf").await;
    h.run(&recording_registry(seen.clone()), "rec").await;

    let (now, random) = seen.lock().unwrap()[0];
    let now_promise = h.promise("rec/0").await;
    let random_promise = h.promise("rec/1").await;

    assert!(now_promise.is_resolved() && random_promise.is_resolved());
    assert_eq!(
        ChildIdentity::of(&now_promise),
        ChildIdentity::Function(NOW_FUNCTION.to_owned())
    );
    assert_eq!(
        ChildIdentity::of(&random_promise),
        ChildIdentity::Function(RANDOM_FUNCTION.to_owned())
    );
    assert_eq!(
        codec::decode::<EpochMillis>(&now_promise.value).unwrap(),
        Some(now)
    );
    assert_eq!(
        codec::decode::<UnitInterval>(&random_promise.value).unwrap(),
        Some(random)
    );
    assert!((0.0..1.0).contains(&random.as_f64()));
    assert!(now.as_i64() > 1_600_000_000_000);
}

#[tokio::test]
async fn replay_returns_the_stored_values() {
    let h = Harness::new();
    let seen: Seen = Default::default();
    let registry = recording_registry(seen.clone());
    h.start("again", "wf").await;
    h.run(&registry, "again").await;
    h.promises
        .resolve("again/2", Value::default())
        .await
        .expect("fire timer");

    tokio::time::sleep(Duration::from_millis(5)).await;
    h.run(&registry, "again").await;

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
}

#[tokio::test]
async fn swapping_now_for_a_step_is_nondeterminism() {
    let h = Harness::new();
    let seen: Seen = Default::default();
    h.start("swap", "wf").await;
    h.run(&recording_registry(seen), "swap").await;
    h.promises
        .resolve("swap/2", Value::default())
        .await
        .expect("fire timer");

    let observed = Arc::new(Mutex::new(None));
    let observed_in = observed.clone();
    let mut v2 = Registry::new();
    v2.register("a", |_, _| async { Ok(text("a")) });
    v2.register_with_options(
        "wf",
        move |ctx, _| {
            let observed = observed_in.clone();
            async move {
                let r = ctx.step("a", vec![]).await;
                *observed.lock().unwrap() = Some(r);
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    h.run(&Arc::new(v2), "swap").await;

    let outcome = observed.lock().unwrap().take();
    match outcome {
        Some(Err(durable_nats_sdk::error::ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        })) => {
            assert_eq!(child_id, "swap/0");
            assert_eq!(expected, ChildIdentity::Function(NOW_FUNCTION.to_owned()));
            assert_eq!(found, ChildIdentity::Function("a".to_owned()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
}

#[tokio::test]
async fn swapping_now_for_random_is_nondeterminism() {
    let h = Harness::new();
    let seen: Seen = Default::default();
    h.start("nr", "wf").await;
    h.run(&recording_registry(seen), "nr").await;
    h.promises
        .resolve("nr/2", Value::default())
        .await
        .expect("fire timer");

    let observed = Arc::new(Mutex::new(None));
    let observed_in = observed.clone();
    let mut v2 = Registry::new();
    v2.register_with_options(
        "wf",
        move |ctx, _| {
            let observed = observed_in.clone();
            async move {
                let r = ctx.random().await;
                *observed.lock().unwrap() = Some(r.is_err());
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    h.run(&Arc::new(v2), "nr").await;
    assert_eq!(*observed.lock().unwrap(), Some(true));
}

#[tokio::test]
async fn replay_debugger_returns_stored_values_and_reports_missing_ones_as_new_effects() {
    let h = Harness::new();
    let seen: Seen = Default::default();
    h.start("dbg", "wf").await;
    h.run(&recording_registry(seen), "dbg").await;

    let mut same = Registry::new();
    same.register("wf", |ctx, _| async move {
        ctx.now().await?;
        ctx.random().await?;
        Ok(text("done"))
    });
    let report = replay(h.transport.clone(), &same, "dbg").await.unwrap();
    assert!(matches!(report.outcome, ReplayOutcome::Diverged { .. }));
    assert_eq!(report.calls.len(), 2);
    assert_eq!(report.calls[0].kind, CallKind::Now);
    assert_eq!(report.calls[1].kind, CallKind::Random);
    assert!(matches!(report.calls[0].stored, StoredOutcome::Resolved(_)));

    let mut longer = Registry::new();
    longer.register("wf", |ctx, _| async move {
        ctx.now().await?;
        ctx.random().await?;
        ctx.sleep(Duration::from_secs(3600)).await?;
        ctx.now().await?;
        ctx.random().await?;
        ctx.now().await?;
        Ok(text("done"))
    });
    let report = replay(h.transport.clone(), &longer, "dbg").await.unwrap();
    match report.outcome {
        ReplayOutcome::Frontier { ref child_id } => assert_eq!(child_id, "dbg/2"),
        other => panic!("expected frontier, got {other:?}"),
    }
}

#[tokio::test]
async fn replay_debugger_reports_new_effect_when_the_value_was_never_recorded() {
    let h = Harness::new();
    h.start("fresh", "wf").await;

    let mut registry = Registry::new();
    registry.register("wf", |ctx, _| async move {
        ctx.now().await?;
        Ok(text("done"))
    });
    let report = replay(h.transport.clone(), &registry, "fresh")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::NewEffect { ref child_id } => assert_eq!(child_id, "fresh/0"),
        other => panic!("expected new effect, got {other:?}"),
    }
    assert!(matches!(report.calls[0].stored, StoredOutcome::Absent));
    assert!(h.promises.get("fresh/0").await.is_err());
}

#[tokio::test]
async fn replay_debugger_reports_divergence_when_now_meets_another_call() {
    let h = Harness::new();
    let seen: Seen = Default::default();
    h.start("div", "wf").await;
    h.run(&recording_registry(seen), "div").await;

    let mut swapped = Registry::new();
    swapped.register("wf", |ctx, _| async move {
        ctx.sleep(Duration::from_secs(1)).await?;
        Ok(text("done"))
    });
    let report = replay(h.transport.clone(), &swapped, "div").await.unwrap();
    assert!(matches!(report.outcome, ReplayOutcome::Diverged { .. }));
}

#[tokio::test]
async fn uuid_is_canonical_version_4_and_journaled() {
    let h = Harness::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    h.start("uuid", "wf").await;
    h.run(&uuid_registry(seen.clone()), "uuid").await;

    let value = seen.lock().unwrap()[0].clone();
    let child = h.promise("uuid/0").await;
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function(UUID_FUNCTION.to_owned())
    );
    assert_eq!(
        codec::decode::<Uuid>(&child.value).unwrap(),
        Some(value.clone())
    );
    assert!(Uuid::new(value.as_str()).is_some());
    assert_eq!(value.as_str().len(), 36);
    assert_eq!(&value.as_str()[14..15], "4");
    assert!(matches!(&value.as_str()[19..20], "8" | "9" | "a" | "b"));
}

#[tokio::test]
async fn replay_debugger_reports_uuid_calls() {
    let h = Harness::new();
    let registry = uuid_registry(Arc::new(Mutex::new(Vec::new())));
    h.start("uuid-debug", "wf").await;
    h.run(&registry, "uuid-debug").await;

    let report = replay(h.transport.clone(), &registry, "uuid-debug")
        .await
        .unwrap();

    assert!(matches!(report.outcome, ReplayOutcome::Completed { .. }));
    assert_eq!(report.calls.len(), 1);
    assert_eq!(report.calls[0].kind, CallKind::Uuid);
    assert_eq!(report.calls[0].function.as_deref(), Some(UUID_FUNCTION));
    assert!(matches!(report.calls[0].stored, StoredOutcome::Resolved(_)));
}

#[tokio::test]
async fn swapping_uuid_for_a_step_is_nondeterminism_in_both_directions() {
    for uuid_first in [true, false] {
        let h = Harness::new();
        let id = if uuid_first { "uuid-step" } else { "step-uuid" };
        let mut first = Registry::new();
        first.register("a", |_, _| async { Ok(text("a")) });
        first.register_with_options(
            "wf",
            move |ctx, _| async move {
                if uuid_first {
                    ctx.uuid().await?;
                } else {
                    ctx.step("a", vec![]).await?;
                }
                ctx.sleep(Duration::from_secs(3600)).await?;
                Ok(text("done"))
            },
            no_retry(),
        );
        h.start(id, "wf").await;
        h.run(&Arc::new(first), id).await;
        h.promises
            .resolve(&format!("{id}/1"), Value::default())
            .await
            .expect("fire timer");

        let observed = Arc::new(Mutex::new(None));
        let observed_in = observed.clone();
        let mut second = Registry::new();
        second.register("a", |_, _| async { Ok(text("a")) });
        second.register_with_options(
            "wf",
            move |ctx, _| {
                let observed = observed_in.clone();
                async move {
                    let result = if uuid_first {
                        ctx.step("a", vec![]).await.map(|_| ())
                    } else {
                        ctx.uuid().await.map(|_| ())
                    };
                    *observed.lock().unwrap() = Some(result);
                    Ok(text("done"))
                }
            },
            no_retry(),
        );
        h.run(&Arc::new(second), id).await;

        let expected_name = if uuid_first { UUID_FUNCTION } else { "a" };
        let found_name = if uuid_first { "a" } else { UUID_FUNCTION };
        let outcome = observed.lock().unwrap().take();
        match outcome {
            Some(Err(durable_nats_sdk::error::ClientError::Nondeterminism {
                child_id,
                expected,
                found,
            })) => {
                assert_eq!(child_id, format!("{id}/0"));
                assert_eq!(expected, ChildIdentity::Function(expected_name.to_owned()));
                assert_eq!(found, ChildIdentity::Function(found_name.to_owned()));
            }
            other => panic!("expected nondeterminism, got {other:?}"),
        };
    }
}

#[test]
#[should_panic(expected = "reserved prefix")]
fn registering_a_reserved_name_is_rejected() {
    let mut registry = Registry::new();
    registry.register("durable-nats:custom", |_, _| async { Ok(Value::default()) });
}

#[test]
#[should_panic(expected = "reserved prefix")]
fn registering_a_reserved_name_with_options_is_rejected() {
    let mut registry = Registry::new();
    registry.register_with_options(
        "durable-nats:now",
        |_, _| async { Ok(Value::default()) },
        no_retry(),
    );
}
