//! Provider operation identity across replay and worker replacement.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::durable::{ArgsDigest, ARGS_TAG, RUN_TAG};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{task_release, CreateOptions, PromiseClient};
use durable_nats_sdk::provider::ProviderKey;
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::{process_task, RegistrationOptions, Registry};
use serde::{Deserialize, Serialize};

struct Harness {
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new(origin: &str) -> Self {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), origin));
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
        let response = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        (
            response.data["task"]["state"].as_str().unwrap().to_owned(),
            response.data["task"]["version"].as_i64().unwrap() as i32,
        )
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) {
        self.try_run(registry, id).await.expect("process_task");
    }

    async fn try_run(&self, registry: &Arc<Registry>, id: &str) -> Result<()> {
        let (_, version) = self.task(id).await;
        process_task(
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "replacement-worker",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    }

    async fn release(&self, id: &str) {
        let (state, version) = self.task(id).await;
        assert_eq!(state, "acquired");
        task_release(&self.transport, id, version)
            .await
            .expect("release acquired task");
    }

    async fn promise(&self, id: &str) -> DurablePromise {
        self.promises.get(id).await.expect("get promise")
    }
}

/// Write the records an SDK version before `workflow:run` wrote for a task.
///
/// The root has no branch. Each child records only its immediate parent in
/// `workflow:branch`, which is the information retained-history resolution
/// has to work with.
async fn create_legacy_task(harness: &Harness, id: &str, fn_name: &str, parent: Option<&str>) {
    let mut options = CreateOptions::new(id, i64::MAX)
        .tag("workflow:target", "nats://workers.test")
        .tag("workflow:fn", fn_name);
    if let Some(parent) = parent {
        let digest = ArgsDigest::of(&[]).expect("empty args digest");
        options = options
            .tag("workflow:branch", parent)
            .tag(ARGS_TAG, digest.as_str());
    }
    harness
        .promises
        .create(options)
        .await
        .expect("create legacy task");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    id: String,
    reference: String,
    amount: u64,
}

#[derive(Default)]
struct ProviderLedger {
    inner: Mutex<LedgerState>,
}

#[derive(Default)]
struct LedgerState {
    attempts: Vec<(String, u64)>,
    receipts: Vec<Receipt>,
}

impl ProviderLedger {
    fn charge(&self, key: &ProviderKey, amount: u64, honor_key: bool) -> Receipt {
        let mut state = self.inner.lock().unwrap();
        state.attempts.push((key.as_str().to_owned(), amount));
        if honor_key {
            if let Some(receipt) = state
                .receipts
                .iter()
                .find(|receipt| receipt.reference == key.as_str())
            {
                return receipt.clone();
            }
        }

        let receipt = Receipt {
            id: format!("receipt-{}", state.receipts.len() + 1),
            reference: key.as_str().to_owned(),
            amount,
        };
        state.receipts.push(receipt.clone());
        receipt
    }

    fn receipt(&self, reference: &str) -> Option<Receipt> {
        self.inner
            .lock()
            .unwrap()
            .receipts
            .iter()
            .find(|receipt| receipt.reference == reference)
            .cloned()
    }

    fn attempts(&self) -> usize {
        self.inner.lock().unwrap().attempts.len()
    }

    fn receipts(&self) -> usize {
        self.inner.lock().unwrap().receipts.len()
    }
}

fn register_order(registry: &mut Registry) {
    registry.register("wf", |ctx, _| async move {
        ctx.step("charge", vec![codec::encode(&1_200_u64)?]).await
    });
}

fn register_keyed_charge(
    registry: &mut Registry,
    ledger: Arc<ProviderLedger>,
    seen: Arc<Mutex<Vec<ProviderKey>>>,
    block_after_charge: bool,
) {
    registry.register_with_options(
        "charge",
        move |ctx, _| {
            let key = ctx.provider_key();
            let receipt = ledger.charge(&key, 1_200, true);
            seen.lock().unwrap().push(key);
            async move {
                if block_after_charge {
                    std::future::pending::<()>().await;
                }
                codec::encode(&receipt)
            }
        },
        RegistrationOptions::new(),
    );
}

async fn capture_keys(origin: &str, run_id: &str, amounts: &[u64]) -> Vec<ProviderKey> {
    let harness = Harness::new(origin);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let charge_seen = seen.clone();
    let mut registry = Registry::new();
    registry.register("charge", move |ctx, _| {
        charge_seen.lock().unwrap().push(ctx.provider_key());
        async move { codec::encode(&"receipt") }
    });
    let amounts = amounts.to_vec();
    registry.register("wf", move |ctx, _| {
        let amounts = amounts.clone();
        async move {
            for amount in amounts {
                ctx.step("charge", vec![codec::encode(&amount)?]).await?;
            }
            Ok(Value::default())
        }
    });
    harness.start(run_id, "wf").await;
    harness.run(&Arc::new(registry), run_id).await;
    let keys = seen.lock().unwrap().clone();
    keys
}

#[tokio::test]
async fn provider_key_is_scoped_to_origin_run_and_logical_charge() {
    let first = capture_keys("orders", "order-42", &[10, 11]).await;
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].origin(), "orders");
    assert_eq!(first[0].run_id(), "order-42");
    assert_eq!(first[0].step_id(), "order-42/0");
    assert_eq!(first[1].step_id(), "order-42/1");
    assert_ne!(first[0], first[1], "logical charges share a key");

    let replayed = capture_keys("orders", "order-42", &[10, 11]).await;
    assert_eq!(first, replayed, "the same durable identities must match");

    let other_origin = capture_keys("billing", "order-42", &[10]).await;
    assert_ne!(first[0], other_origin[0], "origins share a key");

    let other_run = capture_keys("orders", "order-43", &[10]).await;
    assert_ne!(first[0], other_run[0], "runs share a key");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keyed_provider_reuses_the_key_after_worker_loss() -> Result<()> {
    let harness = Harness::new("orders");
    let ledger = Arc::new(ProviderLedger::default());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let id = "order-keyed";

    let mut first_worker = Registry::new();
    register_keyed_charge(&mut first_worker, ledger.clone(), seen.clone(), true);
    register_order(&mut first_worker);
    harness.start(id, "wf").await;
    let (_, version) = harness.task(id).await;

    let transport = harness.transport.clone();
    let first_worker = Arc::new(first_worker);
    let worker = tokio::spawn(async move {
        process_task(
            first_worker,
            transport,
            id,
            version,
            "worker-a",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        while ledger.attempts() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("provider was not called");
    worker.abort();
    let _ = worker.await;

    assert!(harness.promise(id).await.is_pending());
    assert!(harness.promise(&format!("{id}/0")).await.is_pending());
    assert_eq!(ledger.receipts(), 1);
    harness.release(id).await;

    let mut replacement = Registry::new();
    register_keyed_charge(&mut replacement, ledger.clone(), seen.clone(), false);
    register_order(&mut replacement);
    tokio::time::timeout(
        Duration::from_secs(5),
        harness.run(&Arc::new(replacement), id),
    )
    .await
    .expect("replacement did not finish");

    let keys = seen.lock().unwrap().clone();
    assert_eq!(keys.len(), 2, "the replacement did not retry the charge");
    assert_eq!(keys[0], keys[1], "replacement changed the provider key");
    assert_eq!(ledger.attempts(), 2);
    assert_eq!(ledger.receipts(), 1, "provider accepted the charge twice");

    let root = harness.promise(id).await;
    assert!(root.is_resolved());
    let receipt: Receipt = codec::decode(&root.value)?.expect("receipt payload");
    assert_eq!(receipt.reference, keys[0].as_str());
    Ok(())
}

fn register_reconciling_charge(
    registry: &mut Registry,
    ledger: Arc<ProviderLedger>,
    charge_keys: Arc<Mutex<Vec<ProviderKey>>>,
    lookup_references: Arc<Mutex<Vec<String>>>,
) {
    let charge_ledger = ledger.clone();
    registry.register_with_options(
        "charge",
        move |ctx, _| {
            let key = ctx.provider_key();
            charge_ledger.charge(&key, 1_200, false);
            charge_keys.lock().unwrap().push(key);
            async move { std::future::pending::<Result<Value>>().await }
        },
        RegistrationOptions::new().not_idempotent(),
    );

    registry.register("lookup-receipt", move |_, args| {
        let encoded_reference = args[0].clone();
        let ledger = ledger.clone();
        let lookup_references = lookup_references.clone();
        async move {
            let reference: String = codec::decode(&encoded_reference)?.expect("provider reference");
            lookup_references.lock().unwrap().push(reference.clone());
            codec::encode(&ledger.receipt(&reference))
        }
    });
}

fn register_reconciling_order(registry: &mut Registry) {
    registry.register("wf", |ctx, _| async move {
        match ctx.step("charge", vec![codec::encode(&1_200_u64)?]).await {
            Ok(value) => Ok(value),
            Err(ClientError::Interrupted { child_id }) => {
                let key = ctx.provider_key_for_step(&child_id);
                let found: Option<Receipt> = codec::decode(
                    &ctx.step("lookup-receipt", vec![codec::encode(&key.as_str())?])
                        .await?,
                )?;
                match found {
                    Some(receipt) => Ok(codec::encode(&receipt)?),
                    None => Err(ClientError::Terminal(
                        "no provider receipt exists; do not charge again blindly".to_owned(),
                    )),
                }
            }
            Err(error) => Err(error),
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_non_idempotent_charge_reconciles_by_receipt() -> Result<()> {
    let harness = Harness::new("orders");
    let ledger = Arc::new(ProviderLedger::default());
    let charge_keys = Arc::new(Mutex::new(Vec::new()));
    let lookup_references = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    register_reconciling_charge(
        &mut registry,
        ledger.clone(),
        charge_keys.clone(),
        lookup_references.clone(),
    );
    register_reconciling_order(&mut registry);
    let registry = Arc::new(registry);
    let id = "order-receipt";
    harness.start(id, "wf").await;
    let (_, version) = harness.task(id).await;

    let transport = harness.transport.clone();
    let first_worker = registry.clone();
    let worker = tokio::spawn(async move {
        process_task(
            first_worker,
            transport,
            id,
            version,
            "worker-a",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while ledger.attempts() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("provider was not called");
    worker.abort();
    let _ = worker.await;
    harness.release(id).await;

    tokio::time::timeout(Duration::from_secs(5), harness.run(&registry, id))
        .await
        .expect("replacement did not reconcile");

    assert_eq!(ledger.attempts(), 1, "the unsafe charge ran twice");
    assert_eq!(ledger.receipts(), 1);
    let charge_keys = charge_keys.lock().unwrap().clone();
    let lookup_references = lookup_references.lock().unwrap().clone();
    assert_eq!(charge_keys.len(), 1);
    assert_eq!(lookup_references.len(), 1);
    assert_eq!(charge_keys[0].as_str(), lookup_references[0]);

    let child = harness.promise(&format!("{id}/0")).await;
    assert!(child.is_rejected());
    assert_eq!(
        child.value.headers.as_ref().unwrap()["workflow:error"],
        "interrupted"
    );
    let root = harness.promise(id).await;
    assert!(root.is_resolved());
    let receipt: Receipt = codec::decode(&root.value)?.expect("receipt payload");
    assert_eq!(receipt.reference, charge_keys[0].as_str());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_task_charge_reconciles_after_replacement() -> Result<()> {
    let harness = Harness::new("orders");
    let ledger = Arc::new(ProviderLedger::default());
    let charge_keys = Arc::new(Mutex::new(Vec::new()));
    let lookup_references = Arc::new(Mutex::new(Vec::new()));
    let id = "order-task-receipt";
    let child_id = format!("{id}/0");

    let mut root_registry = Registry::new();
    register_reconciling_order(&mut root_registry);
    harness.start(id, "wf").await;
    harness.run(&Arc::new(root_registry), id).await;

    let mut child_registry = Registry::new();
    register_reconciling_charge(
        &mut child_registry,
        ledger.clone(),
        charge_keys.clone(),
        lookup_references.clone(),
    );
    register_reconciling_order(&mut child_registry);
    let child_registry = Arc::new(child_registry);
    let (_, version) = harness.task(&child_id).await;

    let transport = harness.transport.clone();
    let first_worker = child_registry.clone();
    let child_id_for_worker = child_id.clone();
    let worker = tokio::spawn(async move {
        process_task(
            first_worker,
            transport,
            &child_id_for_worker,
            version,
            "worker-a",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while ledger.attempts() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("provider was not called");
    worker.abort();
    let _ = worker.await;
    harness.release(&child_id).await;

    tokio::time::timeout(
        Duration::from_secs(5),
        harness.run(&child_registry, &child_id),
    )
    .await
    .expect("replacement child did not stop safely");
    assert_eq!(ledger.attempts(), 1, "the unsafe task charge ran twice");

    tokio::time::timeout(Duration::from_secs(5), harness.run(&child_registry, id))
        .await
        .expect("replacement parent did not reconcile");

    let charge_keys = charge_keys.lock().unwrap().clone();
    let lookup_references = lookup_references.lock().unwrap().clone();
    assert_eq!(charge_keys.len(), 1);
    assert_eq!(lookup_references.len(), 1);
    assert_eq!(charge_keys[0].as_str(), lookup_references[0]);
    assert!(harness.promise(&child_id).await.is_rejected());
    assert!(harness.promise(id).await.is_resolved());
    Ok(())
}

#[tokio::test]
async fn remote_child_key_uses_the_root_run_and_origin() -> Result<()> {
    let harness = Harness::new("orders");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut root_registry = Registry::new();
    root_registry.register("wf", |ctx, _| async move {
        ctx.step("charge", vec![codec::encode(&42_u64)?]).await
    });

    let id = "order-remote";
    harness.start(id, "wf").await;
    harness.run(&Arc::new(root_registry), id).await;

    let child = harness.promise(&format!("{id}/0")).await;
    assert_eq!(child.tags[RUN_TAG], id);
    assert_eq!(child.id, format!("{id}/0"));

    let mut child_registry = Registry::new();
    let child_seen = seen.clone();
    child_registry.register("charge", move |ctx, _| {
        child_seen.lock().unwrap().push(ctx.provider_key());
        async move { codec::encode(&"charged") }
    });
    let (_, version) = harness.task(&child.id).await;
    process_task(
        Arc::new(child_registry),
        harness.transport.clone(),
        &child.id,
        version,
        "worker-a",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await?;

    let keys = seen.lock().unwrap().clone();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].origin(), "orders");
    assert_eq!(keys[0].run_id(), id);
    assert_eq!(keys[0].step_id(), format!("{id}/0").as_str());
    Ok(())
}

#[tokio::test]
async fn nested_remote_child_key_keeps_the_root_run() -> Result<()> {
    let harness = Harness::new("orders");
    let id = "order-nested";

    let mut root_registry = Registry::new();
    root_registry.register(
        "wf",
        |ctx, _| async move { ctx.step("outer", vec![]).await },
    );
    harness.start(id, "wf").await;
    harness.run(&Arc::new(root_registry), id).await;

    let outer = harness.promise(&format!("{id}/0")).await;
    let mut outer_registry = Registry::new();
    outer_registry.register(
        "outer",
        |ctx, _| async move { ctx.step("inner", vec![]).await },
    );
    harness.run(&Arc::new(outer_registry), &outer.id).await;

    let inner = harness.promise(&format!("{id}/0/0")).await;
    assert_eq!(inner.tags[RUN_TAG], id);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let inner_seen = seen.clone();
    let mut inner_registry = Registry::new();
    inner_registry.register("inner", move |ctx, _| {
        inner_seen.lock().unwrap().push(ctx.provider_key());
        async move { codec::encode(&"charged") }
    });
    harness.run(&Arc::new(inner_registry), &inner.id).await;

    let keys = seen.lock().unwrap().clone();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].run_id(), id);
    assert_eq!(keys[0].step_id(), format!("{id}/0/0").as_str());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_nested_remote_child_reconciles_with_the_actual_root() -> Result<()> {
    let harness = Harness::new("orders");
    let root_id = "orders/2026/42";
    let outer_id = format!("{root_id}/0");
    let inner_id = format!("{outer_id}/0");

    // A real parent-looking prefix makes an ID-stripping shortcut attractive
    // and wrong: the actual root is identified by its tags, not its path.
    harness
        .promises
        .create(
            CreateOptions::new("orders/2026", i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "decoy"),
        )
        .await
        .expect("create decoy root");
    create_legacy_task(&harness, root_id, "wf", None).await;
    create_legacy_task(&harness, &outer_id, "outer", Some(root_id)).await;
    create_legacy_task(&harness, &inner_id, "inner", Some(&outer_id)).await;

    let inner_keys = Arc::new(Mutex::new(Vec::new()));
    let mut inner_registry = Registry::new();
    {
        let seen = inner_keys.clone();
        inner_registry.register_with_options(
            "inner",
            move |ctx, _| {
                seen.lock().unwrap().push(ctx.provider_key());
                async move { std::future::pending::<Result<Value>>().await }
            },
            RegistrationOptions::new().not_idempotent(),
        );
    }
    let inner_registry = Arc::new(inner_registry);
    let (_, version) = harness.task(&inner_id).await;
    let transport = harness.transport.clone();
    let worker = {
        let inner_registry = inner_registry.clone();
        let inner_id = inner_id.clone();
        tokio::spawn(async move {
            process_task(
                inner_registry,
                transport,
                &inner_id,
                version,
                "worker-a",
                30_000,
                Arc::new(DependencyMap::new()),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while inner_keys.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("inner effect did not run");
    worker.abort();
    let _ = worker.await;
    harness.release(&inner_id).await;

    let outer_keys = Arc::new(Mutex::new(Vec::new()));
    let inner_reconciled = Arc::new(Mutex::new(Vec::new()));
    let mut outer_registry = Registry::new();
    {
        let outer_keys = outer_keys.clone();
        let inner_reconciled = inner_reconciled.clone();
        let inner_id = inner_id.clone();
        outer_registry.register_with_options(
            "inner",
            |_ctx, _| async { Ok(Value::default()) },
            RegistrationOptions::new().not_idempotent(),
        );
        outer_registry.register_with_options(
            "outer",
            move |ctx, _| {
                outer_keys.lock().unwrap().push(ctx.provider_key());
                let inner_id = inner_id.clone();
                let inner_reconciled = inner_reconciled.clone();
                async move {
                    match ctx.step("inner", vec![]).await {
                        Err(ClientError::Interrupted { child_id }) => {
                            assert_eq!(child_id, inner_id);
                            inner_reconciled
                                .lock()
                                .unwrap()
                                .push(ctx.provider_key_for_step(child_id));
                            std::future::pending::<()>().await;
                            Ok(Value::default())
                        }
                        other => panic!("expected interrupted inner child, got {other:?}"),
                    }
                }
            },
            RegistrationOptions::new().not_idempotent(),
        );
    }
    let outer_registry = Arc::new(outer_registry);
    let (_, version) = harness.task(&outer_id).await;
    let transport = harness.transport.clone();
    let worker = {
        let outer_registry = outer_registry.clone();
        let outer_id = outer_id.clone();
        tokio::spawn(async move {
            process_task(
                outer_registry,
                transport,
                &outer_id,
                version,
                "worker-a",
                30_000,
                Arc::new(DependencyMap::new()),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while inner_reconciled.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("outer child did not reconcile the inner child");
    worker.abort();
    let _ = worker.await;
    harness.release(&outer_id).await;

    let root_reconciled = Arc::new(Mutex::new(Vec::new()));
    let mut root_registry = Registry::new();
    {
        let root_reconciled = root_reconciled.clone();
        root_registry.register_with_options(
            "outer",
            |_ctx, _| async { Ok(Value::default()) },
            RegistrationOptions::new().not_idempotent(),
        );
        root_registry.register("wf", move |ctx, _| {
            let root_reconciled = root_reconciled.clone();
            async move {
                match ctx.step("outer", vec![]).await {
                    Err(ClientError::Interrupted { child_id }) => {
                        root_reconciled
                            .lock()
                            .unwrap()
                            .push(ctx.provider_key_for_step(child_id));
                        Ok(Value::default())
                    }
                    other => panic!("expected interrupted outer child, got {other:?}"),
                }
            }
        });
    }
    harness.run(&Arc::new(root_registry), root_id).await;

    let inner_key = inner_keys.lock().unwrap()[0].clone();
    let outer_key = outer_keys.lock().unwrap()[0].clone();
    let inner_reconciled = inner_reconciled.lock().unwrap()[0].clone();
    let outer_reconciled = root_reconciled.lock().unwrap()[0].clone();

    assert_eq!(inner_key.run_id(), root_id);
    assert_eq!(outer_key.run_id(), root_id);
    assert_eq!(
        inner_reconciled, inner_key,
        "parent reconciliation must use the key the child actually used"
    );
    assert_eq!(outer_reconciled, outer_key);
    Ok(())
}

#[tokio::test]
async fn legacy_child_with_a_missing_parent_is_not_executed() -> Result<()> {
    let harness = Harness::new("orders");
    let child_id = "orders/2026/42/0/0";
    create_legacy_task(&harness, child_id, "charge", Some("orders/2026/42/0")).await;

    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let calls = calls.clone();
        registry.register("charge", move |_ctx, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(Value::default()) }
        });
    }

    let error = harness
        .try_run(&Arc::new(registry), child_id)
        .await
        .expect_err("indeterminate ancestry must not run the child");

    assert!(
        error.to_string().contains("root run identity"),
        "unexpected error: {error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(harness.promise(child_id).await.is_pending());
    Ok(())
}

#[tokio::test]
async fn legacy_child_ancestry_cycle_fails_closed() -> Result<()> {
    let harness = Harness::new("orders");
    create_legacy_task(&harness, "cycle/a", "charge", Some("cycle/b")).await;
    create_legacy_task(&harness, "cycle/b", "charge", Some("cycle/a")).await;

    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let calls = calls.clone();
        registry.register("charge", move |_ctx, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(Value::default()) }
        });
    }

    let error = harness
        .try_run(&Arc::new(registry), "cycle/a")
        .await
        .expect_err("a cyclic ancestry must not run the child");

    assert!(
        error.to_string().contains("root run identity"),
        "unexpected error: {error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(harness.promise("cycle/a").await.is_pending());
    Ok(())
}

#[tokio::test]
async fn legacy_child_ancestry_depth_is_bounded() -> Result<()> {
    let harness = Harness::new("orders");
    create_legacy_task(&harness, "deep/root", "wf", None).await;
    let mut parent = "deep/root".to_owned();
    let mut leaf = parent.clone();
    for index in 0..80 {
        let id = format!("deep/node-{index}");
        create_legacy_task(&harness, &id, "charge", Some(&parent)).await;
        parent = id.clone();
        leaf = id;
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let calls = calls.clone();
        registry.register("charge", move |_ctx, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(Value::default()) }
        });
    }

    let error = harness
        .try_run(&Arc::new(registry), &leaf)
        .await
        .expect_err("an over-deep ancestry must not run the child");

    assert!(
        error.to_string().contains("root run identity"),
        "unexpected error: {error}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn an_independent_root_with_a_child_like_id_keeps_its_own_run() -> Result<()> {
    let harness = Harness::new("orders");
    create_legacy_task(&harness, "orders/2026/42", "wf", None).await;
    let root_id = "orders/2026/42/0";
    create_legacy_task(&harness, root_id, "wf", None).await;

    let run_ids = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let run_ids = run_ids.clone();
        registry.register("wf", move |ctx, _| {
            run_ids.lock().unwrap().push(ctx.run_id().to_owned());
            async { Ok(Value::default()) }
        });
    }
    harness.run(&Arc::new(registry), root_id).await;

    assert_eq!(run_ids.lock().unwrap().as_slice(), [root_id]);
    Ok(())
}

#[tokio::test]
async fn a_legacy_detached_child_keeps_the_originating_root() -> Result<()> {
    let harness = Harness::new("orders");
    let root_id = "orders/2026/42";
    let detached_id = format!("{root_id}/0");
    create_legacy_task(&harness, root_id, "wf", None).await;
    create_legacy_task(&harness, &detached_id, "detached-fn", Some(root_id)).await;

    let keys = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let keys = keys.clone();
        registry.register("detached-fn", move |ctx, _| {
            keys.lock().unwrap().push(ctx.provider_key());
            async { Ok(Value::default()) }
        });
    }
    harness.run(&Arc::new(registry), &detached_id).await;

    let keys = keys.lock().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].run_id(), root_id);
    assert_eq!(keys[0].step_id(), detached_id);
    Ok(())
}

#[tokio::test]
async fn typescript_branch_tags_preserve_the_root_provider_identity() -> Result<()> {
    let harness = Harness::new("orders");
    let root = "order.december";
    let child = "order.december.0";
    harness
        .promises
        .create(
            CreateOptions::new(root, i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "record")
                .tag("workflow:branch", root)
                .tag("workflow:origin", "orders"),
        )
        .await?;
    harness
        .promises
        .create(
            CreateOptions::new(child, i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "record")
                .tag("workflow:branch", child)
                .tag("workflow:parent", root),
        )
        .await?;
    let keys = Arc::new(Mutex::new(Vec::new()));
    let seen = keys.clone();
    let mut registry = Registry::new();
    registry.register("record", move |ctx, _| {
        seen.lock().unwrap().push(ctx.provider_key());
        async { Ok(Value::default()) }
    });
    let registry = Arc::new(registry);
    harness.run(&registry, root).await;
    harness.run(&registry, child).await;
    let keys = keys.lock().unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].run_id(), root);
    assert_eq!(keys[1].run_id(), root);
    assert_eq!(keys[1].step_id(), child);
    Ok(())
}

#[tokio::test]
async fn tagged_ancestor_obeys_the_same_legacy_lookup_budget() -> Result<()> {
    let harness = Harness::new("orders");
    let root = "tagged-root";
    harness
        .promises
        .create(
            CreateOptions::new(root, i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "charge")
                .tag(RUN_TAG, root),
        )
        .await?;
    let mut registry = Registry::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = calls.clone();
    registry.register("charge", move |ctx, _| {
        assert_eq!(ctx.run_id(), "tagged-root");
        recorded.fetch_add(1, Ordering::SeqCst);
        async { Ok(Value::default()) }
    });
    let registry = Arc::new(registry);
    let mut parent = root.to_owned();
    for index in 1..=64 {
        let id = format!("retained-{index}");
        create_legacy_task(&harness, &id, "charge", Some(&parent)).await;
        parent = id;
    }
    create_legacy_task(&harness, "one-too-deep", "charge", Some(&parent)).await;
    harness.try_run(&registry, &parent).await?;
    assert!(harness.try_run(&registry, "one-too-deep").await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}
