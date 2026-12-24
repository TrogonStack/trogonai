//! Replay contract tests: divergence, interrupted effects, versioning, and the
//! replay debugger. All run against `LocalNetwork`, no Docker or NATS needed.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::durable::ChildIdentity;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::replay::{replay, ReplayOutcome, StoredOutcome};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, RegistrationOptions, Registry};
use futures::Stream;
use std::pin::Pin;
use std::time::Duration;

struct Harness {
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        Self::over(Arc::new(LocalNetwork::new()))
    }

    fn over(network: Arc<dyn Network>) -> Self {
        let transport = Arc::new(Transport::new(network, "test"));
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

    async fn task(&self, id: &str) -> (String, i32) {
        let resp = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        (
            resp.data["task"]["state"].as_str().unwrap().to_owned(),
            resp.data["task"]["version"].as_i64().unwrap() as i32,
        )
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) {
        let (_, version) = self.task(id).await;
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

fn text(s: &str) -> Value {
    codec::encode(&s).unwrap()
}

fn no_retry() -> RegistrationOptions {
    RegistrationOptions::new().retry_policy(RetryPolicy::no_retry())
}

fn echo(registry: &mut Registry, name: &'static str) {
    registry.register(name, move |_ctx, _args| async move { Ok(text(name)) });
}

// ─── Divergence ──────────────────────────────────────────────────────────────

/// Old code: step "a", then sleep (suspends). The timer is then fired.
async fn journal_step_then_sleep(h: &Harness, id: &str) {
    let mut v1 = Registry::new();
    echo(&mut v1, "a");
    v1.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.step("a", vec![]).await?;
            ctx.sleep(Duration::from_secs(3600)).await?;
            Ok(text("done"))
        },
        no_retry(),
    );
    h.start(id, "wf").await;
    h.run(&Arc::new(v1), id).await;
    h.promises
        .resolve(&format!("{id}/1"), Value::default())
        .await
        .expect("fire timer");
}

#[tokio::test]
async fn step_sleep_swap_diverges_and_releases_the_task() {
    let h = Harness::new();
    journal_step_then_sleep(&h, "swap").await;

    let seen = Arc::new(Mutex::new(None));
    let seen_in = seen.clone();
    let mut v2 = Registry::new();
    echo(&mut v2, "a");
    v2.register_with_options(
        "wf",
        move |ctx, _| {
            let seen = seen_in.clone();
            async move {
                let r = ctx.sleep(Duration::from_secs(3600)).await;
                *seen.lock().unwrap() = Some(format!("{r:?}"));
                r?;
                ctx.step("a", vec![]).await?;
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    h.run(&Arc::new(v2), "swap").await;

    let observed = seen.lock().unwrap().clone().expect("sleep ran");
    assert!(observed.contains("Nondeterminism"), "got {observed}");
    assert!(observed.contains("swap/0"), "got {observed}");
    assert!(observed.contains("Function(\"a\")"), "got {observed}");
    assert!(observed.contains("Timer"), "got {observed}");

    assert!(h.promise("swap").await.is_pending(), "root must not settle");
    assert!(
        h.promise("swap/0").await.is_resolved(),
        "stored child untouched"
    );
    assert_eq!(h.task("swap").await.0, "pending", "task released");
}

#[tokio::test]
async fn function_rename_diverges() {
    let h = Harness::new();
    journal_step_then_sleep(&h, "rename").await;

    let mut v2 = Registry::new();
    echo(&mut v2, "a2");
    v2.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.step("a2", vec![]).await?;
            Ok(text("done"))
        },
        no_retry(),
    );
    h.run(&Arc::new(v2), "rename").await;

    assert!(h.promise("rename").await.is_pending());
    assert_eq!(h.task("rename").await.0, "pending");
}

#[tokio::test]
async fn divergence_does_not_consume_the_retry_policy() {
    let h = Harness::new();
    journal_step_then_sleep(&h, "noretry").await;

    let attempts = Arc::new(AtomicU32::new(0));
    let counted = attempts.clone();
    let mut v2 = Registry::new();
    echo(&mut v2, "a2");
    v2.register_with_options(
        "wf",
        move |ctx, _| {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                ctx.step("a2", vec![]).await?;
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    let v2 = Arc::new(v2);

    for _ in 0..3 {
        h.run(&v2, "noretry").await;
        assert!(h.promise("noretry").await.is_pending());
        assert_eq!(h.task("noretry").await.0, "pending");
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    let mut fixed = Registry::new();
    echo(&mut fixed, "a");
    fixed.register("wf", |ctx, _| async move {
        ctx.step("a", vec![]).await?;
        ctx.sleep(Duration::from_secs(3600)).await?;
        Ok(text("done"))
    });
    h.run(&Arc::new(fixed), "noretry").await;
    assert!(
        h.promise("noretry").await.is_resolved(),
        "corrected deploy resumes the run"
    );
}

#[tokio::test]
async fn divergence_found_when_create_returns_an_existing_child() {
    let h = Harness::new();
    h.start("late", "wf").await;
    h.promises
        .create(
            CreateOptions::new("late/0", i64::MAX)
                .tag("workflow:target", "other")
                .tag("workflow:branch", "late"),
        )
        .await
        .unwrap();

    let ctx_cache = Arc::new(durable_nats_sdk::durable::EffectsCache::new());
    let ctx = durable_nats_sdk::context::Context::new(
        "late",
        1,
        0,
        ctx_cache,
        Arc::new(durable_nats_sdk::durable::ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        h.transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    let err = ctx.step("a", vec![]).await.unwrap_err();
    match err {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "late/0");
            assert_eq!(expected, ChildIdentity::Function("other".to_owned()));
            assert_eq!(found, ChildIdentity::Function("a".to_owned()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
    assert!(h.promise("late/0").await.is_pending(), "child untouched");
}

#[tokio::test]
async fn inline_results_keep_their_identity_in_the_cache() {
    let h = Harness::new();
    h.start("inl", "wf").await;
    let mut registry = Registry::new();
    echo(&mut registry, "a");
    let cache = Arc::new(durable_nats_sdk::durable::EffectsCache::new());
    let ctx = durable_nats_sdk::context::Context::new(
        "inl",
        1,
        0,
        cache.clone(),
        Arc::new(durable_nats_sdk::durable::ChildIdSequencer::new()),
        Arc::new(registry),
        h.transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    ctx.step("a", vec![]).await.unwrap();
    let cached = cache.get("inl/0").await.expect("cached");
    assert_eq!(
        ChildIdentity::of(&cached),
        ChildIdentity::Function("a".to_owned())
    );
}

// ─── Interrupted ─────────────────────────────────────────────────────────────

async fn open_child(h: &Harness, id: &str, target: &str) {
    h.promises
        .create(
            CreateOptions::new(id, i64::MAX)
                .tag("workflow:target", target)
                .tag("workflow:branch", id.rsplit_once('/').unwrap().0),
        )
        .await
        .unwrap();
}

fn catch_interrupted(registry: &mut Registry) {
    registry.register("wf", |ctx, _| async move {
        match ctx.step("charge", vec![]).await {
            Err(ClientError::Interrupted { child_id }) => {
                Ok(text(&format!("interrupted:{child_id}")))
            }
            Ok(_) => Ok(text("ran")),
            Err(e) => Err(e),
        }
    });
}

#[tokio::test]
async fn inline_pending_child_of_a_non_idempotent_function_is_interrupted() {
    let h = Harness::new();
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register_with_options(
        "charge",
        move |_ctx, _| {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(text("charged"))
            }
        },
        RegistrationOptions::new().not_idempotent(),
    );
    catch_interrupted(&mut registry);

    h.start("inline-int", "wf").await;
    open_child(&h, "inline-int/0", "charge").await;
    h.run(&Arc::new(registry), "inline-int").await;

    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "function must not run again"
    );
    let child = h.promise("inline-int/0").await;
    assert!(child.is_rejected());
    assert_eq!(
        child
            .value
            .headers
            .as_ref()
            .and_then(|m| m.get("workflow:error"))
            .map(String::as_str),
        Some("interrupted")
    );
    let root = h.promise("inline-int").await;
    assert_eq!(
        codec::decode::<String>(&root.value).unwrap().unwrap(),
        "interrupted:inline-int/0"
    );
}

#[tokio::test]
async fn inline_pending_child_of_an_idempotent_function_runs_again() {
    let h = Harness::new();
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register("charge", move |_ctx, _| {
        let counted = counted.clone();
        async move {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(text("charged"))
        }
    });
    catch_interrupted(&mut registry);

    h.start("inline-idem", "wf").await;
    open_child(&h, "inline-idem/0", "charge").await;
    h.run(&Arc::new(registry), "inline-idem").await;

    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(h.promise("inline-idem/0").await.is_resolved());
    let root = h.promise("inline-idem").await;
    assert_eq!(
        codec::decode::<String>(&root.value).unwrap().unwrap(),
        "ran"
    );
}

#[tokio::test]
async fn interrupted_rejection_in_the_journal_maps_to_the_interrupted_error() {
    let h = Harness::new();
    let mut registry = Registry::new();
    catch_interrupted(&mut registry);
    h.start("stored-int", "wf").await;
    open_child(&h, "stored-int/0", "charge").await;
    h.promises
        .reject(
            "stored-int/0",
            durable_nats_sdk::durable::interrupted_value(),
        )
        .await
        .unwrap();
    h.run(&Arc::new(registry), "stored-int").await;
    let root = h.promise("stored-int").await;
    assert_eq!(
        codec::decode::<String>(&root.value).unwrap().unwrap(),
        "interrupted:stored-int/0"
    );
}

#[tokio::test]
async fn task_path_marker_left_pending_reports_interrupted_without_running() {
    let h = Harness::new();
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register_with_options(
        "pay",
        move |_ctx, _| {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(text("paid"))
            }
        },
        RegistrationOptions::new().not_idempotent(),
    );

    h.start("pay-1", "pay").await;
    h.promises
        .create(CreateOptions::new("pay-1/inflight/0", i64::MAX).tag("workflow:marker", "inflight"))
        .await
        .unwrap();
    h.run(&Arc::new(registry), "pay-1").await;

    assert_eq!(runs.load(Ordering::SeqCst), 0);
    let root = h.promise("pay-1").await;
    assert!(root.is_rejected());
    assert_eq!(
        root.value
            .headers
            .as_ref()
            .and_then(|m| m.get("workflow:error"))
            .map(String::as_str),
        Some("interrupted")
    );
    assert!(
        h.promise("pay-1/inflight/0").await.is_resolved(),
        "stale marker resolved"
    );
}

#[tokio::test]
async fn task_path_marker_is_created_and_resolved_around_each_attempt() {
    let h = Harness::new();
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register_with_options(
        "pay",
        move |_ctx, _| {
            let counted = counted.clone();
            async move {
                if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(ClientError::Rejected("declined".to_owned()));
                }
                Ok(text("paid"))
            }
        },
        RegistrationOptions::new()
            .not_idempotent()
            .retry_policy(RetryPolicy {
                max_attempts: 3,
                base_delay_ms: 0,
                max_delay_ms: 0,
                multiplier: 1.0,
                policy_id: None,
            }),
    );
    let registry = Arc::new(registry);

    h.start("pay-2", "pay").await;
    h.run(&registry, "pay-2").await;
    let first = h.promise("pay-2/inflight/0").await;
    assert!(
        first.is_resolved(),
        "marker resolved after a failed attempt"
    );
    assert_eq!(
        first.tags.get("workflow:marker").map(String::as_str),
        Some("inflight")
    );
    assert!(!first.tags.contains_key("workflow:target"));
    assert_eq!(first.timeout_at, i64::MAX);

    h.run(&registry, "pay-2").await;
    assert!(h.promise("pay-2/inflight/1").await.is_resolved());
    assert!(h.promise("pay-2").await.is_resolved());
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn idempotent_function_creates_no_markers() {
    let h = Harness::new();
    let mut registry = Registry::new();
    echo(&mut registry, "plain");
    h.start("plain-1", "plain").await;
    h.run(&Arc::new(registry), "plain-1").await;
    assert!(h.promise("plain-1").await.is_resolved());
    let err = h.promises.get("plain-1/inflight/0").await.unwrap_err();
    assert!(matches!(err, ClientError::ServerError { code: 404, .. }));
}

// ─── Versioning ──────────────────────────────────────────────────────────────

fn record_version(
    registry: &mut Registry,
    seen: Arc<Mutex<Vec<u32>>>,
    change: &'static str,
    latest: u32,
    steps_first: u32,
) {
    registry.register("wf", move |ctx, _| {
        let seen = seen.clone();
        async move {
            for _ in 0..steps_first {
                ctx.step("a", vec![]).await?;
            }
            let v = ctx.version(change, latest).await?;
            seen.lock().unwrap().push(v);
            ctx.step("remote", vec![]).await?;
            Ok(text("done"))
        }
    });
}

#[tokio::test]
async fn version_first_arrival_takes_latest_and_persists() {
    let h = Harness::new();
    let seen = Arc::new(Mutex::new(vec![]));
    let mut registry = Registry::new();
    echo(&mut registry, "a");
    record_version(&mut registry, seen.clone(), "c1", 2, 0);
    let registry = Arc::new(registry);

    h.start("ver-new", "wf").await;
    h.run(&registry, "ver-new").await;
    assert_eq!(*seen.lock().unwrap(), vec![2]);

    let marker = h.promise("ver-new/version/c1").await;
    assert!(marker.is_resolved());
    assert_eq!(
        marker.tags.get("workflow:version").map(String::as_str),
        Some("c1")
    );
    assert_eq!(marker.timeout_at, i64::MAX);
    assert_eq!(codec::decode::<u32>(&marker.value).unwrap(), Some(2));
    assert_eq!(
        h.promise("ver-new/0").await.tags["workflow:fn"],
        "remote",
        "marker consumed no sequence number"
    );
}

#[tokio::test]
async fn version_past_the_point_under_old_code_is_zero_and_persists() {
    let h = Harness::new();
    let mut old = Registry::new();
    echo(&mut old, "a");
    old.register("wf", |ctx, _| async move {
        ctx.step("a", vec![]).await?;
        ctx.step("remote", vec![]).await?;
        Ok(text("done"))
    });
    h.start("ver-old", "wf").await;
    h.run(&Arc::new(old), "ver-old").await;
    assert_eq!(h.task("ver-old").await.0, "suspended");

    let seen = Arc::new(Mutex::new(vec![]));
    let mut new = Registry::new();
    echo(&mut new, "a");
    new.register("wf", {
        let seen = seen.clone();
        move |ctx, _| {
            let seen = seen.clone();
            async move {
                ctx.step("a", vec![]).await?;
                let v = ctx.version("c1", 3).await?;
                seen.lock().unwrap().push(v);
                ctx.step("remote", vec![]).await?;
                Ok(text("done"))
            }
        }
    });
    h.promises.resolve("ver-old/1", text("r")).await.unwrap();
    h.run(&Arc::new(new), "ver-old").await;

    assert_eq!(*seen.lock().unwrap(), vec![0]);
    let marker = h.promise("ver-old/version/c1").await;
    assert_eq!(codec::decode::<u32>(&marker.value).unwrap(), Some(0));
}

#[tokio::test]
async fn stored_version_wins_over_the_current_position() {
    let h = Harness::new();
    h.start("ver-stored", "wf").await;
    h.promises
        .create(CreateOptions::new("ver-stored/version/c1", i64::MAX).tag("workflow:version", "c1"))
        .await
        .unwrap();
    h.promises
        .resolve("ver-stored/version/c1", codec::encode(&1u32).unwrap())
        .await
        .unwrap();

    let seen = Arc::new(Mutex::new(vec![]));
    let mut registry = Registry::new();
    echo(&mut registry, "a");
    record_version(&mut registry, seen.clone(), "c1", 5, 0);
    let registry = Arc::new(registry);
    h.run(&registry, "ver-stored").await;
    assert_eq!(*seen.lock().unwrap(), vec![1]);
}

#[tokio::test]
async fn version_decision_survives_a_longer_journal_on_later_attempts() {
    let h = Harness::new();
    let seen = Arc::new(Mutex::new(vec![]));
    let mut registry = Registry::new();
    echo(&mut registry, "a");
    registry.register("wf", {
        let seen = seen.clone();
        move |ctx, _| {
            let seen = seen.clone();
            async move {
                let v = ctx.version("c1", 2).await?;
                seen.lock().unwrap().push(v);
                ctx.step("a", vec![]).await?;
                ctx.step("remote", vec![]).await?;
                Ok(text("done"))
            }
        }
    });
    let registry = Arc::new(registry);
    h.start("ver-again", "wf").await;
    h.run(&registry, "ver-again").await;
    h.promises.resolve("ver-again/1", text("r")).await.unwrap();
    h.run(&registry, "ver-again").await;
    assert_eq!(*seen.lock().unwrap(), vec![2, 2]);
}

// ─── Replay debugger ─────────────────────────────────────────────────────────

struct Recording {
    inner: LocalNetwork,
    kinds: Mutex<Vec<String>>,
}

#[async_trait]
impl Network for Recording {
    async fn send(&self, request_json: String) -> Result<String> {
        let kind = serde_json::from_str::<serde_json::Value>(&request_json).unwrap()["kind"]
            .as_str()
            .unwrap()
            .to_owned();
        self.kinds.lock().unwrap().push(kind);
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

fn two_steps(name: &'static str, second: &'static str) -> Registry {
    let mut r = Registry::new();
    echo(&mut r, "a");
    echo(&mut r, "b");
    r.register(name, move |ctx, _| async move {
        ctx.step("a", vec![]).await?;
        ctx.step(second, vec![]).await?;
        Ok(text("done"))
    });
    r
}

async fn completed_run(h: &Harness, id: &str) {
    h.start(id, "wf").await;
    h.run(&Arc::new(two_steps("wf", "b")), id).await;
    assert!(h.promise(id).await.is_resolved());
}

#[tokio::test]
async fn replay_completed_matches_the_stored_root_and_writes_nothing() {
    let net = Arc::new(Recording {
        inner: LocalNetwork::new(),
        kinds: Mutex::new(vec![]),
    });
    let h = Harness::over(net.clone());
    completed_run(&h, "rp-ok").await;
    net.kinds.lock().unwrap().clear();

    let report = replay(h.transport.clone(), &two_steps("wf", "b"), "rp-ok")
        .await
        .unwrap();
    assert_eq!(report.function, "wf");
    assert_eq!(report.calls.len(), 2);
    assert_eq!(report.calls[0].child_id, "rp-ok/0");
    assert_eq!(report.calls[1].function.as_deref(), Some("b"));
    assert!(matches!(report.calls[0].stored, StoredOutcome::Resolved(_)));
    match report.outcome {
        ReplayOutcome::Completed { matches_stored, .. } => assert_eq!(matches_stored, Some(true)),
        other => panic!("unexpected {other:?}"),
    }

    let kinds = net.kinds.lock().unwrap().clone();
    assert!(!kinds.is_empty());
    assert!(
        kinds.iter().all(|k| k == "promise.get"),
        "replay wrote: {kinds:?}"
    );
}

#[tokio::test]
async fn replay_reports_a_changed_result_as_not_matching() {
    let h = Harness::new();
    completed_run(&h, "rp-diff").await;
    let mut patched = two_steps("wf", "b");
    patched.register("wf", |ctx, _| async move {
        ctx.step("a", vec![]).await?;
        ctx.step("b", vec![]).await?;
        Ok(text("changed"))
    });
    let report = replay(h.transport.clone(), &patched, "rp-diff")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::Completed { matches_stored, .. } => assert_eq!(matches_stored, Some(false)),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn replay_reports_divergence() {
    let h = Harness::new();
    completed_run(&h, "rp-div").await;
    let report = replay(h.transport.clone(), &two_steps("wf", "a"), "rp-div")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::Diverged {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "rp-div/1");
            assert_eq!(expected, ChildIdentity::Function("b".to_owned()));
            assert_eq!(found, ChildIdentity::Function("a".to_owned()));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(report.calls.len(), 2);
}

#[tokio::test]
async fn replay_reports_a_new_effect_past_the_journal() {
    let h = Harness::new();
    completed_run(&h, "rp-new").await;
    let mut patched = two_steps("wf", "b");
    patched.register("wf", |ctx, _| async move {
        ctx.step("a", vec![]).await?;
        ctx.step("b", vec![]).await?;
        ctx.step("a", vec![]).await?;
        Ok(text("done"))
    });
    let report = replay(h.transport.clone(), &patched, "rp-new")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::NewEffect { child_id } => assert_eq!(child_id, "rp-new/2"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(report.calls[2].stored, StoredOutcome::Absent));
}

#[tokio::test]
async fn replay_reports_the_frontier_at_a_pending_child() {
    let net = Arc::new(Recording {
        inner: LocalNetwork::new(),
        kinds: Mutex::new(vec![]),
    });
    let h = Harness::over(net.clone());
    h.start("rp-front", "wf").await;
    let mut live = Registry::new();
    echo(&mut live, "a");
    live.register("wf", |ctx, _| async move {
        ctx.step("a", vec![]).await?;
        ctx.step("remote", vec![]).await?;
        Ok(text("done"))
    });
    h.run(&Arc::new(live), "rp-front").await;
    net.kinds.lock().unwrap().clear();

    let mut replayed = Registry::new();
    replayed.register("wf", |ctx, _| async move {
        ctx.step("a", vec![]).await?;
        ctx.step("remote", vec![]).await?;
        ctx.version("later", 2).await?;
        Ok(text("done"))
    });
    let report = replay(h.transport.clone(), &replayed, "rp-front")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::Frontier { child_id } => assert_eq!(child_id, "rp-front/1"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(report.calls[1].stored, StoredOutcome::Pending));
    let kinds = net.kinds.lock().unwrap().clone();
    assert!(
        kinds.iter().all(|k| k == "promise.get"),
        "replay wrote: {kinds:?}"
    );
}

#[tokio::test]
async fn replay_version_reads_markers_and_never_writes_them() {
    let h = Harness::new();
    completed_run(&h, "rp-ver").await;
    let mut patched = two_steps("wf", "b");
    let seen = Arc::new(Mutex::new(vec![]));
    patched.register("wf", {
        let seen = seen.clone();
        move |ctx, _| {
            let seen = seen.clone();
            async move {
                ctx.step("a", vec![]).await?;
                let v = ctx.version("c1", 2).await?;
                seen.lock().unwrap().push(v);
                ctx.step("b", vec![]).await?;
                Ok(text("done"))
            }
        }
    });
    let report = replay(h.transport.clone(), &patched, "rp-ver")
        .await
        .unwrap();
    assert!(matches!(report.outcome, ReplayOutcome::Completed { .. }));
    assert_eq!(*seen.lock().unwrap(), vec![0]);
    let err = h.promises.get("rp-ver/version/c1").await.unwrap_err();
    assert!(matches!(err, ClientError::ServerError { code: 404, .. }));
}

// ─── Identity rules and transient failures ───────────────────────────────────

#[tokio::test]
async fn identity_prefers_workflow_fn_and_skips_untagged_children() {
    let h = Harness::new();
    h.start("idt", "wf").await;
    h.promises
        .create(
            CreateOptions::new("idt/0", i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "a"),
        )
        .await
        .unwrap();
    h.promises.resolve("idt/0", text("a")).await.unwrap();
    h.promises
        .create(CreateOptions::new("idt/1", i64::MAX))
        .await
        .unwrap();
    h.promises.resolve("idt/1", text("b")).await.unwrap();

    h.run(&Arc::new(two_steps("wf", "b")), "idt").await;
    assert!(h.promise("idt").await.is_resolved());
}

type FailWhen = Box<dyn Fn(&str, &serde_json::Value) -> bool + Send + Sync>;

struct Flaky {
    inner: LocalNetwork,
    fail: FailWhen,
}

#[async_trait]
impl Network for Flaky {
    async fn send(&self, request_json: String) -> Result<String> {
        let v = serde_json::from_str::<serde_json::Value>(&request_json).unwrap();
        if (self.fail)(v["kind"].as_str().unwrap(), &v["data"]) {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "injected failure"
            )));
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

fn flaky(fail: impl Fn(&str, &serde_json::Value) -> bool + Send + Sync + 'static) -> Arc<Flaky> {
    Arc::new(Flaky {
        inner: LocalNetwork::new(),
        fail: Box::new(fail),
    })
}

#[derive(Clone, Copy)]
enum EffectOutcome {
    Success,
    Failure,
    Terminal,
}

async fn uncertain_task_fulfillment_must_not_repeat_effect(
    stale_marker: bool,
    outcome: EffectOutcome,
) {
    let failed = Arc::new(AtomicU32::new(0));
    let net =
        flaky(move |kind, _| kind == "task.fulfill" && failed.fetch_add(1, Ordering::SeqCst) == 0);
    let h = Harness::over(net);
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register_with_options(
        "pay",
        move |_, _| {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                match outcome {
                    EffectOutcome::Success => Ok(text("paid")),
                    EffectOutcome::Failure => Err(ClientError::Rejected("failed".into())),
                    EffectOutcome::Terminal => Err(ClientError::Terminal("terminal".into())),
                }
            }
        },
        RegistrationOptions::new()
            .not_idempotent()
            .retry_policy(RetryPolicy::no_retry()),
    );
    let registry = Arc::new(registry);
    let id = "uncertain-pay";
    h.start(id, "pay").await;
    if stale_marker {
        h.promises
            .create(CreateOptions::new(format!("{id}/inflight/0"), i64::MAX))
            .await
            .unwrap();
    }
    let (_, version) = h.task(id).await;
    assert!(process_task(
        registry.clone(),
        h.transport.clone(),
        id,
        version,
        "pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .is_err());
    assert!(h.promise(id).await.is_pending());
    let (_, version) = h.task(id).await;
    durable_nats_sdk::promises::task_release(&h.transport, id, version)
        .await
        .unwrap();
    h.run(&registry, id).await;
    assert_eq!(runs.load(Ordering::SeqCst), u32::from(!stale_marker));
    let root = h.promise(id).await;
    assert!(root.is_rejected());
    assert_eq!(root.value.headers.unwrap()["workflow:error"], "interrupted");
}

#[tokio::test]
async fn failed_success_fulfillment_preserves_interruption_evidence() {
    uncertain_task_fulfillment_must_not_repeat_effect(false, EffectOutcome::Success).await;
}

#[tokio::test]
async fn failed_interrupted_fulfillment_preserves_interruption_evidence() {
    uncertain_task_fulfillment_must_not_repeat_effect(true, EffectOutcome::Success).await;
}

#[tokio::test]
async fn failed_terminal_fulfillment_preserves_interruption_evidence() {
    uncertain_task_fulfillment_must_not_repeat_effect(false, EffectOutcome::Terminal).await;
}

#[tokio::test]
async fn failed_failure_fulfillment_preserves_interruption_evidence() {
    uncertain_task_fulfillment_must_not_repeat_effect(false, EffectOutcome::Failure).await;
}

async fn failed_inline_settlement_aborts_the_parent(outcome: EffectOutcome) {
    let failed = Arc::new(AtomicU32::new(0));
    let net = flaky(move |kind, data| {
        kind == "promise.settle"
            && data["id"] == "inline-settle/0"
            && failed.fetch_add(1, Ordering::SeqCst) == 0
    });
    let h = Harness::over(net);
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register_with_options(
        "pay",
        move |_, _| {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                match outcome {
                    EffectOutcome::Success => Ok(text("paid")),
                    _ => Err(ClientError::Rejected("declined".into())),
                }
            }
        },
        RegistrationOptions::new().not_idempotent(),
    );
    registry.register_with_options(
        "wf",
        |ctx, _| async move {
            let _ = ctx.step("pay", vec![]).await;
            Ok(text("caught"))
        },
        no_retry(),
    );
    let registry = Arc::new(registry);
    h.start("inline-settle", "wf").await;
    h.run(&registry, "inline-settle").await;
    assert_released(&h, "inline-settle").await;
    assert!(h.promise("inline-settle/0").await.is_pending());
    h.run(&registry, "inline-settle").await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(h.promise("inline-settle").await.is_resolved());
    let child = h.promise("inline-settle/0").await;
    assert!(child.is_rejected());
    assert_eq!(
        child.value.headers.unwrap()["workflow:error"],
        "interrupted"
    );
}

#[tokio::test]
async fn failed_inline_success_settlement_aborts_even_if_workflow_catches_it() {
    failed_inline_settlement_aborts_the_parent(EffectOutcome::Success).await;
}

#[tokio::test]
async fn failed_inline_failure_settlement_aborts_even_if_workflow_catches_it() {
    failed_inline_settlement_aborts_the_parent(EffectOutcome::Failure).await;
}

async fn uncertain_attempt_must_not_repeat_effect(lease_lost: bool) {
    let net = flaky(|kind, data| kind == "promise.create" && data["id"] == "uncertain-attempt/0");
    let h = Harness::over(net);
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register_with_options(
        "pay",
        move |ctx, _| {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                if lease_lost {
                    return Err(ClientError::LeaseLost(
                        durable_nats_sdk::promises::TaskLease {
                            task_id: "uncertain-attempt".into(),
                            version: 1,
                        },
                    ));
                }
                let _ = ctx.step("remote", vec![]).await;
                Ok(text("caught"))
            }
        },
        RegistrationOptions::new().not_idempotent(),
    );
    let registry = Arc::new(registry);
    let id = "uncertain-attempt";
    h.start(id, "pay").await;
    h.run(&registry, id).await;
    assert!(h.promise(id).await.is_pending());
    if lease_lost {
        let (_, version) = h.task(id).await;
        durable_nats_sdk::promises::task_release(&h.transport, id, version)
            .await
            .unwrap();
    }
    h.run(&registry, id).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let root = h.promise(id).await;
    assert!(root.is_rejected());
    assert_eq!(root.value.headers.unwrap()["workflow:error"], "interrupted");
}

#[tokio::test]
async fn swallowed_infrastructure_error_preserves_non_idempotent_attempt_marker() {
    uncertain_attempt_must_not_repeat_effect(false).await;
}

#[tokio::test]
async fn lost_lease_preserves_non_idempotent_attempt_marker() {
    uncertain_attempt_must_not_repeat_effect(true).await;
}

#[tokio::test]
async fn divergence_preserves_non_idempotent_attempt_marker() {
    let h = Harness::new();
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let mut registry = Registry::new();
    registry.register_with_options(
        "pay",
        move |ctx, _| {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                ctx.step("changed", vec![]).await?;
                Ok(text("paid"))
            }
        },
        RegistrationOptions::new().not_idempotent(),
    );
    let registry = Arc::new(registry);
    h.start("divergent-pay", "pay").await;
    open_child(&h, "divergent-pay/0", "prior").await;
    h.promises
        .resolve("divergent-pay/0", text("prior"))
        .await
        .unwrap();
    h.run(&registry, "divergent-pay").await;
    assert_released(&h, "divergent-pay").await;
    h.run(&registry, "divergent-pay").await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let root = h.promise("divergent-pay").await;
    assert!(root.is_rejected());
    assert_eq!(root.value.headers.unwrap()["workflow:error"], "interrupted");
}

#[tokio::test]
async fn failed_version_marker_write_releases_the_task_without_consuming_a_retry() {
    let net = flaky(|kind, data| {
        kind == "promise.create"
            && data["id"]
                .as_str()
                .is_some_and(|id| id.contains("/version/"))
    });
    let h = Harness::over(net);
    let mut registry = Registry::new();
    registry.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.version("c1", 1).await?;
            Ok(text("done"))
        },
        no_retry(),
    );
    h.start("vfail", "wf").await;
    h.run(&Arc::new(registry), "vfail").await;

    assert!(
        h.promise("vfail").await.is_pending(),
        "function must not fail"
    );
    assert_eq!(h.task("vfail").await.0, "pending");
}

#[tokio::test]
async fn failed_journal_load_releases_the_task_without_consuming_a_retry() {
    let net = flaky(|kind, data| kind == "promise.get" && data["id"] == "jl/1");
    let h = Harness::over(net);
    h.start("jl", "wf").await;
    h.promises
        .create(CreateOptions::new("jl/0", i64::MAX))
        .await
        .unwrap();
    h.promises.resolve("jl/0", text("a")).await.unwrap();

    let mut registry = Registry::new();
    registry.register_with_options("wf", |_ctx, _| async move { Ok(text("done")) }, no_retry());
    h.run(&Arc::new(registry), "jl").await;

    assert!(h.promise("jl").await.is_pending());
    assert_eq!(h.task("jl").await.0, "pending");
}

fn pay_registry() -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register_with_options(
        "pay",
        |_ctx, _| async move { Ok(text("paid")) },
        RegistrationOptions::new()
            .not_idempotent()
            .retry_policy(RetryPolicy::no_retry()),
    );
    Arc::new(registry)
}

async fn assert_released(h: &Harness, id: &str) {
    assert!(
        h.promise(id).await.is_pending(),
        "task must not be fulfilled"
    );
    assert_eq!(h.task(id).await.0, "pending");
}

#[tokio::test]
async fn failed_inflight_probe_releases_the_task() {
    let net = flaky(|kind, data| kind == "promise.get" && data["id"] == "ip/inflight/0");
    let h = Harness::over(net);
    h.start("ip", "pay").await;
    h.run(&pay_registry(), "ip").await;
    assert_released(&h, "ip").await;
}

#[tokio::test]
async fn failed_inflight_marker_create_releases_the_task() {
    let net = flaky(|kind, data| kind == "promise.create" && data["id"] == "ic/inflight/0");
    let h = Harness::over(net);
    h.start("ic", "pay").await;
    h.run(&pay_registry(), "ic").await;
    assert_released(&h, "ic").await;
}

#[tokio::test]
async fn failed_stale_marker_cleanup_keeps_the_interrupted_outcome() {
    let net = flaky(|kind, data| kind == "promise.settle" && data["id"] == "ir/inflight/0");
    let h = Harness::over(net);
    h.start("ir", "pay").await;
    h.promises
        .create(CreateOptions::new("ir/inflight/0", i64::MAX).tag("workflow:marker", "inflight"))
        .await
        .unwrap();
    h.run(&pay_registry(), "ir").await;
    let root = h.promise("ir").await;
    assert!(root.is_rejected());
    assert_eq!(root.value.headers.unwrap()["workflow:error"], "interrupted");
    assert_eq!(h.task("ir").await.0, "fulfilled");
    assert!(h.promise("ir/inflight/0").await.is_pending());
}

#[tokio::test]
async fn failed_version_marker_read_releases_the_task() {
    let net = flaky(|kind, data| kind == "promise.get" && data["id"] == "vr/version/c1");
    let h = Harness::over(net);
    let mut registry = Registry::new();
    registry.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.version("c1", 1).await?;
            Ok(text("done"))
        },
        no_retry(),
    );
    h.start("vr", "wf").await;
    h.run(&Arc::new(registry), "vr").await;
    assert_released(&h, "vr").await;
}

#[tokio::test]
async fn failed_version_marker_resolve_releases_the_task() {
    let net = flaky(|kind, data| kind == "promise.settle" && data["id"] == "vs/version/c1");
    let h = Harness::over(net);
    let mut registry = Registry::new();
    registry.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.version("c1", 1).await?;
            Ok(text("done"))
        },
        no_retry(),
    );
    h.start("vs", "wf").await;
    h.run(&Arc::new(registry), "vs").await;
    assert_released(&h, "vs").await;
}

#[tokio::test]
async fn failed_ctx_call_releases_the_task_without_consuming_a_retry() {
    let net = flaky(|kind, data| kind == "promise.create" && data["id"] == "cc/0");
    let h = Harness::over(net);
    h.start("cc", "wf").await;

    let mut registry = Registry::new();
    echo(&mut registry, "a");
    registry.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.step("a", vec![]).await?;
            Ok(text("done"))
        },
        no_retry(),
    );
    h.run(&Arc::new(registry), "cc").await;

    assert_released(&h, "cc").await;
}

#[tokio::test]
async fn swallowed_ctx_failure_releases_the_task_instead_of_settling_it() {
    let net = flaky(|kind, data| kind == "promise.create" && data["id"] == "sw/0");
    let h = Harness::over(net);
    h.start("sw", "wf").await;

    let mut registry = Registry::new();
    echo(&mut registry, "a");
    registry.register_with_options(
        "wf",
        |ctx, _| async move {
            if ctx.step("a", vec![]).await.is_err() {
                return Ok(text("early"));
            }
            Ok(text("done"))
        },
        no_retry(),
    );
    h.run(&Arc::new(registry), "sw").await;

    assert_released(&h, "sw").await;
}
