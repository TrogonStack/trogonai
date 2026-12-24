//! Executable examples for `docs/determinism.md`.

use std::sync::Arc;

use durable_nats_macros::function;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::ChildIdentity;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::{EpochMillis, UnitInterval, Uuid};
use durable_nats_sdk::replay::{replay, ReplayOutcome};
use durable_nats_sdk::worker::{process_task, Registry};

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
        let response = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        let version = response.data["task"]["version"].as_i64().unwrap() as i32;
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

    async fn root_value(&self, id: &str) -> durable_nats_sdk::wire::Value {
        self.promises.get(id).await.expect("get root").value
    }
}

#[function]
async fn record_values(ctx: Context) -> Result<(EpochMillis, UnitInterval, Uuid, Uuid)> {
    let started = ctx.now().await?;
    let jitter = ctx.random().await?;
    let first_id = ctx.uuid().await?;
    let second_id = ctx.uuid().await?;
    Ok((started, jitter, first_id, second_id))
}

#[function]
async fn remember(_ctx: Context, request_id: Uuid) -> Result<String> {
    Ok(request_id.to_string())
}

#[function(allow_nondeterminism)]
async fn ambient_uuid(ctx: Context) -> Result<String> {
    let request_id = Uuid::sample();
    let result = ctx
        .step("remember", vec![codec::encode(&request_id)?])
        .await?;
    Ok(codec::decode::<String>(&result)?.unwrap_or_default())
}

#[function]
async fn leaf_effect(_ctx: Context, prefix: String, request_id: Uuid) -> Result<String> {
    Ok(format!("leaf:{prefix}:{request_id}"))
}

#[function]
async fn child_workflow(ctx: Context, prefix: String) -> Result<String> {
    let request_id = ctx.uuid().await?;
    let result = ctx
        .step(
            "leaf_effect",
            vec![codec::encode(&prefix)?, codec::encode(&request_id)?],
        )
        .await?;
    Ok(codec::decode::<String>(&result)?.unwrap_or_default())
}

#[function]
async fn parent_workflow(ctx: Context) -> Result<String> {
    let result = ctx
        .step("child_workflow", vec![codec::encode(&"child".to_owned())?])
        .await?;
    Ok(codec::decode::<String>(&result)?.unwrap_or_default())
}

fn registry_with(functions: &[&str]) -> Arc<Registry> {
    let mut registry = Registry::new();
    for name in functions {
        match *name {
            "record_values" => registry.register("record_values", record_values),
            "remember" => registry.register("remember", remember),
            "ambient_uuid" => registry.register("ambient_uuid", ambient_uuid),
            "leaf_effect" => registry.register("leaf_effect", leaf_effect),
            "child_workflow" => registry.register("child_workflow", child_workflow),
            "parent_workflow" => registry.register("parent_workflow", parent_workflow),
            other => panic!("unknown function {other}"),
        }
    }
    Arc::new(registry)
}

#[tokio::test]
async fn safe_recorded_values_replay_without_changing() {
    let h = Harness::new();
    let registry = registry_with(&["record_values"]);
    h.start("safe", "record_values").await;
    h.run(&registry, "safe").await;

    let first =
        codec::decode::<(EpochMillis, UnitInterval, Uuid, Uuid)>(&h.root_value("safe").await)
            .unwrap()
            .unwrap();
    let report = replay(h.transport.clone(), &registry, "safe")
        .await
        .unwrap();
    let (value, matches_stored) = match report.outcome {
        ReplayOutcome::Completed {
            value,
            matches_stored,
        } => (value, matches_stored),
        other => panic!("expected completed replay, got {other:?}"),
    };
    let replayed = codec::decode::<(EpochMillis, UnitInterval, Uuid, Uuid)>(&value)
        .unwrap()
        .unwrap();

    assert_eq!(matches_stored, Some(true));
    assert_eq!(replayed, first);
    assert_ne!(first.2, first.3);
}

#[tokio::test]
async fn ambient_uuid_step_argument_is_diagnosed_at_replay() {
    let h = Harness::new();
    let registry = registry_with(&["remember", "ambient_uuid"]);
    h.start("ambient", "ambient_uuid").await;
    h.run(&registry, "ambient").await;

    let report = replay(h.transport.clone(), &registry, "ambient")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::Diverged {
            child_id,
            expected: ChildIdentity::Arguments(expected),
            found: ChildIdentity::Arguments(found),
        } => {
            assert_eq!(child_id, "ambient/0");
            assert_ne!(expected, found);
            let message = format!(
                "nondeterminism at {child_id}: stored child is arguments {expected}, current call is arguments {found}"
            );
            assert!(message.starts_with("nondeterminism at ambient/0: stored child is arguments "));
            assert!(message.contains(", current call is arguments "));
        }
        other => panic!("expected argument divergence, got {other:?}"),
    }
}

#[tokio::test]
async fn nested_child_and_leaf_effect_are_replayable() {
    let h = Harness::new();
    let registry = registry_with(&["leaf_effect", "child_workflow", "parent_workflow"]);
    h.start("nested", "parent_workflow").await;
    h.run(&registry, "nested").await;

    let first = codec::decode::<String>(&h.root_value("nested").await)
        .unwrap()
        .unwrap();
    assert!(first.starts_with("leaf:child:"));

    let child = h.promises.get("nested/0").await.expect("child");
    let recorded = h.promises.get("nested/0/0").await.expect("recorded uuid");
    let leaf = h.promises.get("nested/0/1").await.expect("leaf");
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function("child_workflow".to_owned())
    );
    assert_eq!(
        ChildIdentity::of(&recorded),
        ChildIdentity::Function("durable-nats:uuid".to_owned())
    );
    assert_eq!(
        ChildIdentity::of(&leaf),
        ChildIdentity::Function("leaf_effect".to_owned())
    );

    let report = replay(h.transport.clone(), &registry, "nested")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::Completed {
            value,
            matches_stored,
        } => {
            assert_eq!(matches_stored, Some(true));
            assert_eq!(codec::decode::<String>(&value).unwrap().unwrap(), first);
        }
        other => panic!("expected completed replay, got {other:?}"),
    }
}
