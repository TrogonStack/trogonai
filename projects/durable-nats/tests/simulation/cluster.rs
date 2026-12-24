//! Independently clocked pipeline instances over the same revision history.
use std::sync::Arc;

use durable_nats::constants::OUTBOX_LEASE_MS;
use durable_nats::pipeline::{ExecuteError, OutboxStatus, MAX_CAS_RETRIES};
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::state_blob::BlobKv;
use durable_nats::store::{kv_key, CacheEntry, StoreError};
use serde_json::{json, value::RawValue, Value};
use tokio::sync::mpsc;

use super::engine::{Reply, SimEngine, START_TIME_MS};
use super::model::Bounds;
use super::storage::{Fault, Io, Storage};

pub struct Cluster {
    pub db: Arc<Storage>,
    pub nodes: [SimEngine; 2],
    generation: usize,
}

pub fn request(origin: &str, kind: &str, data: Value) -> RawRequest {
    RawRequest {
        kind: kind.into(),
        head: RequestHead {
            corr_id: kind.into(),
            version: VERSION.into(),
            origin: origin.into(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

pub fn create(origin: &str) -> RawRequest {
    request(
        origin,
        "promise.create",
        json!({"id":"p","timeoutAt": START_TIME_MS+120_000,"tags":{"workflow:external":"true"}}),
    )
}

pub fn settle(origin: &str, state: &str) -> RawRequest {
    request(origin, "promise.settle", json!({"id":"p","state":state}))
}

pub async fn send(node: &mut SimEngine, req: &RawRequest) -> Reply {
    let reply = node.execute(req, Fault::Healthy, None).await.unwrap();
    if !req.kind.ends_with(".timeout") {
        assert_eq!(reply.status(), 200, "{}", req.kind);
    }
    reply
}

impl Cluster {
    pub fn new(diagnostics: bool) -> Self {
        let db = Arc::new(Storage::new(diagnostics));
        let nodes = std::array::from_fn(|i| SimEngine::on(db.clone(), i, START_TIME_MS));
        Self {
            db,
            nodes,
            generation: 2,
        }
    }

    pub fn step_clock(&self, node: usize, delta: i64) {
        let clock = &self.nodes[node].clock;
        clock.advance(delta);
        self.db.log(format!(
            "node={node} clock delta={delta} time={}",
            clock.now()
        ));
        if delta < 0 {
            self.db.hit("backward_step");
        }
    }

    pub fn replace(&mut self, index: usize) {
        let now = self.nodes[index].clock.now();
        self.nodes[index] = SimEngine::on(self.db.clone(), self.generation, now);
        self.db.log(format!(
            "replaced node={index} engine={} time={now}",
            self.generation
        ));
        self.generation += 1;
    }

    // No new faults. One live replacement, one expired outbox lease and
    // at most the configured number of fair recovery turns.
    pub async fn drain(&mut self, origin: &str) {
        let bounds = Bounds::default();
        let start = self.nodes[0].clock.now();
        self.step_clock(0, OUTBOX_LEASE_MS + 1);
        for _ in 0..bounds.quiesce_rounds {
            assert!(self.nodes[0].clock.now() - start <= bounds.quiesce_window_ms);
            if self.nodes[0].recover(origin).await == OutboxStatus::Empty {
                let state = self.db.state(origin);
                assert!(state.messages.is_empty() && state.timeouts.is_empty());
                return;
            }
        }
        panic!("outbox did not drain during healthy interval");
    }

    pub async fn race(
        &mut self,
        first: usize,
        revision: u64,
        premature: bool,
    ) -> Result<(), &'static str> {
        let origin = "race";
        if !self.db.state(origin).promises.contains_key("p") {
            return Ok(());
        }
        let [a, b] = &mut self.nodes;
        let (loser, winner) = if first == 0 { (a, b) } else { (b, a) };
        // A lagging read is allowed only for speculative work. Install it
        // as a cache entry so the actual root CAS must reject that version.
        let listener = request(
            origin,
            "promise.register_listener",
            json!({"awaited":"p","address":"nats://watch"}),
        );
        send(winner, &listener).await;
        let key = kv_key(origin);
        if revision >= self.db.head(&key) {
            return Err("replica_not_behind");
        }
        let context = loser.context(origin, "cache.fill");
        let io = Io::new(&self.db, context, Fault::Direct(revision));
        let old = io.entry(&key).await.unwrap().unwrap();
        let state = serde_json::from_slice(&old.value).unwrap();
        loser.cache.insert(
            origin.into(),
            CacheEntry {
                state,
                revision: old.revision,
            },
        );
        let conflicts = self
            .db
            .counts
            .lock()
            .unwrap()
            .get("stale_cas")
            .copied()
            .unwrap_or_default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let losing = settle(origin, "rejected");
        let mut call = std::pin::pin!(loser.execute(&losing, Fault::Healthy, Some(tx)));
        let paused = tokio::select! {
            Some(p) = rx.recv() => p,
            _ = &mut call => return Err("writer_did_not_pause"),
        };
        let observed = self.db.head(&key);
        if premature {
            let reply = paused.proposed.promises["p"].to_promise();
            self.db.log(format!(
                "{} emitted={} before commit revision={observed}",
                paused.context, reply.state
            ));
            check_reply(&self.db, origin, &reply.state, "reply_before_commit")?;
        }
        let winning = send(winner, &settle(origin, "resolved")).await;
        if self.db.head(&kv_key(origin)) <= observed {
            return Err("no_winning_commit");
        }
        paused.resume.send(()).unwrap();
        let retried = tokio::select! {
            reply = &mut call => reply.map_err(|_| "retry_failed")?,
            Some(_) = rx.recv() => return Err("repeat_settlement"),
        };
        if retried.status() != 200
            || retried.body["data"] != winning.body["data"]
            || self.db.state(origin).last_settlement_seq != 1
        {
            return Err("winning_settlement");
        }
        check_reply(
            &self.db,
            origin,
            retried.body["data"]["promise"]["state"].as_str().unwrap(),
            "reply_before_commit",
        )?;
        if self.db.counts.lock().unwrap().get("stale_cas") != Some(&(conflicts + 1)) {
            return Err("stale_write_accepted");
        }
        self.db.hit("direct_stale_then_conflict");
        self.db.hit("writer_reloaded");
        Ok(())
    }

    pub async fn read(&mut self, revision: u64, broken: bool) -> Result<(), &'static str> {
        let origin = "race";
        let key = kv_key(origin);
        if self.db.head(&key) <= revision {
            return Ok(());
        }
        let context = self.nodes[0].context(origin, "replica.probe");
        let mut io = Io::new(&self.db, context, Fault::Direct(revision));
        assert_eq!(io.entry(&key).await.unwrap().unwrap().revision, revision);
        io.fault = Fault::Direct(0);
        assert!(io.entry(&key).await.unwrap().is_none());
        io.fault = Fault::Healthy;
        assert_eq!(
            io.entry(&key).await.unwrap().unwrap().revision,
            self.db.head(&key)
        );
        let req = request(origin, "promise.get", json!({"id":"p"}));
        self.replace(0);
        let fault = if broken {
            Fault::Direct(revision)
        } else {
            Fault::Healthy
        };
        let reply = self.nodes[0]
            .execute(&req, fault, None)
            .await
            .map_err(|_| "read_failed")?;
        check_reply(
            &self.db,
            origin,
            reply.body["data"]["promise"]["state"]
                .as_str()
                .unwrap_or("missing"),
            "stale_terminal_read",
        )
    }

    pub async fn exhaust(&mut self) {
        let origin = "hot";
        let [a, b] = &mut self.nodes;
        send(a, &create(origin)).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let req = settle(origin, "resolved");
        let mut attempts = 0;
        {
            let mut call = std::pin::pin!(a.execute(&req, Fault::Healthy, Some(tx)));
            loop {
                tokio::select! {
                    result = &mut call => {
                        assert!(matches!(result, Err(ExecuteError::CasExhausted)));
                        break;
                    }
                    Some(p) = rx.recv() => {
                        attempts += 1;
                        assert!(attempts <= MAX_CAS_RETRIES);
                        let other = request(origin, "promise.create", json!({"id":format!("other-{attempts}"), "timeoutAt": START_TIME_MS+120_000}));
                        send(b, &other).await;
                        p.resume.send(()).unwrap();
                    }
                }
            }
        }
        assert_eq!(attempts, MAX_CAS_RETRIES);
        assert!(self.db.state(origin).promises["p"].is_pending());
        assert!(!a.cache.contains_key(origin));
        self.db.hit("exhausted");
        send(a, &req).await;
        assert_eq!(self.db.state(origin).last_settlement_seq, 1);
    }

    pub async fn failed_save(&mut self, committed: bool) {
        let origin = "save";
        send(&mut self.nodes[0], &create(origin)).await;
        let fault = if committed {
            Fault::AfterCommit
        } else {
            Fault::BeforeCommit
        };
        let outcome = self.nodes[0]
            .execute(&settle(origin, "resolved"), fault, None)
            .await;
        assert!(matches!(
            outcome,
            Err(ExecuteError::Save(StoreError::Kv(_)))
        ));
        assert!(!self.nodes[0].cache.contains_key(origin));
        assert_eq!(self.db.state(origin).promises["p"].is_settled(), committed);
        self.replace(0);
        let reply = send(&mut self.nodes[0], &settle(origin, "rejected")).await;
        let expected = if committed { "resolved" } else { "rejected" };
        assert_eq!(reply.body["data"]["promise"]["state"], expected);
        self.drain(origin).await;
        let state = self.db.state(origin);
        assert_eq!(state.promises["p"].state, expected);
        assert_eq!(state.last_settlement_seq, 1);
    }
}

fn check_reply(
    db: &Storage,
    origin: &str,
    reply: &str,
    invariant: &'static str,
) -> Result<(), &'static str> {
    let committed = db.state(origin);
    if committed.promises["p"].state == reply {
        Ok(())
    } else {
        db.log(format!(
            "invariant={invariant} observed={reply} committed={} settlement_seq={}",
            committed.promises["p"].state, committed.last_settlement_seq
        ));
        Err(invariant)
    }
}

impl Cluster {
    pub async fn authority(&mut self, failure: usize) {
        use durable_nats::pipeline::PipelineIo;
        use durable_nats::state_blob::{chunk_key, encode_manifest, BlobManifest};
        use durable_nats::store::{Cache, PayloadLimit};
        use sha2::{Digest, Sha256};

        let origin = "blob";
        let key = kv_key(origin);
        send(&mut self.nodes[0], &create(origin)).await;
        let mut state = self.db.state(origin);
        state.timeout_namespace = serde_json::from_value(json!({
            "legacy":{"after":{"kind":"promise","id":"x".repeat(1024)}}
        }))
        .unwrap();
        let limit = PayloadLimit::from_max_payload(1024);
        let bytes = serde_json::to_vec(&state).unwrap();
        let generation = format!("{:032x}", 1);
        let chunks = bytes.chunks(limit.bytes());
        let count = chunks.len();
        assert!(count > 1);
        for (index, chunk) in chunks.enumerate() {
            self.db
                .append(&chunk_key(&generation, index as u32), chunk.to_vec(), 0)
                .unwrap();
        }
        let manifest = BlobManifest {
            generation,
            length: bytes.len(),
            chunks: count as u32,
            digest: format!("{:x}", Sha256::digest(&bytes)),
        };
        let head = self
            .db
            .append(
                &key,
                encode_manifest(&manifest).unwrap(),
                self.db.head(&key),
            )
            .unwrap();
        let index = [0, 1, count + 1][failure];
        self.nodes[1].limit = limit;
        let get = request(origin, "promise.get", json!({"id":"p"}));
        let unavailable = self.nodes[1]
            .execute(&get, Fault::Unavailable(index), None)
            .await;
        assert!(
            matches!(unavailable, Err(ExecuteError::Load(StoreError::Kv(message))) if message=="authority unavailable")
        );
        assert!(!self.nodes[1].cache.contains_key(origin));
        assert_eq!(self.db.head(&key), head);
        let mut cache = Cache::new();
        self.db.hit(
            [
                "unavailable_head",
                "unavailable_chunk",
                "unavailable_revalidation",
            ][failure],
        );
        let context = self.nodes[1].context(origin, "promise.get");
        let mut io = Io::new(&self.db, context, Fault::Healthy);
        io.limit = limit;
        io.load(&mut cache, origin).await.unwrap();
        assert_eq!(cache[origin].revision, head);
        assert!(cache[origin].state.promises["p"].is_pending());
        assert_eq!(
            io.read_number.load(std::sync::atomic::Ordering::SeqCst),
            count + 2
        );
    }
}
