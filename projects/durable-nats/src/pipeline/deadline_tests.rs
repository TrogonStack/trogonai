use super::*;
use crate::clock::ClockProbe;
use crate::protocol::{RequestHead, TASK_RETRY_TTL, VERSION};
use crate::store::{CacheEntry, OriginState};
use serde_json::{json, value::to_raw_value, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const ORIGIN: &str = "workflow";
const DEADLINE: i64 = 100_000;

struct Fixture {
    state: Mutex<OriginState>,
    cache_hits: Mutex<Vec<bool>>,
    clock: ServerClock,
    conflict: AtomicBool,
}

impl Fixture {
    fn new(host: i64) -> Self {
        Self {
            state: Mutex::new(OriginState::new(ORIGIN)),
            cache_hits: Mutex::new(Vec::new()),
            clock: ServerClock::with_local_source(move || host),
            conflict: AtomicBool::new(false),
        }
    }

    fn probe(&self, now: i64) {
        let local = self.clock.monotonic_now();
        self.clock.observe_probe(ClockProbe {
            sent: local,
            received: local,
            server_millis: now,
        });
    }

    async fn call(
        &self,
        transport: Transport,
        kind: &str,
        data: Value,
        request_time: i64,
    ) -> Result<Value, ExecuteError> {
        self.call_with_executor(
            &RequestExecutor::default(),
            transport,
            kind,
            data,
            request_time,
        )
        .await
    }

    async fn call_with_executor(
        &self,
        executor: &RequestExecutor,
        transport: Transport,
        kind: &str,
        data: Value,
        request_time: i64,
    ) -> Result<Value, ExecuteError> {
        let req = RawRequest {
            kind: kind.into(),
            head: RequestHead {
                corr_id: "probe".into(),
                version: VERSION.into(),
                origin: ORIGIN.into(),
                debug_time: (transport == Transport::Nats).then_some(request_time),
            },
            data: to_raw_value(&data).unwrap(),
        };
        let bytes = executor
            .execute_with_io(
                self,
                None,
                ORIGIN,
                &req,
                ExecuteOptions {
                    now: request_time,
                    headers: None,
                    debug: false,
                    publish_outbox: false,
                    server_url: "",
                    retry_ttl: TASK_RETRY_TTL,
                    clock: &self.clock,
                    recovery: &OutboxRecovery::new(),
                },
                None,
                transport,
            )
            .await?
            .unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["head"]["status"], 200, "{kind}: {reply}");
        Ok(reply["data"].clone())
    }
}

impl PipelineIo for Fixture {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        let hit = cache.contains_key(origin);
        self.cache_hits.lock().unwrap().push(hit);
        if hit {
            return Ok(());
        }
        let state = self.state.lock().unwrap().clone();
        cache.insert(origin.into(), CacheEntry { state, revision: 1 });
        Ok(())
    }

    async fn save(
        &self,
        _: &mut Cache,
        _: &str,
        state: &OriginState,
        _: u64,
    ) -> Result<u64, StoreError> {
        if self.conflict.swap(false, Ordering::SeqCst) {
            self.probe(DEADLINE);
            return Err(StoreError::CasConflict);
        }
        *self.state.lock().unwrap() = state.clone();
        Ok(2)
    }

    async fn publish_messages(&self, _: &[OutgoingMessage]) -> anyhow::Result<()> {
        unreachable!()
    }
    async fn publish_timeouts(&self, _: &[OutgoingTimeout]) -> anyhow::Result<()> {
        unreachable!()
    }
}

#[tokio::test]
async fn promise_get_loads_fresh_once_on_both_transports() {
    for transport in [Transport::Nats, Transport::ConnectRpc] {
        let now = DEADLINE - 1;
        let f = Fixture::new(now);
        f.probe(now);
        let reader = RequestExecutor::default();
        for id in ["p", "sibling"] {
            f.call_with_executor(
                &reader,
                transport,
                "promise.create",
                json!({"id":id,"timeoutAt":DEADLINE}),
                now,
            )
            .await
            .unwrap();
        }
        assert_eq!(*f.cache_hits.lock().unwrap(), [false, true]);

        f.call(
            transport,
            "promise.settle",
            json!({"id":"p","state":"resolved"}),
            now,
        )
        .await
        .unwrap();
        assert!(reader.idle.lock().unwrap()[ORIGIN].state.promises["p"].is_pending());
        f.cache_hits.lock().unwrap().clear();
        let reply = f
            .call_with_executor(&reader, transport, "promise.get", json!({"id":"p"}), now)
            .await
            .unwrap();
        assert_eq!(reply["promise"]["state"], "resolved");
        assert_eq!(*f.cache_hits.lock().unwrap(), [false]);

        // A get can still settle an expired sibling and must retry a conflicting save.
        f.probe(DEADLINE);
        f.conflict.store(true, Ordering::SeqCst);
        f.cache_hits.lock().unwrap().clear();
        f.call_with_executor(&reader, transport, "promise.get", json!({"id":"p"}), now)
            .await
            .unwrap();
        assert_eq!(*f.cache_hits.lock().unwrap(), [false, false]);
        let state = f.state.lock().unwrap();
        assert_eq!(state.promises["sibling"].state, "rejected_timedout");
        assert_eq!(state.promises["sibling"].settled_at, Some(DEADLINE));
    }
}

#[tokio::test]
async fn workflow_deadline_uses_the_probe_on_both_transports() {
    for transport in [Transport::Nats, Transport::ConnectRpc] {
        for host in [DEADLINE - 10_000, DEADLINE + 10_000] {
            let f = Fixture::new(host);
            let create = json!({"id":"normal","timeoutAt":DEADLINE});
            assert!(f
                .call(transport, "promise.create", create.clone(), host)
                .await
                .is_err());
            assert!(f.state.lock().unwrap().promises.is_empty());
            f.probe(DEADLINE - 1);
            let created = f
                .call(transport, "promise.create", create, host)
                .await
                .unwrap();
            assert_eq!(created["promise"]["state"], "pending");
            assert_eq!(created["promise"]["createdAt"], DEADLINE - 1);
            f.call(
                transport,
                "promise.create",
                json!({"id":"timer","timeoutAt":DEADLINE,"tags":{"workflow:timer":"true"}}),
                host,
            )
            .await
            .unwrap();
            for now in [DEADLINE - 1, DEADLINE, DEADLINE + 1] {
                f.probe(now);
                for (id, terminal, seq) in
                    [("normal", "rejected_timedout", 1), ("timer", "resolved", 2)]
                {
                    let reply = f
                        .call(transport, "promise.get", json!({"id":id}), host)
                        .await
                        .unwrap();
                    let p = &reply["promise"];
                    if now < DEADLINE {
                        assert_eq!(p["state"], "pending");
                        assert!(p["settlementSeq"].is_null());
                    } else {
                        assert_eq!(p["state"], terminal);
                        assert_eq!(p["settledAt"], DEADLINE);
                        assert_eq!(p["settlementSeq"], seq);
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn workflow_deadline_is_resampled_after_conflict() {
    for transport in [Transport::Nats, Transport::ConnectRpc] {
        let f = Fixture::new(DEADLINE - 1);
        f.probe(DEADLINE - 1);
        f.conflict.store(true, Ordering::SeqCst);
        let reply = f
            .call(
                transport,
                "promise.create",
                json!({"id":"p","timeoutAt":DEADLINE}),
                DEADLINE - 1,
            )
            .await
            .unwrap();
        assert_eq!(reply["promise"]["state"], "rejected_timedout");
        assert_eq!(reply["promise"]["settlementSeq"], 1);
    }
}

fn task(id: &str) -> Value {
    json!({
        "pid": "worker",
        "ttl": 1000,
        "action": {
            "kind": "promise.create",
            "data": {"id": id, "timeoutAt": DEADLINE, "tags": {"workflow:target": "nats://worker"}}
        }
    })
}

#[tokio::test]
async fn workflow_deadline_ignores_request_time_for_the_entire_origin() {
    let f = Fixture::new(DEADLINE - 500);
    let now = DEADLINE - 500;
    f.probe(now);
    let n = Transport::Nats;
    for id in ["p", "sibling"] {
        f.call(
            n,
            "promise.create",
            json!({"id":id,"timeoutAt":DEADLINE,"tags":{"workflow:external":"true"}}),
            now,
        )
        .await
        .unwrap();
    }
    f.call(n, "task.create", task("waiter"), now).await.unwrap();
    let callback = json!({
        "kind": "promise.register_callback",
        "data": {"awaiter": "waiter", "awaited": "sibling"}
    });
    let suspend = json!({"id": "waiter", "version": 1, "actions": [callback]});
    f.call(n, "task.suspend", suspend, now).await.unwrap();
    f.call(
        n,
        "promise.register_listener",
        json!({"awaited":"sibling","address":"nats://listener"}),
        now,
    )
    .await
    .unwrap();
    let before = serde_json::to_value(&*f.state.lock().unwrap()).unwrap();
    for supplied in [0, DEADLINE + 100_000] {
        let read = f
            .call(n, "promise.get", json!({"id":"p"}), supplied)
            .await
            .unwrap();
        assert_eq!(read["promise"]["state"], "pending");
        let state = f.state.lock().unwrap();
        assert!(state.promises["sibling"].is_pending());
        assert_eq!(state.tasks["waiter"].state, "suspended");
        assert_eq!(serde_json::to_value(&*state).unwrap(), before);
    }
}

#[tokio::test]
async fn workflow_deadline_ignores_request_time_for_create_renew_and_fulfill() {
    for supplied in [0, DEADLINE + 100_000] {
        let f = Fixture::new(DEADLINE - 500);
        let n = Transport::Nats;
        f.probe(DEADLINE - 500);
        f.call(n, "task.create", task("job"), supplied)
            .await
            .unwrap();
        assert_eq!(
            f.state.lock().unwrap().promises["job"].created_at,
            DEADLINE - 500
        );
        f.probe(DEADLINE - 400);
        f.call(
            n,
            "task.heartbeat",
            json!({"pid":"worker","tasks":[{"id":"job","version":1}]}),
            supplied,
        )
        .await
        .unwrap();
        assert_eq!(
            f.state.lock().unwrap().tasks["job"].timeout_at,
            Some(DEADLINE + 600)
        );
        f.probe(DEADLINE - 300);
        let settle = json!({
            "kind": "promise.settle",
            "data": {"id": "job", "state": "resolved"}
        });
        let fulfill = json!({"id": "job", "version": 1, "action": settle});
        f.call(n, "task.fulfill", fulfill, supplied).await.unwrap();
        let state = f.state.lock().unwrap();
        assert_eq!(state.promises["job"].state, "resolved");
        assert_eq!(state.promises["job"].settled_at, Some(DEADLINE - 300));
    }
}

#[tokio::test]
async fn workflow_deadline_stops_on_staleness_or_leader_change_until_reprobed() {
    use crate::clock::{Authority, ClockFailure, Readiness};
    use std::sync::{atomic::AtomicI64, Arc};

    for transport in [Transport::Nats, Transport::ConnectRpc] {
        let local = Arc::new(AtomicI64::new(0));
        let source = local.clone();
        let mut f = Fixture::new(0);
        f.clock = ServerClock::with_local_source(move || source.load(Ordering::SeqCst));
        let leader = |name: &str| {
            Some(Authority {
                stream_created_nanos: 10,
                leader: Some(name.into()),
            })
        };
        f.clock.observe_authority(leader("A"));
        f.probe(DEADLINE - 1);
        f.call(
            transport,
            "promise.create",
            json!({"id":"p","timeoutAt":DEADLINE}),
            0,
        )
        .await
        .unwrap();
        let get = || f.call(transport, "promise.get", json!({"id":"p"}), DEADLINE + 1);
        f.clock.probe_failed(ClockFailure::ProbeTimedOut);
        assert_eq!(f.clock.deadline_diagnostics().state, Readiness::Degraded);
        assert_eq!(get().await.unwrap()["promise"]["state"], "pending");
        local.store(65_001, Ordering::SeqCst);
        assert!(matches!(get().await, Err(ExecuteError::ClockUnavailable)));
        assert!(f.state.lock().unwrap().promises["p"].is_pending());
        f.probe(DEADLINE);
        f.clock.observe_authority(leader("B"));
        assert!(matches!(get().await, Err(ExecuteError::ClockUnavailable)));
        assert!(f.state.lock().unwrap().promises["p"].is_pending());
        f.probe(DEADLINE + 1);
        let p = &get().await.unwrap()["promise"];
        assert_eq!(p["state"], "rejected_timedout");
        assert_eq!(p["settledAt"], DEADLINE);
        assert_eq!(p["settlementSeq"], 1);
    }
}

#[test]
fn late_completion_cannot_replace_a_newer_cached_revision() {
    let executor = RequestExecutor::default();
    for revision in [1, 3, 2] {
        executor.retain(
            ORIGIN.to_owned(),
            CacheEntry {
                state: OriginState::new(ORIGIN),
                revision,
            },
        );
    }
    assert_eq!(executor.idle.lock().unwrap()[ORIGIN].revision, 3);
}
