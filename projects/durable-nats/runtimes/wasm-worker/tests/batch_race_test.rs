use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, DurableEngine, EffectsCache};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::worker::Registry;
use durable_nats_wasm_worker::{
    Batch, BatchEntry, HostValue, WasmWorker, JOURNAL_HEADER, MODULE_TAG,
};
use futures::Stream;
use tokio::sync::{mpsc, oneshot};

const RUN: &str = "batch-race";
const CHILD: &str = "batch-race/0";

// The effect always gets the same argument. Only the journal can distinguish
// the creates, and the guest's result uses the exact bits of both samples.
const GUEST: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "effect")
  (func (export "run") (param $input i64) (result i64)
    (i64.xor
      (i64.xor (call $now) (i64.reinterpret_f64 (call $random)))
      (i64.xor (i64.reinterpret_f64 (call $random))
               (call $call (i32.const 0) (i32.const 6) (local.get $input))))))
"#;

struct Create {
    request: String,
    batch: Batch,
    reply: oneshot::Sender<String>,
}

struct GatedNetwork {
    inner: LocalNetwork,
    creates: mpsc::UnboundedSender<Create>,
    settlements: AtomicUsize,
}

#[async_trait]
impl Network for GatedNetwork {
    async fn send(&self, request: String) -> Result<String> {
        let envelope: serde_json::Value = serde_json::from_str(&request)?;
        let data = &envelope["data"];
        match envelope["kind"].as_str() {
            Some("promise.create") if data["id"] == CHILD => {
                let header = data["param"]["headers"][JOURNAL_HEADER].as_str().unwrap();
                let (reply, receive) = oneshot::channel();
                self.creates
                    .send(Create {
                        request,
                        batch: serde_json::from_str(header)?,
                        reply,
                    })
                    .unwrap();
                return Ok(receive.await.unwrap());
            }
            Some("promise.settle") => {
                assert_eq!(data["id"], CHILD);
                self.settlements.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        self.inner.send(request).await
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

async fn attempt(transport: &Arc<Transport>, effects: &Arc<AtomicUsize>) -> Context {
    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(transport.clone())
        .load_cache(RUN, &cache)
        .await
        .unwrap();
    let mut registry = Registry::new();
    let effects = effects.clone();
    registry.register("effect", move |_, args| {
        effects.fetch_add(1, Ordering::SeqCst);
        async move {
            assert_eq!(codec::decode::<i64>(&args[0])?, Some(21));
            codec::encode(&42i64)
        }
    });
    Context::new(
        RUN,
        0,
        0,
        cache,
        Arc::new(ChildIdSequencer::new()),
        Arc::new(registry),
        transport.clone(),
        Arc::new(DependencyMap::new()),
    )
}

#[tokio::test]
async fn competing_wasm_batches_run_one_effect_and_resume_with_the_retained_values() {
    let (creates, mut pending) = mpsc::unbounded_channel();
    let network = Arc::new(GatedNetwork {
        inner: LocalNetwork::new(),
        creates,
        settlements: AtomicUsize::new(0),
    });
    let transport = Arc::new(Transport::new(network.clone(), "test"));
    let promises = PromiseClient::new(transport.clone());
    let wasm = wat::parse_str(GUEST).unwrap();
    let worker = WasmWorker::new(&wasm, transport.clone()).unwrap();
    worker.start(RUN, "wf", 21).await.unwrap();
    let root = promises.get(RUN).await.unwrap();
    assert_eq!(root.tags[MODULE_TAG], worker.module_hash().as_str());
    let effects = Arc::new(AtomicUsize::new(0));

    // Both executions must reach create with an empty cache before either
    // request reaches LocalNetwork. No sleeps or task scheduling assumptions.
    let first = worker.execute(
        attempt(&transport, &effects).await,
        vec![root.param.clone()],
    );
    let second = worker.execute(
        attempt(&transport, &effects).await,
        vec![root.param.clone()],
    );
    tokio::pin!(first, second);
    let winner = tokio::select! {
        result = &mut first => panic!("first attempt skipped create: {result:?}"),
        Some(create) = pending.recv() => create,
    };
    let stale = tokio::select! {
        result = &mut second => panic!("second attempt skipped create: {result:?}"),
        Some(create) = pending.recv() => create,
    };
    drop(pending); // Any further create must fail immediately, including on resume.
    assert_ne!(winner.batch, stale.batch);

    // Hold the winner's reply so the stale attempt sees a pending child.
    // A terminal child could mask a missing header check by skipping the effect.
    let retained = network.inner.send(winner.request).await.unwrap();
    stale
        .reply
        .send(network.inner.send(stale.request).await.unwrap())
        .unwrap();
    let error = second.await.unwrap_err();
    assert!(
        matches!(&error, ClientError::Transient(message)
        if message.contains(CHILD) && message.contains(JOURNAL_HEADER)),
        "{error:?}"
    );
    assert_eq!(effects.load(Ordering::SeqCst), 0);
    assert_eq!(network.settlements.load(Ordering::SeqCst), 0);
    let child = promises.get(CHILD).await.unwrap();
    assert!(child.is_pending());
    assert_eq!(Batch::of_promise(&child).unwrap(), winner.batch);
    assert!(promises.get(RUN).await.unwrap().is_pending());

    winner.reply.send(retained).unwrap();
    let completed = first.await.unwrap();
    let child = promises.get(CHILD).await.unwrap();
    assert!(child.is_resolved());
    assert_eq!(codec::decode::<i64>(&child.value).unwrap(), Some(42));
    assert_eq!(Batch::of_promise(&child).unwrap(), winner.batch);

    let resumed = WasmWorker::new(&wasm, transport.clone())
        .unwrap()
        .execute(attempt(&transport, &effects).await, vec![root.param])
        .await
        .unwrap();
    let [BatchEntry::Now(now), BatchEntry::Random(a), BatchEntry::Random(b)] =
        winner.batch.entries()
    else {
        panic!("unexpected retained batch: {:?}", winner.batch);
    };
    for execution in [completed, resumed] {
        assert_eq!(
            execution.trace,
            [
                HostValue::Now(now.as_i64()),
                HostValue::Random(a.as_f64()),
                HostValue::Random(b.as_f64()),
                HostValue::Call {
                    function: "effect".into(),
                    result: 42
                },
            ]
        );
        assert_eq!(
            execution.output,
            now.as_i64() ^ a.as_f64().to_bits() as i64 ^ b.as_f64().to_bits() as i64 ^ 42
        );
        assert!(execution.tail.is_empty());
    }
    assert_eq!(effects.load(Ordering::SeqCst), 1);
    assert_eq!(network.settlements.load(Ordering::SeqCst), 1);
}
