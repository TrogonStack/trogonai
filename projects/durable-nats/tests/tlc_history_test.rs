//! Replay the TLC history through the in-process simulator and a cold reader.
#[allow(dead_code)]
#[path = "simulation/engine.rs"]
mod engine;
#[path = "simulation/storage.rs"]
#[expect(dead_code, reason = "only the simulator injects storage faults")]
mod storage;

use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, MAX_TIMESTAMP_MS, VERSION};
use durable_nats::state_blob::{load_origin, BlobEntry, BlobKv};
use durable_nats::store::{kv_key, PayloadLimit, StoreError};
use engine::{Engine, SimEngine, ORIGIN, START_TIME_MS};
use serde_json::{json, value::RawValue, Value};

const TRACE: &str = include_str!("fixtures/tlc-stale-read.jsonl");

fn request(kind: &str, data: Value) -> RawRequest {
    RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: kind.to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

fn snapshot(engine: &SimEngine, revision: u64) -> BlobEntry {
    BlobEntry {
        revision,
        value: serde_json::to_vec(&engine.state()).unwrap(),
        deleted: false,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Reader {
    Authoritative,
    Lagging,
}

struct Replacement {
    committed: BlobEntry,
    replica: BlobEntry,
    reader: Reader,
}

impl BlobKv for Replacement {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        assert_eq!(key, kv_key(ORIGIN));
        Ok(Some(self.replica.clone()))
    }

    async fn authoritative_entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        match self.reader {
            Reader::Lagging => self.entry(key).await,
            Reader::Authoritative => {
                assert_eq!(key, kv_key(ORIGIN));
                Ok(Some(self.committed.clone()))
            }
        }
    }

    async fn create(&self, _: &str, _: Vec<u8>) -> Result<u64, StoreError> {
        panic!("read created an origin")
    }

    async fn update(&self, _: &str, _: Vec<u8>, _: u64) -> Result<u64, StoreError> {
        panic!("read updated an origin")
    }

    async fn purge(&self, _: &str, _: u64) -> Result<(), StoreError> {
        panic!("read purged an origin")
    }
}

impl Replacement {
    async fn get(&self) -> Value {
        let (mut state, _) = load_origin(self, ORIGIN, PayloadLimit::unbounded())
            .await
            .unwrap()
            .unwrap();
        let req = request("promise.get", json!({"id": "p"}));
        let bytes = dispatch(&mut state, &req, None, None, START_TIME_MS, false).unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["head"]["status"], 200);
        reply["data"]["promise"].clone()
    }
}

async fn replay(reader: Reader) -> Option<usize> {
    let mut events = TRACE
        .lines()
        .map(|line| serde_json::from_str::<[&str; 3]>(line).unwrap());
    let mut step = |actor: &str, action: &str| {
        let [source, operation, expected] = events.next().expect("missing TLC event");
        assert_eq!((source, operation), (actor, action));
        expected
    };

    let mut writer = SimEngine::new();
    let create = request(
        "promise.create",
        json!({"id":"p", "timeoutAt":MAX_TIMESTAMP_MS}),
    );
    let created = writer.call(&create).await.unwrap();
    assert_eq!(created.status(), 200);
    assert_eq!(
        created.body["data"]["promise"]["state"],
        step("Connect", "create")
    );
    let replica = snapshot(&writer, 1);
    let settle = request(
        "promise.settle",
        json!({"id":"p", "state":"resolved", "value":{"data":"winner"}}),
    );
    let reply = writer.call(&settle).await.unwrap();
    assert_eq!(writer.state().promises["p"].state, step("store", "commit"));
    let committed = snapshot(&writer, 2);
    let terminal = &reply.body["data"]["promise"];
    assert_eq!(reply.status(), 200);
    assert_eq!(terminal["state"], step("Connect", "settle"));
    assert_eq!(terminal["settlementSeq"], 1);

    assert_eq!(step("engine", "crash"), "-");
    drop(writer);
    assert_eq!(step("engine", "replace"), "-");
    let mut replacement = Replacement {
        committed,
        replica,
        reader,
    };
    let middle = replacement.get().await;
    let stale = step("NATS", "get");
    if reader == Reader::Lagging {
        assert_eq!(middle["state"], stale);
    }
    replacement.replica = replacement.committed.clone();
    assert_eq!(terminal["state"], step("store", "replicate"));
    let last = replacement.get().await;
    assert_eq!(last["state"], step("Connect", "get"));
    assert!(events.next().is_none());
    assert_eq!(&last, terminal);

    [middle, last]
        .iter()
        .position(|observed| observed != terminal)
}

#[tokio::test]
async fn recovered_history_keeps_the_stale_observation() {
    assert_eq!(replay(Reader::Lagging).await, Some(0));
    assert_eq!(replay(Reader::Authoritative).await, None);
}
