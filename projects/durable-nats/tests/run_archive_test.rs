//! Archiving and deleting a finished run's journal, driven through the request
//! pipeline with in-memory storage that can stop at each durable step.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use durable_nats::archive::{self, ArchiveRef};
use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{execute_request_with_io, ExecuteError, ExecuteOptions, PipelineIo};
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, VERSION};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::state_blob::{BlobEntry, BlobKv};
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use serde_json::{json, value::RawValue, Value};

const ORIGIN: &str = "archive-origin";
const DAY: i64 = 24 * 60 * 60 * 1_000;
const LATER: i64 = 10 * DAY;

static CLOCK: std::sync::LazyLock<ServerClock> = std::sync::LazyLock::new(ServerClock::new);
static RECOVERY: std::sync::LazyLock<OutboxRecovery> =
    std::sync::LazyLock::new(OutboxRecovery::new);

// ---- Storage ----

#[derive(Default)]
struct Objects {
    entries: Mutex<BTreeMap<String, BlobEntry>>,
    revision: AtomicUsize,
    /// Fails the write or purge with this zero-based position, once.
    fail_write: Mutex<Option<usize>>,
    fail_purge: Mutex<Option<usize>>,
    writes: AtomicUsize,
}

fn reached(countdown: &Mutex<Option<usize>>) -> bool {
    let mut left = countdown.lock().unwrap();
    match *left {
        Some(0) => {
            *left = None;
            true
        }
        Some(n) => {
            *left = Some(n - 1);
            false
        }
        None => false,
    }
}

impl BlobKv for Objects {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self.entries.lock().unwrap().get(key).cloned())
    }

    async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
        self.update(key, value, 0).await
    }

    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<u64, StoreError> {
        if reached(&self.fail_write) {
            return Err(StoreError::Kv("injected object write failure".into()));
        }
        let mut entries = self.entries.lock().unwrap();
        if entries.get(key).map_or(0, |entry| entry.revision) != revision {
            return Err(StoreError::CasConflict);
        }
        self.writes.fetch_add(1, Ordering::SeqCst);
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) as u64 + 1;
        entries.insert(
            key.to_owned(),
            BlobEntry {
                value,
                revision,
                deleted: false,
            },
        );
        Ok(revision)
    }

    async fn purge(&self, key: &str, _revision: u64) -> Result<(), StoreError> {
        if reached(&self.fail_purge) {
            return Err(StoreError::Kv("injected object purge failure".into()));
        }
        self.entries.lock().unwrap().remove(key);
        Ok(())
    }
}

type Interleaved = Box<dyn FnOnce(&mut OriginState) + Send>;

/// Keeps the origin as encoded bytes, so only what is persisted survives.
#[derive(Default)]
struct Engine {
    origin: Mutex<Option<(Vec<u8>, u64)>>,
    objects: Objects,
    fail_save: AtomicBool,
    /// Commits another writer's change just before the next save.
    before_save: Mutex<Option<Interleaved>>,
    /// Commits another writer's change just before the next archive read.
    before_load: Mutex<Option<Interleaved>>,
    executes: Mutex<Vec<String>>,
}

impl Engine {
    fn state(&self) -> OriginState {
        match &*self.origin.lock().unwrap() {
            Some((bytes, _)) => serde_json::from_slice(bytes).unwrap(),
            None => OriginState::new(ORIGIN),
        }
    }

    fn state_bytes(&self) -> usize {
        self.origin.lock().unwrap().as_ref().unwrap().0.len()
    }

    fn mutate(&self, change: impl FnOnce(&mut OriginState)) {
        let mut state = self.state();
        change(&mut state);
        let mut origin = self.origin.lock().unwrap();
        let revision = origin.as_ref().map_or(0, |(_, revision)| *revision);
        *origin = Some((serde_json::to_vec(&state).unwrap(), revision + 1));
    }

    fn object_count(&self) -> usize {
        self.objects.entries.lock().unwrap().len()
    }

    async fn try_send(
        &self,
        kind: &str,
        data: Value,
        now: i64,
    ) -> Result<(i64, Value), ExecuteError> {
        self.try_send_cached(&mut Cache::new(), kind, data, now)
            .await
    }

    async fn try_send_cached(
        &self,
        cache: &mut Cache,
        kind: &str,
        data: Value,
        now: i64,
    ) -> Result<(i64, Value), ExecuteError> {
        let req = RawRequest {
            kind: kind.to_owned(),
            head: RequestHead {
                corr_id: "c".to_owned(),
                version: VERSION.to_owned(),
                origin: ORIGIN.to_owned(),
                debug_time: None,
            },
            data: RawValue::from_string(data.to_string()).unwrap(),
        };
        let reply = execute_request_with_io(
            self,
            None,
            cache,
            ORIGIN,
            &req,
            ExecuteOptions {
                now,
                headers: None,
                debug: false,
                publish_outbox: true,
                server_url: "",
                retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
                clock: &CLOCK,
                recovery: &RECOVERY,
            },
        )
        .await?
        .expect("request kinds in this test reply");
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        Ok((
            reply["head"]["status"].as_i64().unwrap(),
            reply["data"].clone(),
        ))
    }

    async fn send(&self, kind: &str, data: Value, now: i64) -> (i64, Value) {
        self.try_send(kind, data, now).await.unwrap()
    }

    async fn ok(&self, kind: &str, data: Value, now: i64) -> Value {
        let (status, data) = self.send(kind, data, now).await;
        assert_eq!(status, 200, "{kind}: {data}");
        data
    }

    async fn create(&self, id: &str, tags: Value) {
        self.ok(
            "promise.create",
            json!({"id": id, "timeoutAt": i64::MAX, "param": {"data": "cGFyYW0="}, "tags": tags}),
            1_000,
        )
        .await;
    }

    async fn resolve(&self, id: &str) {
        self.ok(
            "promise.settle",
            json!({"id": id, "state": "resolved", "value": {"data": format!("result of {id}")}}),
            2_000,
        )
        .await;
    }

    /// A finished run with a remote child, that child's own step, a detached
    /// child, a version marker and an in-flight marker, tagged the way each
    /// SDK tags them.
    async fn finished_run(&self, id: &str) -> Vec<String> {
        self.create(
            id,
            json!({"workflow:fn": "checkout", "workflow:target": "nats://w"}),
        )
        .await;
        let children = [
            (
                format!("{id}/0"),
                json!({"workflow:fn": "charge", "workflow:target": "nats://w", "workflow:parent": id}),
            ),
            (
                format!("{id}/0/0"),
                json!({"workflow:fn": "ledger", "workflow:parent": format!("{id}/0")}),
            ),
            (
                format!("{id}/1"),
                json!({"workflow:fn": "email", "workflow:branch": id, "workflow:scope": "global"}),
            ),
            (
                format!("{id}/version/fraud"),
                json!({"workflow:version": "fraud"}),
            ),
            (
                format!("{id}/0/inflight/0"),
                json!({"workflow:marker": "inflight"}),
            ),
        ];
        let mut ids = Vec::new();
        for (child, tags) in children {
            self.create(&child, tags).await;
            self.resolve(&child).await;
            ids.push(child);
        }
        self.resolve(id).await;
        ids
    }

    async fn archive(&self, id: &str) -> (i64, Value) {
        self.send(
            "archive.create",
            json!({"id": id, "olderThanMs": DAY}),
            LATER,
        )
        .await
    }

    async fn blockers(&self, id: &str) -> Vec<(String, String)> {
        let before = self.state_json();
        let (status, data) = self.archive(id).await;
        assert_eq!(status, 409, "{data}");
        assert_eq!(data["code"], "run_not_archivable");
        assert_eq!(self.state_json(), before, "a refusal must change nothing");
        assert_eq!(self.object_count(), 0);
        data["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|blocker| {
                (
                    blocker["reason"].as_str().unwrap().to_owned(),
                    blocker["id"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn state_json(&self) -> Value {
        serde_json::to_value(self.state()).unwrap()
    }
}

impl PipelineIo for Engine {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if !cache.contains_key(origin) {
            let revision = self.origin.lock().unwrap().as_ref().map_or(0, |(_, r)| *r);
            cache.insert(
                origin.to_owned(),
                CacheEntry {
                    state: self.state(),
                    revision,
                },
            );
        }
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        if self.fail_save.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Kv("injected origin save failure".into()));
        }
        if let Some(change) = self.before_save.lock().unwrap().take() {
            self.mutate(change);
        }
        let mut stored = self.origin.lock().unwrap();
        if stored.as_ref().map_or(0, |(_, revision)| *revision) != revision {
            return Err(StoreError::CasConflict);
        }
        *stored = Some((serde_json::to_vec(state)?, revision + 1));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: revision + 1,
            },
        );
        Ok(revision + 1)
    }

    async fn publish_messages(&self, messages: &[OutgoingMessage]) -> anyhow::Result<()> {
        self.executes
            .lock()
            .unwrap()
            .extend(messages.iter().map(|m| m.message.get().to_owned()));
        Ok(())
    }

    async fn publish_timeouts(&self, _: &[OutgoingTimeout]) -> anyhow::Result<()> {
        Ok(())
    }

    fn archive_chunk_bytes(&self) -> Option<usize> {
        // Small enough that every archive in this file spans several objects.
        Some(512)
    }

    async fn store_archive(&self, reference: &ArchiveRef, bytes: &[u8]) -> Result<(), StoreError> {
        archive::store_objects(&self.objects, reference, bytes).await
    }

    async fn load_archive(&self, reference: &ArchiveRef) -> Result<Option<Vec<u8>>, StoreError> {
        if let Some(change) = self.before_load.lock().unwrap().take() {
            self.mutate(change);
            self.objects.entries.lock().unwrap().clear();
        }
        archive::load_objects(&self.objects, reference).await
    }

    async fn delete_archive(&self, reference: &ArchiveRef) -> Result<(), StoreError> {
        archive::delete_objects(&self.objects, reference).await
    }
}

// ---- Reads after archiving ----

#[tokio::test]
async fn archived_records_answer_reads_exactly_as_live_ones_did() {
    let engine = Engine::default();
    let children = engine.finished_run("run").await;
    let mut requests = vec![
        ("promise.get", json!({"id": "run"})),
        ("promise.get", json!({"id": "run/0", "journalLimit": 32})),
        ("promise.get", json!({"id": "run/2"})),
        (
            "promise.register_listener",
            json!({"awaited": "run/0", "address": "nats://caller"}),
        ),
        ("task.get", json!({"id": "run/0"})),
        ("run.inspect", json!({"id": "run"})),
        ("run.inspect", json!({"id": "run/0"})),
    ];
    requests.extend(children.iter().map(|id| ("promise.get", json!({"id": id}))));
    let mut before = Vec::new();
    for (kind, data) in &requests {
        before.push(engine.send(kind, data.clone(), LATER).await);
    }
    let live = engine.ok("promise.search", json!({}), LATER).await;

    let (status, receipt) = engine.archive("run").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["archive"]["promises"], children.len());
    assert_eq!(receipt["archive"]["tasks"], 1);
    assert!(engine.object_count() > 1, "the archive must span objects");

    let state = engine.state();
    assert_eq!(state.promises.keys().collect::<Vec<_>>(), ["run"]);
    assert_eq!(state.tasks.keys().collect::<Vec<_>>(), ["run"]);
    for ((kind, data), expected) in requests.iter().zip(before) {
        assert_eq!(
            engine.send(kind, data.clone(), LATER).await,
            expected,
            "{kind} {data}"
        );
    }
    let owner = engine
        .ok("archive.get", json!({"id": "run/0"}), LATER)
        .await;
    assert_eq!(owner["runId"], "run");
    let archived = engine
        .ok("promise.search", json!({"archivedRun": "run"}), LATER)
        .await;
    assert_eq!(archived["promises"], live["promises"]);
    assert_eq!(engine.state().promises.len(), 1, "reads must not restore");
}

#[tokio::test]
async fn the_reference_is_stored_on_the_root_but_never_sent() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;

    assert!(engine.state().promises["run"]
        .tags
        .contains_key("workflow:archive"));
    for (kind, data) in [
        ("promise.get", json!({"id": "run"})),
        ("promise.search", json!({})),
        ("run.inspect", json!({"id": "run"})),
    ] {
        let reply = engine.ok(kind, data, LATER).await;
        assert!(!reply.to_string().contains("workflow:archive"), "{reply}");
    }
}

#[tokio::test]
async fn requests_cannot_supply_an_archive_reference() {
    let engine = Engine::default();
    let tags = json!({"workflow:archive": "{}", "workflow:target": "nats://w"});
    let promise = json!({"id": "p", "timeoutAt": i64::MAX, "tags": tags});
    let action = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION, "origin": ORIGIN},
        "data": promise,
    });
    for (kind, data) in [
        ("promise.create", promise.clone()),
        (
            "task.create",
            json!({"pid": "w", "ttl": 1_000, "action": action}),
        ),
        (
            "schedule.create",
            json!({"id": "s", "cron": "* * * * *", "promiseId": "p", "promiseTimeout": 1,
                   "promiseTags": tags}),
        ),
    ] {
        assert_eq!(engine.send(kind, data, 1_000).await.0, 400, "{kind}");
    }
}

// ---- Retries ----

#[tokio::test]
async fn a_retry_after_archiving_returns_the_recorded_result_and_starts_nothing() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;
    engine.executes.lock().unwrap().clear();
    let archived = engine.state_json();

    for id in ["run", "run/0", "run/1"] {
        let tags = json!({"workflow:target": "nats://w", "workflow:parent": "run"});
        let created = engine
            .ok(
                "promise.create",
                json!({"id": id, "timeoutAt": i64::MAX, "tags": tags}),
                LATER,
            )
            .await;
        assert_eq!(created["promise"]["state"], "resolved", "{id}");
        assert_eq!(
            created["promise"]["value"]["data"],
            format!("result of {id}")
        );

        let settled = engine
            .ok(
                "promise.settle",
                json!({"id": id, "state": "rejected", "value": {"data": "late"}}),
                LATER,
            )
            .await;
        assert_eq!(settled["promise"]["state"], "resolved", "{id}");
    }
    let action = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION, "origin": ORIGIN},
        "data": {"id": "run/0", "timeoutAt": i64::MAX, "tags": {"workflow:target": "nats://w"}},
    });
    let task = engine
        .ok(
            "task.create",
            json!({"pid": "w", "ttl": 1_000, "action": action}),
            LATER,
        )
        .await;
    assert_eq!(task["task"]["state"], "fulfilled");
    let (status, _) = engine
        .send(
            "task.acquire",
            json!({"id": "run/0", "version": 0, "pid": "w", "ttl": 1_000}),
            LATER,
        )
        .await;
    assert_eq!(status, 409, "a redelivered execute must not run again");

    assert!(engine.executes.lock().unwrap().is_empty());
    assert_eq!(engine.state_json(), archived);
}

#[tokio::test]
async fn nothing_new_can_join_an_archived_or_deleted_run() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;
    for deleted in [false, true] {
        if deleted {
            engine
                .ok(
                    "archive.delete",
                    json!({"id": "run", "olderThanMs": 0}),
                    LATER,
                )
                .await;
        }
        for (id, tags) in [
            ("run/2", json!({"workflow:parent": "run"})),
            (
                "run/0/1",
                json!({"workflow:parent": "run/0", "workflow:target": "nats://w"}),
            ),
            (
                "run/3",
                json!({"workflow:branch": "run", "workflow:scope": "global"}),
            ),
            ("run/inflight/0", json!({"workflow:marker": "inflight"})),
            ("run/version/new", json!({"workflow:version": "new"})),
            ("run/0/inflight/1", json!({"workflow:marker": "inflight"})),
            ("custom", json!({"workflow:parent": "run"})),
        ] {
            let (status, data) = engine
                .send(
                    "promise.create",
                    json!({"id": id, "timeoutAt": i64::MAX, "tags": tags}),
                    LATER,
                )
                .await;
            assert_eq!(
                (status, &data["code"]),
                (409, &json!("run_archived")),
                "{id}"
            );
            assert_eq!(data["runId"], "run");
        }
        let (status, data) = engine
            .send(
                "cancel.request",
                json!({"id": "run/0", "cancelId": "c", "reason": {"version": 1, "code": "x", "detail": ""}}),
                LATER,
            )
            .await;
        assert_eq!(status, if deleted { 410 } else { 409 }, "{data}");
    }
    assert_eq!(engine.state().promises.len(), 1);
}

#[tokio::test]
async fn a_repeated_cancellation_of_an_archived_child_returns_its_record() {
    let engine = Engine::default();
    engine.create("run", json!({})).await;
    for id in ["run/0", "run/1"] {
        engine.create(id, json!({"workflow:parent": "run"})).await;
    }
    engine.resolve("run/1").await;
    let cancel = |id: &str| json!({"id": id, "cancelId": "c", "reason": {"version": 1, "code": "x", "detail": ""}});
    let first = engine.ok("cancel.request", cancel("run/0"), 2_000).await;
    engine.resolve("run").await;
    assert_eq!(engine.archive("run").await.0, 200);

    let repeated = engine.ok("cancel.request", cancel("run/0"), LATER).await;
    assert_eq!(repeated["cancellation"], first["cancellation"]);
    let read = engine.ok("cancel.get", json!({"id": "run/0"}), LATER).await;
    assert_eq!(read["cancellation"], first["cancellation"]);
    let (status, data) = engine.send("cancel.request", cancel("run/1"), LATER).await;
    assert_eq!(
        (status, &data["code"]),
        (409, &json!("run_archived")),
        "a record that would be lost must not be confirmed"
    );
}

#[tokio::test]
async fn a_live_run_can_still_use_a_promise_that_was_archived() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;
    let nested = |kind: &str, data: Value| {
        json!({
            "kind": kind,
            "head": {"corrId": "a", "version": VERSION, "origin": ORIGIN},
            "data": data,
        })
    };
    let create = nested(
        "promise.create",
        json!({"id": "other", "timeoutAt": i64::MAX, "tags": {"workflow:target": "nats://w"}}),
    );
    engine
        .ok(
            "task.create",
            json!({"pid": "w", "ttl": 60_000, "action": create}),
            LATER,
        )
        .await;

    for (kind, data) in [
        (
            "promise.create",
            json!({"id": "run/0", "timeoutAt": i64::MAX, "tags": {"workflow:target": "nats://w"}}),
        ),
        (
            "promise.settle",
            json!({"id": "run/0", "state": "rejected", "value": {}}),
        ),
    ] {
        let fenced = engine
            .ok(
                "task.fence",
                json!({"id": "other", "version": 1, "action": nested(kind, data)}),
                LATER,
            )
            .await;
        assert_eq!(fenced["action"]["head"]["status"], 200);
        assert_eq!(fenced["action"]["data"]["promise"]["state"], "resolved");
        assert_eq!(
            fenced["action"]["data"]["promise"]["value"]["data"],
            "result of run/0"
        );
    }
    let refused = engine
        .ok(
            "task.fence",
            json!({"id": "other", "version": 1, "action": nested(
                "promise.create",
                json!({"id": "run/9", "timeoutAt": i64::MAX, "tags": {"workflow:parent": "run"}}),
            )}),
            LATER,
        )
        .await;
    assert_eq!(refused["action"]["head"]["status"], 409);
    assert_eq!(refused["action"]["data"]["code"], "run_archived");

    let wait = nested(
        "promise.register_callback",
        json!({"awaited": "run/0", "awaiter": "other"}),
    );
    let (status, data) = engine
        .send(
            "task.suspend",
            json!({"id": "other", "version": 1, "actions": [wait]}),
            LATER,
        )
        .await;
    assert_eq!(status, 300, "{data}");
    let callback = engine
        .ok(
            "promise.register_callback",
            json!({"awaited": "run/0", "awaiter": "other"}),
            LATER,
        )
        .await;
    assert_eq!(callback["promise"]["state"], "resolved");
    assert!(engine.state().callbacks.is_empty());
}

// ---- What must be retained ----

#[tokio::test]
async fn archive_lookup_finds_recorded_members_behind_a_live_prefix() {
    let engine = Engine::default();
    engine
        .create("run", json!({"workflow:fn": "checkout"}))
        .await;
    for id in ["run/a", "run/version"] {
        engine
            .create(id, json!({"workflow:fn": "independent"}))
            .await;
    }
    let mut records = Vec::new();
    for (id, tags) in [
        ("run/a/0", json!({"workflow:parent": "run"})),
        ("run/version/change", json!({"workflow:version": "change"})),
    ] {
        engine.create(id, tags).await;
        engine.resolve(id).await;
        records.push((id, engine.ok("promise.get", json!({"id": id}), 2_000).await));
    }
    engine.resolve("run").await;
    assert_eq!(engine.archive("run").await.0, 200);

    for (id, original) in records {
        let mut state = engine.state();
        assert!(!state.promises.contains_key(id));
        assert_eq!(
            engine.ok("promise.get", json!({"id": id}), LATER).await,
            original
        );
        archive::restore_any(&engine.objects, &mut state, id)
            .await
            .unwrap();
        assert_eq!(
            state.promises[id].value.data.as_deref(),
            original["promise"]["value"]["data"].as_str()
        );
        for independent in ["run/a", "run/version"] {
            assert!(state.promises[independent].is_pending());
        }
    }
    assert_eq!(
        engine
            .send("promise.get", json!({"id": "run/a/1"}), LATER)
            .await
            .0,
        404
    );
    let mut state = engine.state();
    assert!(matches!(
        archive::restore_any(&engine.objects, &mut state, "run/a/1").await,
        Err(archive::RestoreError::Unavailable)
    ));
    assert!(!state.promises.contains_key("run/a/0"));
}

#[tokio::test]
async fn archive_lookup_skips_unavailable_ancestors_of_a_live_run() {
    let engine = Engine::default();
    engine.finished_run("order").await;
    engine
        .create("order.other", json!({"workflow:fn": "independent"}))
        .await;
    assert_eq!(engine.archive("order").await.0, 200);
    engine.objects.entries.lock().unwrap().clear();

    let created = engine
        .try_send(
            "promise.create",
            json!({"id": "order.other/0", "timeoutAt": i64::MAX, "tags": {"workflow:parent": "order.other"}}),
            LATER,
        )
        .await;
    assert!(matches!(created, Ok((200, _))), "{created:?}");
    let probe = engine
        .send("promise.get", json!({"id": "order.other/1"}), LATER)
        .await;
    assert_eq!(probe.0, 404);
    assert!(matches!(
        engine
            .try_send("promise.get", json!({"id": "order/0"}), LATER)
            .await,
        Err(ExecuteError::ArchiveUnavailable)
    ));
}

#[tokio::test]
async fn archive_lookup_restores_a_wait_target_despite_an_unrelated_broken_archive() {
    let engine = Engine::default();
    for run in ["other", "broken"] {
        engine.finished_run(run).await;
        assert_eq!(engine.archive(run).await.0, 200);
    }
    let mut state = engine.state();
    state
        .promises
        .get_mut("broken")
        .unwrap()
        .tags
        .insert("workflow:archive".into(), "invalid".into());
    let restored = archive::restore_any(&engine.objects, &mut state, "other/0").await;
    assert!(restored.is_ok(), "{restored:?}");
    assert_eq!(
        state.promises["other/0"].value.data.as_deref(),
        Some("result of other/0")
    );
    assert!(!state.promises.contains_key("broken/0"));
    for unavailable in ["other/42", "broken/0"] {
        assert!(matches!(
            archive::restore_any(&engine.objects, &mut state, unavailable).await,
            Err(archive::RestoreError::Unavailable)
        ));
    }

    engine
        .ok(
            "archive.delete",
            json!({"id":"other","olderThanMs":0}),
            LATER,
        )
        .await;
    assert!(matches!(
        archive::restore_any(&engine.objects, &mut engine.state(), "other/0").await,
        Err(archive::RestoreError::Deleted)
    ));
}

#[tokio::test]
async fn archive_lookup_persists_marker_expiry_once_on_a_read() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;
    engine
        .ok("archive.delete", json!({"id":"run","olderThanMs":0}), LATER)
        .await;
    let revision = || engine.origin.lock().unwrap().as_ref().unwrap().1;
    let prior = revision();
    let cutoff = LATER + archive::DEFAULT_TOMBSTONE_RETENTION_MS;
    for now in [cutoff - 1, cutoff, cutoff + 1] {
        let root = engine.ok("promise.get", json!({"id":"run"}), now).await;
        assert_eq!(root["promise"]["value"]["data"], "result of run");
        assert_eq!(
            archive::reference(&engine.state().promises["run"]).is_some(),
            now < cutoff
        );
        assert_eq!(revision(), prior + u64::from(now >= cutoff));
    }
}

#[tokio::test]
async fn archive_lookup_preloads_an_awaited_result_once_on_immediate_resume() {
    let engine = Engine::default();
    engine
        .create("run", json!({"workflow:fn": "checkout"}))
        .await;
    engine
        .create(
            "run/0",
            json!({"workflow:parent": "run", "workflow:branch": "run", "workflow:external":"true"}),
        )
        .await;
    engine.resolve("run/0").await;
    engine.resolve("run").await;
    let nested = |kind: &str, data: Value| {
        json!({
            "kind": kind,
            "head": {"corrId": "a", "version": VERSION, "origin": ORIGIN},
            "data": data,
        })
    };
    let create = nested(
        "promise.create",
        json!({
            "id": "other", "timeoutAt": i64::MAX, "tags": {"workflow:target": "nats://w", "workflow:branch": "run"}
        }),
    );
    engine
        .ok(
            "task.create",
            json!({"pid":"w", "ttl":60_000, "action":create}),
            LATER,
        )
        .await;
    let wait = nested(
        "promise.register_callback",
        json!({"awaited":"run/0","awaiter":"other"}),
    );
    let suspend = json!({"id":"other", "version":1, "actions":[wait]});
    let (status, live) = engine.send("task.suspend", suspend.clone(), LATER).await;
    assert_eq!(status, 300, "{live}");
    assert_eq!(live["preload"][0]["value"]["data"], "result of run/0");
    assert_eq!(engine.archive("run").await.0, 200);
    let (status, archived) = engine.send("task.suspend", suspend, LATER).await;
    assert_eq!(status, 300);
    assert_eq!(archived["preload"], live["preload"]);
}

#[tokio::test]
async fn an_unrelated_run_with_a_similar_id_is_left_alone() {
    let engine = Engine::default();
    engine.finished_run("order").await;
    engine
        .create("order.approval", json!({"workflow:external": "true"}))
        .await;
    engine.archive("order").await;

    let state = engine.state();
    assert!(state.promises["order.approval"].is_pending());
    engine.create("order.42", json!({"workflow:fn": "x"})).await;
    let found = engine
        .ok("promise.get", json!({"id": "order.42"}), LATER)
        .await;
    assert_eq!(found["promise"]["state"], "pending");
}

#[tokio::test]
async fn an_unrelated_run_can_start_and_replay_under_a_deleted_run_id() {
    let engine = Engine::default();
    engine.finished_run("order").await;
    engine.archive("order").await;
    engine
        .ok(
            "archive.delete",
            json!({"id": "order", "olderThanMs": 0}),
            LATER,
        )
        .await;

    // "order/1" was a recorded child; "order/2" and "order.0" never existed.
    for (id, status) in [
        ("order/1", 410),
        ("order/1/7", 410),
        ("order/2", 404),
        ("order.0", 404),
        ("order.2024", 404),
        ("order/01", 404),
    ] {
        let found = engine.send("promise.get", json!({"id": id}), LATER).await;
        assert_eq!(found.0, status, "{id}");
    }
    for run in ["order.42", "order/1"] {
        engine.create(run, json!({"workflow:fn": "x"})).await;
        let probe = format!("{run}/0");
        let (status, _) = engine
            .send("promise.get", json!({"id": probe}), LATER)
            .await;
        assert_eq!(status, 404, "{run} must reach the end of its own journal");
    }
}

#[tokio::test]
async fn markers_belong_to_the_nearest_run_even_if_its_id_contains_a_marker_word() {
    let engine = Engine::default();
    engine.finished_run("api").await;
    let marker = |change: &str| json!({"workflow:version": change});
    engine
        .create("api.version.2", json!({"workflow:fn": "x"}))
        .await;
    engine.create("api.version.2/version/a", marker("a")).await;
    engine.resolve("api.version.2/version/a").await;

    assert_eq!(engine.archive("api").await.0, 200);

    assert!(engine
        .state()
        .promises
        .contains_key("api.version.2/version/a"));
    engine.create("api.version.2/version/b", marker("b")).await;
}

#[tokio::test]
async fn a_record_that_only_looks_like_a_child_blocks_the_archive() {
    let engine = Engine::default();
    engine.finished_run("order").await;
    engine.create("order.42", json!({"workflow:fn": "x"})).await;

    assert_eq!(
        engine.blockers("order").await,
        [("unattributed_child".to_owned(), "order.42".to_owned())]
    );
}

#[tokio::test]
async fn unfinished_or_referenced_runs_are_refused_with_the_reason() {
    type Change = fn(&mut OriginState);
    let cases: [(&str, &str, Change); 8] = [
        ("pending", "run", |state| {
            let root = state.promises.get_mut("run").unwrap();
            root.state = "pending".into();
            root.settled_at = None;
        }),
        ("pending", "run/1", |state| {
            state.promises.get_mut("run/1").unwrap().state = "pending".into();
        }),
        ("too_recent", "run/0/0", |state| {
            state.promises.get_mut("run/0/0").unwrap().settled_at = Some(LATER - DAY + 1);
        }),
        ("settlement_time_unknown", "run/0", |state| {
            state.promises.get_mut("run/0").unwrap().settled_at = None;
        }),
        ("live_reference", "run/0", |state| {
            state
                .callbacks
                .insert("run/0".into(), vec!["waiting-parent".into()]);
        }),
        ("live_reference", "run/0", |state| {
            state
                .listeners
                .insert("run/0".into(), vec!["nats://caller".into()]);
        }),
        ("live_reference", "run/0", |state| {
            let mut task = state.tasks["run"].clone();
            task.id = "waiting-parent".into();
            task.state = "pending".into();
            task.resumes = vec!["run/0".into()];
            state.tasks.insert(task.id.clone(), task);
        }),
        ("no_history", "run", |state| {
            state.promises.retain(|id, _| id == "run");
        }),
    ];
    for (index, (reason, id, change)) in cases.into_iter().enumerate() {
        let engine = Engine::default();
        engine.finished_run("run").await;
        engine.mutate(change);
        assert_eq!(
            engine.blockers("run").await,
            [(reason.to_owned(), id.to_owned())],
            "case {index}"
        );
    }

    let engine = Engine::default();
    engine.finished_run("run").await;
    assert!(engine
        .blockers("run/0")
        .await
        .contains(&("not_a_root".to_owned(), "run/0".to_owned())));
    assert!(engine
        .blockers("run/1")
        .await
        .contains(&("not_a_root".to_owned(), "run/1".to_owned())));
}

#[tokio::test]
async fn a_child_run_with_its_own_id_is_archived_separately() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.finished_run("invoice").await;
    engine.mutate(|state| {
        let tags = &mut state.promises.get_mut("invoice").unwrap().tags;
        tags.insert("workflow:parent".into(), "run".into());
    });

    assert_eq!(engine.archive("run").await.0, 200);
    assert!(engine.state().promises.contains_key("invoice/0"));
    assert_eq!(engine.archive("invoice").await.0, 200);
    for id in ["run/0", "invoice/0"] {
        engine.ok("promise.get", json!({"id": id}), LATER).await;
    }
}

#[tokio::test]
async fn an_unreconciled_cancellation_blocks_the_archive() {
    let engine = Engine::default();
    engine
        .create("run", json!({"workflow:target": "nats://w"}))
        .await;
    engine
        .create("run/0", json!({"workflow:parent": "run"}))
        .await;
    engine
        .create("run/inflight/0", json!({"workflow:marker": "inflight"}))
        .await;
    engine
        .ok(
            "cancel.request",
            json!({"id": "run", "cancelId": "c", "reason": {"version": 1, "code": "x", "detail": ""}}),
            2_000,
        )
        .await;
    engine.mutate(|state| state.promises.get_mut("run/0").unwrap().settled_at = Some(2_000));
    engine.resolve("run/0").await;
    engine.resolve("run/inflight/0").await;

    assert_eq!(
        engine.blockers("run").await,
        [("unresolved_effect".to_owned(), "run".to_owned())]
    );
    engine
        .ok(
            "cancel.reconcile",
            json!({"id": "run", "outcome": "no_effect", "evidence": "ledger"}),
            3_000,
        )
        .await;
    assert_eq!(engine.archive("run").await.0, 200);
}

#[tokio::test]
async fn a_dry_run_predicts_the_archive_and_changes_nothing() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    let before = engine.state_json();

    let plan = engine
        .ok(
            "archive.create",
            json!({"id": "run", "olderThanMs": DAY, "dryRun": true}),
            LATER,
        )
        .await;
    assert_eq!(engine.state_json(), before);
    assert_eq!(engine.object_count(), 0);

    let (_, receipt) = engine.archive("run").await;
    assert_eq!(receipt["archive"], plan["archive"]);
}

// ---- Interruption and races ----

#[tokio::test]
async fn an_archive_interrupted_at_any_step_keeps_the_journal_and_can_be_repeated() {
    let complete = Engine::default();
    complete.finished_run("run").await;
    complete.archive("run").await;
    let objects = complete.object_count();

    for step in 0..=objects {
        let engine = Engine::default();
        engine.finished_run("run").await;
        let before = engine.state_json();
        if step < objects {
            *engine.objects.fail_write.lock().unwrap() = Some(step);
        } else {
            engine.fail_save.store(true, Ordering::SeqCst);
        }

        let request = json!({"id": "run", "olderThanMs": DAY});
        let error = engine
            .try_send("archive.create", request.clone(), LATER)
            .await
            .unwrap_err();
        assert!(matches!(error, ExecuteError::Save(_)), "step {step}");
        assert_eq!(engine.state_json(), before, "step {step}");

        let receipt = engine.ok("archive.create", request.clone(), LATER).await;
        assert_eq!(receipt["alreadyArchived"], false);
        assert_eq!(engine.object_count(), objects, "no orphan at step {step}");
        assert_eq!(
            engine.objects.writes.load(Ordering::SeqCst),
            objects,
            "objects already written are reused at step {step}"
        );

        // The reply of the second attempt can be lost as well.
        let repeated = engine.ok("archive.create", request, LATER + DAY).await;
        assert_eq!(repeated["alreadyArchived"], true);
        assert_eq!(repeated["archive"], receipt["archive"]);
        let child = engine
            .ok("promise.get", json!({"id": "run/0"}), LATER)
            .await;
        assert_eq!(child["promise"]["value"]["data"], "result of run/0");
    }
}

#[tokio::test]
async fn a_reference_registered_during_an_archive_wins() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    *engine.before_save.lock().unwrap() = Some(Box::new(|state| {
        let mut task = state.tasks["run"].clone();
        task.id = "waiting-parent".into();
        task.state = "pending".into();
        task.resumes = vec!["run/0".into()];
        state.tasks.insert(task.id.clone(), task);
    }));

    let (status, data) = engine.archive("run").await;

    assert_eq!(status, 409, "{data}");
    assert_eq!(data["blockers"][0]["reason"], "live_reference");
    assert_eq!(data["blockers"][0]["by"], "waiting-parent");
    assert!(engine.state().promises.contains_key("run/0"));
}

#[tokio::test]
async fn a_change_that_does_not_block_is_included_in_the_archive() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    *engine.before_save.lock().unwrap() = Some(Box::new(|state| {
        let mut late = state.promises["run/1"].clone();
        late.id = "run/2".into();
        state.promises.insert(late.id.clone(), late);
    }));

    assert_eq!(engine.archive("run").await.0, 200);

    assert_eq!(engine.state().promises.len(), 1);
    engine
        .ok("promise.get", json!({"id": "run/2"}), LATER)
        .await;
}

#[tokio::test]
async fn a_caller_without_object_storage_cannot_archive() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    let mut state = engine.state();
    let req = RawRequest {
        kind: "archive.create".into(),
        head: RequestHead {
            corr_id: "c".into(),
            version: VERSION.into(),
            origin: ORIGIN.into(),
            debug_time: None,
        },
        data: RawValue::from_string(json!({"id": "run", "olderThanMs": 0}).to_string()).unwrap(),
    };

    let reply = durable_nats::handler::dispatch(&mut state, &req, None, None, LATER, false);

    let reply: Value = serde_json::from_slice(&reply.unwrap()).unwrap();
    assert_eq!(reply["head"]["status"], 501);
    assert_eq!(serde_json::to_value(&state).unwrap(), engine.state_json());
}

// ---- Deletion ----

#[tokio::test]
async fn deletion_keeps_the_tombstone_and_says_the_journal_is_gone() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    let delete = |older_than: i64| json!({"id": "run", "olderThanMs": older_than});

    let (status, data) = engine.send("archive.delete", delete(0), LATER).await;
    assert_eq!((status, &data["code"]), (409, &json!("run_not_archived")));
    engine.archive("run").await;
    let (status, data) = engine
        .send("archive.delete", delete(DAY), LATER + DAY - 1)
        .await;
    assert_eq!(status, 409);
    assert_eq!(data["blockers"][0]["reason"], "too_recent");
    engine
        .ok("promise.get", json!({"id": "run/0"}), LATER)
        .await;

    engine.ok("archive.delete", delete(DAY), LATER + DAY).await;

    assert_eq!(engine.object_count(), 0);
    let root = engine.ok("promise.get", json!({"id": "run"}), LATER).await;
    assert_eq!(root["promise"]["value"]["data"], "result of run");
    for (kind, data) in [
        ("promise.get", json!({"id": "run/0"})),
        (
            "promise.settle",
            json!({"id": "run/0", "state": "resolved"}),
        ),
        (
            "task.acquire",
            json!({"id": "run/0", "version": 0, "pid": "w", "ttl": 1}),
        ),
    ] {
        let (status, data) = engine.send(kind, data, LATER).await;
        assert_eq!(
            (status, &data["code"]),
            (410, &json!("run_archive_deleted")),
            "{kind} must not read as a shorter journal"
        );
    }
    let (status, _) = engine
        .send("promise.search", json!({"archivedRun": "run"}), LATER)
        .await;
    assert_eq!(status, 404);
    let inspection = engine.ok("run.inspect", json!({"id": "run"}), LATER).await;
    assert_eq!(inspection["missingEvidence"], json!(["deleted journal"]));
}

#[tokio::test]
async fn archive_requests_validate_before_mutating_state() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    let before = engine.state_json();
    for (kind, data) in [
        ("archive.create", json!({"id": "", "olderThanMs": 0})),
        ("archive.create", json!({"id": "run", "olderThanMs": -1})),
        ("archive.delete", json!({"id": "", "olderThanMs": 0})),
        ("archive.delete", json!({"id": "run", "olderThanMs": -1})),
    ] {
        let (status, _) = engine.send(kind, data, LATER).await;
        assert_eq!(status, 400, "{kind}");
        assert_eq!(engine.state_json(), before, "{kind} mutated state");
    }
}

#[tokio::test]
async fn an_archive_that_loses_to_a_deletion_does_not_bring_the_journal_back() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    let live = engine.state();
    engine.archive("run").await;
    engine
        .ok(
            "archive.delete",
            json!({"id": "run", "olderThanMs": 0}),
            LATER,
        )
        .await;
    let deleted = engine.state();
    // This request reads the run before the archive and the deletion commit.
    engine.mutate(|state| *state = live);
    *engine.before_save.lock().unwrap() = Some(Box::new(|state| *state = deleted));

    let (status, receipt) = engine.archive("run").await;

    assert_eq!(status, 410);
    assert_eq!(receipt["code"], "run_archive_deleted");
    assert!(engine.objects.writes.load(Ordering::SeqCst) > 0);
    assert_eq!(engine.object_count(), 0);
}

#[tokio::test]
async fn an_archive_never_starts_from_a_cached_state() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    let mut cache = Cache::new();
    engine.load(&mut cache, ORIGIN).await.unwrap();
    engine.archive("run").await;
    let writes = engine.objects.writes.load(Ordering::SeqCst);

    let (status, receipt) = engine
        .try_send_cached(
            &mut cache,
            "archive.create",
            json!({"id": "run", "olderThanMs": 0}),
            LATER,
        )
        .await
        .unwrap();

    assert_eq!(status, 200);
    assert_eq!(receipt["alreadyArchived"], true);
    assert_eq!(engine.objects.writes.load(Ordering::SeqCst), writes);
}

#[tokio::test]
async fn a_deletion_refused_after_a_conflict_keeps_the_archive() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;
    let objects = engine.object_count();
    *engine.before_save.lock().unwrap() = Some(Box::new(|state| {
        let root = state.promises.get_mut("run").unwrap();
        let raw = root.tags.get_mut("workflow:archive").unwrap();
        *raw = raw.replace(
            &format!("\"archivedAt\":{LATER}"),
            &format!("\"archivedAt\":{}", LATER + DAY),
        );
    }));

    let (status, _) = engine
        .send(
            "archive.delete",
            json!({"id": "run", "olderThanMs": DAY}),
            LATER + DAY,
        )
        .await;

    assert_eq!(status, 409);
    assert_eq!(engine.object_count(), objects);
    engine
        .ok("promise.get", json!({"id": "run/0"}), LATER)
        .await;
}

#[tokio::test]
async fn an_interrupted_deletion_finishes_when_repeated() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;
    *engine.objects.fail_purge.lock().unwrap() = Some(1);
    let request = json!({"id": "run", "olderThanMs": 0});

    engine
        .try_send("archive.delete", request.clone(), LATER)
        .await
        .unwrap_err();
    assert!(engine.object_count() > 0);
    let (status, _) = engine
        .send("promise.get", json!({"id": "run/0"}), LATER)
        .await;
    assert_eq!(status, 410, "a half-deleted archive must not be served");

    let receipt = engine.ok("archive.delete", request, LATER).await;
    assert_eq!(receipt["alreadyDeleted"], true);
    assert_eq!(engine.object_count(), 0);
}

#[tokio::test]
async fn a_read_racing_a_deletion_sees_the_deletion() {
    let engine = Engine::default();
    engine.finished_run("run").await;
    engine.archive("run").await;
    *engine.before_load.lock().unwrap() = Some(Box::new(|state| {
        let root = state.promises.get_mut("run").unwrap();
        let raw = root.tags.get_mut("workflow:archive").unwrap();
        *raw = raw.replace("\"stored\"", "\"deleted\"");
    }));

    let (status, _) = engine
        .send("promise.get", json!({"id": "run/0"}), LATER)
        .await;

    assert_eq!(status, 410);
}

#[tokio::test]
async fn a_lost_or_corrupted_archive_is_an_error_and_not_an_empty_journal() {
    for corrupt in [false, true] {
        let engine = Engine::default();
        engine.finished_run("run").await;
        engine.archive("run").await;
        {
            let mut entries = engine.objects.entries.lock().unwrap();
            let key = entries.keys().next().unwrap().clone();
            if corrupt {
                entries.get_mut(&key).unwrap().value[0] ^= 1;
            } else {
                entries.remove(&key);
            }
        }

        let error = engine
            .try_send("promise.get", json!({"id": "run/0"}), LATER)
            .await
            .unwrap_err();

        assert!(matches!(error, ExecuteError::ArchiveUnavailable));
        engine.ok("promise.get", json!({"id": "run"}), LATER).await;
    }
}

// ---- Accumulation ----

#[tokio::test]
async fn expired_journals_stop_accumulating_across_cycles() {
    let engine = Engine::default();
    let mut sizes = HashMap::new();
    for cycle in 0..8 {
        let id = format!("run-{cycle}");
        engine.finished_run(&id).await;
        let live = engine.state_bytes();
        engine.archive(&id).await;
        engine
            .ok("archive.delete", json!({"id": id, "olderThanMs": 0}), LATER)
            .await;
        assert_eq!(engine.object_count(), 0);
        assert!(engine.state_bytes() < live);
        sizes.insert(cycle, engine.state_bytes());
    }

    let state = engine.state();
    assert_eq!(state.promises.len(), 8, "one tombstone per run");
    assert_eq!(state.tasks.len(), 8);
    let per_run = (sizes[&7] - sizes[&3]) / 4;
    println!("MEASURED retained bytes per deleted run: {per_run}");
    assert!(per_run < 1_024, "{per_run} bytes retained per run");
}
