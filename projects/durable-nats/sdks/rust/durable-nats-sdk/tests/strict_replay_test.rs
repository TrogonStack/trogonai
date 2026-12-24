//! Strict replay checks: argument digests and the unconsumed journal. All run
//! against `LocalNetwork`, no Docker or NATS needed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::durable::{ArgsDigest, ChildIdentity};
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::replay::{replay, ReplayOutcome};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::{DurablePromise, Value};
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

    async fn start(&self, id: &str) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", "wf"),
            )
            .await
            .expect("create root");
    }

    async fn task_state(&self, id: &str) -> (String, i32) {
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
        let (_, version) = self.task_state(id).await;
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

    async fn promise(&self, id: &str) -> DurablePromise {
        self.promises.get(id).await.expect("get promise")
    }

    async fn fire_timer(&self, id: &str) {
        self.promises
            .resolve(id, Value::default())
            .await
            .expect("fire timer");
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

fn observe(slot: &Arc<Mutex<Option<String>>>, r: &impl std::fmt::Debug) {
    *slot.lock().unwrap() = Some(format!("{r:?}"));
}

/// Old code: step "a" with a given argument, then sleep (suspends). The timer
/// is then fired.
async fn journal_step_with_arg_then_sleep(h: &Harness, id: &str, arg: &str) {
    let arg = arg.to_owned();
    let mut v1 = Registry::new();
    echo(&mut v1, "a");
    v1.register_with_options(
        "wf",
        move |ctx, _| {
            let arg = arg.clone();
            async move {
                ctx.step("a", vec![text(&arg)]).await?;
                ctx.sleep(Duration::from_secs(3600)).await?;
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    h.start(id).await;
    h.run(&Arc::new(v1), id).await;
    h.fire_timer(&format!("{id}/1")).await;
}

fn step_with_arg_then_sleep(arg: &'static str, seen: Arc<Mutex<Option<String>>>) -> Arc<Registry> {
    let mut v2 = Registry::new();
    echo(&mut v2, "a");
    v2.register_with_options(
        "wf",
        move |ctx, _| {
            let seen = seen.clone();
            async move {
                let r = ctx.step("a", vec![text(arg)]).await;
                observe(&seen, &r);
                r?;
                ctx.sleep(Duration::from_secs(3600)).await?;
                Ok(text("done"))
            }
        },
        no_retry(),
    );
    Arc::new(v2)
}

// ─── Argument check ──────────────────────────────────────────────────────────

#[tokio::test]
async fn step_records_the_digest_of_its_arguments() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "tag", "one").await;
    let stored = h.promise("tag/0").await;
    let digest = ArgsDigest::of(&[text("one")]).unwrap();
    assert_eq!(ArgsDigest::stored(&stored), Some(digest.clone()));
    assert_eq!(digest.as_str().len(), 64);
    assert!(digest
        .as_str()
        .chars()
        .all(|c| matches!(c, '0'..='9' | 'a'..='f')));
}

#[tokio::test]
async fn changed_arguments_diverge_and_release_the_task() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "args", "one").await;

    let seen = Arc::new(Mutex::new(None));
    h.run(&step_with_arg_then_sleep("two", seen.clone()), "args")
        .await;

    let observed = seen.lock().unwrap().clone().expect("step ran");
    assert!(observed.contains("Nondeterminism"), "got {observed}");
    assert!(observed.contains("args/0"), "got {observed}");
    assert!(observed.contains("Arguments"), "got {observed}");
    assert!(h.promise("args").await.is_pending(), "root must not settle");
    assert!(
        h.promise("args/0").await.is_resolved(),
        "stored child untouched"
    );
    assert_eq!(h.task_state("args").await.0, "pending", "task released");
}

#[tokio::test]
async fn equal_arguments_pass() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "same", "one").await;
    let seen = Arc::new(Mutex::new(None));
    h.run(&step_with_arg_then_sleep("one", seen.clone()), "same")
        .await;
    assert!(h.promise("same").await.is_resolved());
}

#[tokio::test]
async fn digest_is_independent_of_header_order() {
    let a = Value {
        headers: Some(
            [("x", "1"), ("y", "2"), ("z", "3")]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        ),
        data: Some("payload".to_owned()),
    };
    let b = Value {
        headers: Some(
            [("z", "3"), ("y", "2"), ("x", "1")]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        ),
        data: Some("payload".to_owned()),
    };
    assert_eq!(ArgsDigest::of(&[a]).unwrap(), ArgsDigest::of(&[b]).unwrap());
}

#[tokio::test]
async fn stored_child_without_the_tag_is_not_checked() {
    let h = Harness::new();
    h.start("legacy").await;
    let mut registry = Registry::new();
    echo(&mut registry, "a");
    registry.register("wf", |ctx, _| async move {
        ctx.step("a", vec![text("anything")]).await?;
        Ok(text("done"))
    });
    h.promises
        .create(
            CreateOptions::new("legacy/0", i64::MAX)
                .tag("workflow:target", "a")
                .tag("workflow:branch", "legacy"),
        )
        .await
        .unwrap();
    h.run(&Arc::new(registry), "legacy").await;
    assert!(h.promise("legacy").await.is_resolved());
    assert_eq!(ArgsDigest::stored(&h.promise("legacy/0").await), None);
}

#[tokio::test]
async fn identity_is_checked_before_arguments() {
    let h = Harness::new();
    h.start("order").await;
    h.promises
        .create(
            CreateOptions::new("order/0", i64::MAX)
                .tag("workflow:target", "other")
                .tag("workflow:branch", "order")
                .tag("workflow:args", "0000"),
        )
        .await
        .unwrap();
    let mut registry = Registry::new();
    registry.register("wf", |ctx, _| async move {
        ctx.step("a", vec![text("x")]).await?;
        Ok(text("done"))
    });
    let ctx_cache = Arc::new(durable_nats_sdk::durable::EffectsCache::new());
    let ctx = durable_nats_sdk::context::Context::new(
        "order",
        1,
        0,
        ctx_cache,
        Arc::new(durable_nats_sdk::durable::ChildIdSequencer::new()),
        Arc::new(registry),
        h.transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    match ctx.step("a", vec![text("x")]).await.unwrap_err() {
        durable_nats_sdk::error::ClientError::Nondeterminism {
            expected, found, ..
        } => {
            assert_eq!(expected, ChildIdentity::Function("other".to_owned()));
            assert_eq!(found, ChildIdentity::Function("a".to_owned()));
        }
        other => panic!("unexpected {other:?}"),
    }
}

// ─── Unconsumed journal ──────────────────────────────────────────────────────

fn returns_early(seen: Arc<Mutex<Option<String>>>) -> Arc<Registry> {
    let mut v2 = Registry::new();
    echo(&mut v2, "a");
    v2.register_with_options(
        "wf",
        move |ctx, _| {
            let seen = seen.clone();
            async move {
                ctx.step("a", vec![text("one")]).await?;
                *seen.lock().unwrap() = Some("returned".to_owned());
                Ok(text("early"))
            }
        },
        no_retry(),
    );
    Arc::new(v2)
}

#[tokio::test]
async fn returning_early_with_stored_children_left_diverges() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "early", "one").await;

    let seen = Arc::new(Mutex::new(None));
    h.run(&returns_early(seen.clone()), "early").await;

    assert_eq!(seen.lock().unwrap().as_deref(), Some("returned"));
    assert!(
        h.promise("early").await.is_pending(),
        "root must not settle"
    );
    assert!(
        h.promise("early/1").await.is_resolved(),
        "stored child untouched"
    );
    assert_eq!(h.task_state("early").await.0, "pending", "task released");
}

#[tokio::test]
async fn returning_an_error_with_stored_children_left_diverges() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "early-err", "one").await;

    let mut v2 = Registry::new();
    echo(&mut v2, "a");
    v2.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.step("a", vec![text("one")]).await?;
            Err(durable_nats_sdk::error::ClientError::Rejected(
                "boom".to_owned(),
            ))
        },
        no_retry(),
    );
    h.run(&Arc::new(v2), "early-err").await;

    assert!(
        h.promise("early-err").await.is_pending(),
        "root must not be rejected"
    );
    assert_eq!(h.task_state("early-err").await.0, "pending");
}

#[tokio::test]
async fn a_corrected_deploy_resumes_after_an_unconsumed_journal() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "fixed", "one").await;
    h.run(&returns_early(Arc::new(Mutex::new(None))), "fixed")
        .await;
    assert!(h.promise("fixed").await.is_pending());

    h.run(
        &step_with_arg_then_sleep("one", Arc::new(Mutex::new(None))),
        "fixed",
    )
    .await;
    assert!(h.promise("fixed").await.is_resolved());
}

#[tokio::test]
async fn markers_never_trigger_the_unconsumed_check() {
    let h = Harness::new();
    h.start("markers").await;
    let mut registry = Registry::new();
    echo(&mut registry, "a");
    registry.register_with_options(
        "wf",
        |ctx, _| async move {
            ctx.version("change", 1).await?;
            ctx.step("a", vec![]).await?;
            ctx.sleep(Duration::from_secs(3600)).await?;
            Ok(text("done"))
        },
        RegistrationOptions::new().not_idempotent(),
    );
    let registry = Arc::new(registry);
    h.run(&registry, "markers").await;
    h.fire_timer("markers/1").await;
    h.run(&registry, "markers").await;

    assert!(h.promise("markers/version/change").await.is_resolved());
    assert!(h.promise("markers/inflight/0").await.is_resolved());
    assert!(h.promise("markers").await.is_resolved());
}

#[tokio::test]
async fn an_inline_child_that_returns_early_releases_the_parent() {
    let h = Harness::new();
    h.start("inline").await;
    h.promises
        .create(
            CreateOptions::new("inline/0", i64::MAX)
                .tag("workflow:target", "child")
                .tag("workflow:branch", "inline"),
        )
        .await
        .unwrap();
    h.promises
        .create(
            CreateOptions::new("inline/0/0", i64::MAX)
                .tag("workflow:target", "a")
                .tag("workflow:branch", "inline/0"),
        )
        .await
        .unwrap();
    let mut registry = Registry::new();
    echo(&mut registry, "a");
    registry.register("child", |_ctx, _| async move { Ok(text("early")) });
    registry.register("wf", |ctx, _| async move {
        ctx.step("child", vec![]).await?;
        Ok(text("done"))
    });
    h.run(&Arc::new(registry), "inline").await;

    assert!(h.promise("inline").await.is_pending());
    assert!(
        h.promise("inline/0").await.is_pending(),
        "inline child not settled"
    );
    assert_eq!(h.task_state("inline").await.0, "pending");
}

// ─── Replay debugger ─────────────────────────────────────────────────────────

#[tokio::test]
async fn replay_reports_an_argument_mismatch() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "rp-args", "one").await;
    let report = replay(
        h.transport.clone(),
        &step_with_arg_then_sleep("two", Arc::new(Mutex::new(None))),
        "rp-args",
    )
    .await
    .unwrap();
    match report.outcome {
        ReplayOutcome::Diverged {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "rp-args/0");
            assert_eq!(
                expected,
                ChildIdentity::Arguments(ArgsDigest::of(&[text("one")]).unwrap())
            );
            assert_eq!(
                found,
                ChildIdentity::Arguments(ArgsDigest::of(&[text("two")]).unwrap())
            );
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn replay_reports_an_unconsumed_journal() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "rp-early", "one").await;
    let report = replay(
        h.transport.clone(),
        &returns_early(Arc::new(Mutex::new(None))),
        "rp-early",
    )
    .await
    .unwrap();
    match report.outcome {
        ReplayOutcome::Diverged {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "rp-early/1");
            assert_eq!(expected, ChildIdentity::Timer);
            assert_eq!(found, ChildIdentity::Returned);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn replay_of_matching_code_still_completes() {
    let h = Harness::new();
    journal_step_with_arg_then_sleep(&h, "rp-ok", "one").await;
    h.run(
        &step_with_arg_then_sleep("one", Arc::new(Mutex::new(None))),
        "rp-ok",
    )
    .await;
    let report = replay(
        h.transport.clone(),
        &step_with_arg_then_sleep("one", Arc::new(Mutex::new(None))),
        "rp-ok",
    )
    .await
    .unwrap();
    assert!(matches!(
        report.outcome,
        ReplayOutcome::Completed {
            matches_stored: Some(true),
            ..
        }
    ));
}
