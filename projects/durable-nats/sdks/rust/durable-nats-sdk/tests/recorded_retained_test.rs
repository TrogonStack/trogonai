//! Recorded helpers return the value retained by the engine when another
//! execution wins the race for the same journal position.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, EffectsCache};
use durable_nats_sdk::error::Result;
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::{
    EpochMillis, UnitInterval, Uuid, NOW_FUNCTION, RANDOM_FUNCTION, UUID_FUNCTION,
};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::Registry;
use futures::Stream;

#[derive(Clone, Copy, Debug)]
enum RecordedKind {
    Now,
    Random,
    Uuid,
}

impl RecordedKind {
    const ALL: [Self; 3] = [Self::Now, Self::Random, Self::Uuid];

    fn function(self) -> &'static str {
        match self {
            Self::Now => NOW_FUNCTION,
            Self::Random => RANDOM_FUNCTION,
            Self::Uuid => UUID_FUNCTION,
        }
    }

    fn retained_value(self) -> Value {
        match self {
            Self::Now => codec::encode(&EpochMillis::new(1_700_000_000_123)).unwrap(),
            Self::Random => codec::encode(&UnitInterval::new(0.25).unwrap()).unwrap(),
            Self::Uuid => {
                codec::encode(&Uuid::new("00112233-4455-4677-8899-aabbccddeeff").unwrap()).unwrap()
            }
        }
    }

    async fn call(self, ctx: &Context) -> Result<Value> {
        match self {
            Self::Now => codec::encode(&ctx.now().await?),
            Self::Random => codec::encode(&ctx.random().await?),
            Self::Uuid => codec::encode(&ctx.uuid().await?),
        }
    }
}

fn context(transport: Arc<Transport>, root_id: &str) -> Context {
    Context::new(
        root_id,
        0,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        transport,
        Arc::new(DependencyMap::new()),
    )
}

async fn create_root(promises: &PromiseClient, root_id: &str) {
    promises
        .create(
            CreateOptions::new(root_id, i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "wf"),
        )
        .await
        .expect("create root");
}

async fn existing_settled_record_wins(kind: RecordedKind) {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    let root_id = "existing";
    let child_id = format!("{root_id}/0");
    let retained = kind.retained_value();

    create_root(&promises, root_id).await;
    promises
        .create(
            CreateOptions::new(&child_id, i64::MAX)
                .tag("workflow:fn", kind.function())
                .tag("workflow:branch", root_id),
        )
        .await
        .expect("create child");
    promises
        .resolve(&child_id, retained.clone())
        .await
        .expect("settle child");

    let observed = kind
        .call(&context(transport, root_id))
        .await
        .expect("recorded call");
    assert_eq!(observed.data, retained.data, "{kind:?} create reply");
}

struct CompetingSettlement {
    inner: Arc<LocalNetwork>,
    child_id: String,
    retained: Value,
    raced: AtomicBool,
}

#[async_trait]
impl Network for CompetingSettlement {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: serde_json::Value = serde_json::from_str(&request_json)?;
        let is_child_settle = request["kind"] == "promise.settle"
            && request["data"]["id"].as_str() == Some(self.child_id.as_str());

        if is_child_settle && !self.raced.swap(true, Ordering::SeqCst) {
            let mut winner = request.clone();
            winner["data"]["value"] = serde_json::to_value(&self.retained)?;
            self.inner.send(winner.to_string()).await?;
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

async fn retained_settlement_wins(kind: RecordedKind) {
    let inner = Arc::new(LocalNetwork::new());
    let retained = kind.retained_value();
    let network = Arc::new(CompetingSettlement {
        inner,
        child_id: "race/0".to_owned(),
        retained: retained.clone(),
        raced: AtomicBool::new(false),
    });
    let transport = Arc::new(Transport::new(network.clone(), "test"));
    let promises = PromiseClient::new(transport.clone());

    create_root(&promises, "race").await;
    let observed = kind
        .call(&context(transport, "race"))
        .await
        .expect("recorded call");

    assert!(network.raced.load(Ordering::SeqCst), "{kind:?} race");
    assert_eq!(observed.data, retained.data, "{kind:?} settle reply");
}

#[tokio::test]
async fn recorded_helpers_return_the_retained_engine_value() {
    for kind in RecordedKind::ALL {
        existing_settled_record_wins(kind).await;
        retained_settlement_wins(kind).await;
    }
}
