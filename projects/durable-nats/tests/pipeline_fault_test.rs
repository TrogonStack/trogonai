//! Failure-path tests for the shared execution pipeline.
//!
//! Uses an in-memory `PipelineIo` with injectable faults to pin the semantics
//! both transports rely on: cache eviction on failed saves, CAS retry and
//! exhaustion, outbox persistence across publish failures, and the
//! ack-not-retry policy when the post-publish outbox clear fails.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use durable_nats::clock::{MonotonicMillis, ServerClock};
use durable_nats::debug::DebugMode;
use durable_nats::pipeline::{
    execute_request_with_io, flush_outbox, ExecuteError, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{
    OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, Value, VERSION,
};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{
    ActorMessageIntent, Cache, CacheEntry, OriginState, PayloadLimit, StoreError,
};
use serde_json::value::RawValue;

const ORIGIN: &str = "fault-origin";

#[derive(Default)]
struct MemIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    save_calls: AtomicUsize,
    fail_save_on_call: Option<usize>,
    concurrent_timeout_on_call: Option<usize>,
    cas_conflicts: AtomicUsize,
    fail_publish: bool,
    publish_failures: AtomicUsize,
    sent_timeouts: Mutex<Vec<String>>,
    payload_limit: Option<PayloadLimit>,
    published_messages: AtomicUsize,
    published_timeouts: AtomicUsize,
    gate_publish: bool,
    in_publish: tokio::sync::Notify,
    release_publish: tokio::sync::Notify,
}

impl PipelineIo for MemIo {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if cache.contains_key(origin) {
            return Ok(());
        }
        let store = self.store.lock().unwrap();
        let entry = match store.get(origin) {
            Some((state, revision)) => CacheEntry {
                state: state.clone(),
                revision: *revision,
            },
            None => CacheEntry {
                state: OriginState::new(origin),
                revision: 0,
            },
        };
        cache.insert(origin.to_owned(), entry);
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        let call = self.save_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(limit) = self.payload_limit {
            limit.check(&serde_json::to_vec(state)?)?;
        }
        if self.fail_save_on_call == Some(call) {
            return Err(StoreError::Kv("injected save failure".to_owned()));
        }
        if self.concurrent_timeout_on_call == Some(call) {
            let mut store = self.store.lock().unwrap();
            let (stored, rev) = store.get_mut(origin).expect("state saved before the clear");
            stored.timeouts.push(OutgoingTimeout {
                source: durable_nats::protocol::TimeoutSource::Request,
                lease: None,
                op: "concurrent".to_owned(),
                subject: "concurrent-subject".to_owned(),
                schedule_at: String::new(),
                target: String::new(),
                headers: None,
                message: None,
            });
            *rev += 1;
            return Err(StoreError::CasConflict);
        }
        if self
            .cas_conflicts
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(StoreError::CasConflict);
        }
        let mut store = self.store.lock().unwrap();
        let current_rev = store.get(origin).map(|(_, r)| *r).unwrap_or(0);
        if current_rev != revision {
            return Err(StoreError::CasConflict);
        }
        let new_rev = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), new_rev));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: new_rev,
            },
        );
        Ok(new_rev)
    }

    async fn publish_messages(&self, msgs: &[OutgoingMessage]) -> anyhow::Result<()> {
        let injected = self
            .publish_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if self.fail_publish || injected {
            anyhow::bail!("injected publish failure");
        }
        self.published_messages
            .fetch_add(msgs.len(), Ordering::SeqCst);
        Ok(())
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        if self.fail_publish {
            anyhow::bail!("injected publish failure");
        }
        if self.gate_publish && !timeouts.is_empty() {
            self.in_publish.notify_one();
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                self.release_publish.notified(),
            )
            .await;
        }
        self.published_timeouts
            .fetch_add(timeouts.len(), Ordering::SeqCst);
        self.sent_timeouts
            .lock()
            .unwrap()
            .extend(timeouts.iter().map(|t| format!("{} {}", t.op, t.subject)));
        Ok(())
    }
}

fn promise_create_req(id: &str) -> RawRequest {
    let data = serde_json::json!({
        "id": id,
        "timeoutAt": 60_000,
        "param": {},
        "tags": {},
    });
    RawRequest {
        kind: "promise.create".to_owned(),
        head: RequestHead {
            corr_id: "c1".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

fn promise_get_req(id: &str) -> RawRequest {
    let data = serde_json::json!({ "id": id });
    RawRequest {
        kind: "promise.get".to_owned(),
        head: RequestHead {
            corr_id: "c2".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

fn opts() -> ExecuteOptions<'static> {
    ExecuteOptions {
        now: 1_000,
        headers: None,
        debug: false,
        publish_outbox: true,
        server_url: "",
        retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
        clock: &LOCAL_CLOCK,
        recovery: &SHARED_RECOVERY,
    }
}

static LOCAL_CLOCK: std::sync::LazyLock<ServerClock> = std::sync::LazyLock::new(ServerClock::new);
static SHARED_RECOVERY: std::sync::LazyLock<OutboxRecovery> =
    std::sync::LazyLock::new(OutboxRecovery::new);

fn status_of(resp: &[u8]) -> i64 {
    let v: serde_json::Value = serde_json::from_slice(resp).unwrap();
    v["head"]["status"].as_i64().unwrap()
}

#[tokio::test]
async fn save_failure_errors_and_evicts_cache() {
    let io = MemIo::default();
    let io = MemIo {
        fail_save_on_call: Some(1),
        ..io
    };
    let mut cache: Cache = HashMap::new();

    let err = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ExecuteError::Save(_)));
    assert!(
        !cache.contains_key(ORIGIN),
        "unpersisted dispatch mutations must be evicted so redelivery starts clean"
    );
    assert!(
        io.store.lock().unwrap().get(ORIGIN).is_none(),
        "nothing may be persisted when the save failed"
    );
}

#[tokio::test]
async fn cas_conflict_retries_and_succeeds() {
    let io = MemIo::default();
    io.cas_conflicts.store(1, Ordering::SeqCst);
    let mut cache: Cache = HashMap::new();

    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .expect("promise.create must produce a response");
    assert_eq!(status_of(&resp), 200);

    let store = io.store.lock().unwrap();
    let (state, _) = store.get(ORIGIN).expect("state persisted after retry");
    assert!(state.promises.contains_key("p1"));
    assert!(
        state.timeouts.is_empty(),
        "outbox must be cleared after successful publish"
    );
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cas_exhaustion_returns_error_without_persisting() {
    let io = MemIo::default();
    io.cas_conflicts.store(MAX_RETRIES_PLUS, Ordering::SeqCst);
    let mut cache: Cache = HashMap::new();

    let err = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ExecuteError::CasExhausted));
    assert!(io.store.lock().unwrap().get(ORIGIN).is_none());
    assert!(
        !cache.contains_key(ORIGIN),
        "every conflicted attempt must leave the cache evicted"
    );
}

const MAX_RETRIES_PLUS: usize = durable_nats::pipeline::MAX_CAS_RETRIES + 1;

#[tokio::test]
async fn publish_failure_answers_and_leaves_the_outbox_for_recovery() {
    let io = MemIo {
        fail_publish: true,
        ..MemIo::default()
    };
    let recovery = OutboxRecovery::new();
    let mut cache: Cache = HashMap::new();

    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        ExecuteOptions {
            recovery: &recovery,
            ..opts()
        },
    )
    .await
    .unwrap()
    .expect("the committed response stands");
    assert_eq!(status_of(&resp), 200);
    assert!(recovery.is_scheduled(ORIGIN));

    let store = io.store.lock().unwrap();
    let (state, _) = store.get(ORIGIN).expect("state was saved before publish");
    assert!(
        !state.timeouts.is_empty(),
        "outbox must remain persisted for recovery to resend"
    );
}

#[tokio::test]
async fn clear_save_failure_still_returns_response_and_evicts_cache() {
    let io = MemIo {
        fail_save_on_call: Some(2),
        ..MemIo::default()
    };
    let mut cache: Cache = HashMap::new();

    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .expect("response must still be delivered");
    assert_eq!(status_of(&resp), 200);
    assert_eq!(
        io.published_timeouts.load(Ordering::SeqCst),
        1,
        "outbox was published exactly once"
    );
    assert!(
        !cache.contains_key(ORIGIN),
        "stale cache entry must be evicted after a failed clear"
    );
    let store = io.store.lock().unwrap();
    let (state, _) = store.get(ORIGIN).unwrap();
    assert!(
        !state.timeouts.is_empty(),
        "dangling outbox stays persisted; msg-id dedup absorbs the eventual re-flush"
    );
}

#[tokio::test]
async fn debug_mode_defers_outbox_publishing() {
    let io = MemIo::default();
    let mut cache: Cache = HashMap::new();
    let debug_opts = ExecuteOptions {
        publish_outbox: false,
        ..opts()
    };

    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        debug_opts,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status_of(&resp), 200);
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);
    assert_eq!(io.published_messages.load(Ordering::SeqCst), 0);
    assert_eq!(
        io.save_calls.load(Ordering::SeqCst),
        1,
        "no clear-save while outbox publishing is deferred"
    );
    let store = io.store.lock().unwrap();
    let (state, _) = store.get(ORIGIN).unwrap();
    assert!(
        !state.timeouts.is_empty(),
        "outbox stays persisted for flush on debug.stop"
    );
}

#[tokio::test]
async fn read_only_request_skips_save_and_publish() {
    let io = MemIo::default();
    let mut cache: Cache = HashMap::new();

    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("missing"),
        opts(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status_of(&resp), 404);
    assert_eq!(io.save_calls.load(Ordering::SeqCst), 0);
    assert_eq!(io.published_messages.load(Ordering::SeqCst), 0);
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn read_only_request_does_not_answer_from_a_stale_cache() {
    let io = MemIo::default();
    let mut reader: Cache = HashMap::new();
    let mut writer: Cache = HashMap::new();

    let before = execute_request_with_io(
        &io,
        None,
        &mut reader,
        ORIGIN,
        &promise_get_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status_of(&before), 404);

    execute_request_with_io(
        &io,
        None,
        &mut writer,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap();

    let after = execute_request_with_io(
        &io,
        None,
        &mut reader,
        ORIGIN,
        &promise_get_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status_of(&after), 200);
}

fn promise_create_with_param(id: &str, filler: usize) -> RawRequest {
    let mut req = promise_create_req(id);
    let data = serde_json::json!({
        "id": id,
        "timeoutAt": 60_000,
        "param": {"headers": {"filler": "x".repeat(filler)}},
        "tags": {},
    });
    req.data = RawValue::from_string(data.to_string()).unwrap();
    req
}

#[tokio::test]
async fn oversized_state_is_rejected_and_leaves_state_unchanged() {
    let io = MemIo {
        payload_limit: Some(PayloadLimit::from_max_payload(4_096)),
        ..MemIo::default()
    };
    let mut cache: Cache = HashMap::new();

    let ok = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .expect("response");
    assert_eq!(status_of(&ok), 200);

    let err = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_with_param("p2", 8_192),
        opts(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ExecuteError::StateTooLarge { .. }), "{err}");
    assert!(
        !cache.contains_key(ORIGIN),
        "dirty cache entry must be evicted"
    );
    {
        let store = io.store.lock().unwrap();
        let (state, _) = store.get(ORIGIN).expect("earlier state persisted");
        assert!(state.promises.contains_key("p1"));
        assert!(!state.promises.contains_key("p2"));
    }

    let after = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p3"),
        opts(),
    )
    .await
    .unwrap()
    .expect("response");
    assert_eq!(status_of(&after), 200);
}

#[tokio::test]
async fn clear_cas_conflict_removes_only_published_entries() {
    let io = MemIo {
        concurrent_timeout_on_call: Some(2),
        ..MemIo::default()
    };
    let mut cache: Cache = HashMap::new();

    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status_of(&resp), 200);
    let subject = durable_nats::stream::promise_timeout_subject(ORIGIN, "p1");
    assert_eq!(
        *io.sent_timeouts.lock().unwrap(),
        vec![
            format!("publish {subject}"),
            "concurrent concurrent-subject".to_owned()
        ],
        "the concurrent entry survives the clear and is sent once, after the published one"
    );

    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        io.published_timeouts.load(Ordering::SeqCst),
        2,
        "nothing is republished"
    );
    let store = io.store.lock().unwrap();
    assert!(store.get(ORIGIN).unwrap().0.timeouts.is_empty());
}

#[tokio::test]
async fn recovery_migrates_legacy_timer_state_atomically_and_only_once() {
    let io = MemIo::default();
    let mut state = OriginState::new(ORIGIN);
    for req in [task_create_req("same.id"), schedule_create_req("same.id")] {
        durable_nats::handler::dispatch(&mut state, &req, None, None, 1_000, false);
    }
    for timeout in &mut state.timeouts {
        let mut tokens: Vec<_> = timeout.subject.split('.').collect();
        if tokens.len() == 5 {
            tokens.remove(3);
            timeout.subject = tokens.join(".");
        }
        timeout.lease = Some(durable_nats::protocol::OutboxLease {
            owner: 7,
            until: i64::MAX,
        });
    }
    let mut encoded = serde_json::to_value(&state).unwrap();
    encoded.as_object_mut().unwrap().remove("timeout_namespace");
    let legacy: OriginState = serde_json::from_value(encoded).unwrap();
    io.store
        .lock()
        .unwrap()
        .insert(ORIGIN.to_owned(), (legacy, 1));
    io.cas_conflicts.store(1, Ordering::SeqCst);
    let clock = ServerClock::with_local_source(|| 1_000);
    let mut cache = HashMap::new();

    assert_eq!(
        flush_outbox(&io, &mut cache, ORIGIN, &clock).await,
        OutboxStatus::Empty
    );
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 3);
    let sent = io.sent_timeouts.lock().unwrap().clone();
    assert!(
        sent.iter().all(|subject| subject.split('.').count() == 5),
        "{sent:?}"
    );
    assert_eq!(
        flush_outbox(&io, &mut cache, ORIGIN, &clock).await,
        OutboxStatus::Empty
    );
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn recovery_migrates_idle_legacy_timers_without_queued_outbox() {
    let mut io = MemIo::default();
    let mut state = OriginState::new(ORIGIN);
    for i in 0..140 {
        durable_nats::handler::dispatch(
            &mut state,
            &promise_create_req(&format!("p-{i}")),
            None,
            None,
            1_000,
            false,
        );
    }
    state.timeouts.clear();
    let mut encoded = serde_json::to_value(&state).unwrap();
    encoded.as_object_mut().unwrap().remove("timeout_namespace");
    let legacy: OriginState = serde_json::from_value(encoded).unwrap();
    io.payload_limit = Some(PayloadLimit::from_max_payload(
        serde_json::to_vec(&legacy).unwrap().len() + 2_048 + 256,
    ));
    io.store
        .lock()
        .unwrap()
        .insert(ORIGIN.to_owned(), (legacy, 1));
    let clock = ServerClock::with_local_source(|| 1_000);
    let mut cache = HashMap::new();

    for _ in 0..20 {
        if flush_outbox(&io, &mut cache, ORIGIN, &clock).await == OutboxStatus::Empty {
            break;
        }
    }
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 140);
    assert!(io.store.lock().unwrap()[ORIGIN].0.timeouts.is_empty());
}

#[tokio::test]
async fn recovery_dispatches_a_persisted_actor_message_without_new_client_traffic() {
    let io = MemIo::default();
    let mut state = OriginState::new(ORIGIN);
    state.actor_messages.insert(
        "message-1".to_owned(),
        ActorMessageIntent {
            message_id: "message-1".to_owned(),
            source_name: "sender".to_owned(),
            source_key: "a".to_owned(),
            target_name: "receiver".to_owned(),
            target_key: "b".to_owned(),
            payload: Value {
                data: Some("eyJvayI6dHJ1ZX0".to_owned()),
                headers: None,
            },
            delivered: false,
        },
    );
    io.store
        .lock()
        .unwrap()
        .insert(ORIGIN.to_owned(), (state, 1));

    let clock = ServerClock::with_local_source(|| 1_000);
    let mut cache = HashMap::new();
    assert_eq!(
        flush_outbox(&io, &mut cache, ORIGIN, &clock).await,
        OutboxStatus::Empty
    );

    let stored = &io.store.lock().unwrap()[ORIGIN].0;
    assert!(stored.actor_messages["message-1"].delivered);
    let recipient = &stored.actor_inboxes["receiver"]["b"];
    let recipient_wire = serde_json::to_value(recipient).unwrap();
    assert_eq!(
        recipient_wire["pending"],
        serde_json::json!(["message-1"])
    );
    assert_eq!(recipient_wire["records"]["message-1"]["method"], "message");
}

#[tokio::test]
async fn failed_migration_save_leaves_the_legacy_cursor_and_deadline_recoverable() {
    let io = MemIo {
        fail_save_on_call: Some(1),
        ..MemIo::default()
    };
    let mut state = OriginState::new(ORIGIN);
    durable_nats::handler::dispatch(
        &mut state,
        &promise_create_req("p1"),
        None,
        None,
        1_000,
        false,
    );
    state.timeouts.clear();
    let mut encoded = serde_json::to_value(&state).unwrap();
    encoded.as_object_mut().unwrap().remove("timeout_namespace");
    let legacy: OriginState = serde_json::from_value(encoded).unwrap();
    io.store
        .lock()
        .unwrap()
        .insert(ORIGIN.to_owned(), (legacy, 1));
    let clock = ServerClock::with_local_source(|| 1_000);
    let mut cache = HashMap::new();

    assert_eq!(
        flush_outbox(&io, &mut cache, ORIGIN, &clock).await,
        OutboxStatus::Stalled
    );
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);
    assert!(matches!(
        io.store.lock().unwrap()[ORIGIN].0.timeout_namespace,
        durable_nats::timer_migration::TimeoutNamespace::Legacy { after: None }
    ));
    assert_eq!(
        flush_outbox(&io, &mut cache, ORIGIN, &clock).await,
        OutboxStatus::Empty
    );
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn second_server_does_not_republish_an_outbox_entry_leased_by_the_first() {
    let io = MemIo {
        gate_publish: true,
        ..MemIo::default()
    };
    let first = async {
        let mut cache: Cache = HashMap::new();
        execute_request_with_io(
            &io,
            None,
            &mut cache,
            ORIGIN,
            &promise_create_req("p1"),
            opts(),
        )
        .await
        .unwrap()
    };
    let second = async {
        io.in_publish.notified().await;
        let mut cache: Cache = HashMap::new();
        let resp = execute_request_with_io(
            &io,
            None,
            &mut cache,
            ORIGIN,
            &promise_get_req("p1"),
            opts(),
        )
        .await
        .unwrap();
        io.release_publish.notify_one();
        resp
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!(status_of(&first.unwrap()), 200);
    assert_eq!(status_of(&second.unwrap()), 200);
    assert_eq!(
        io.published_timeouts.load(Ordering::SeqCst),
        1,
        "the entry being published by the first request must not be sent again"
    );
    let store = io.store.lock().unwrap();
    let (state, _) = store.get(ORIGIN).unwrap();
    assert!(
        state.timeouts.is_empty(),
        "the first request clears what it published"
    );
}

#[tokio::test]
async fn read_only_request_is_not_starved_by_conflicting_writers() {
    let io = MemIo::default();
    let mut cache: Cache = HashMap::new();
    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap();
    let saves_after_create = io.save_calls.load(Ordering::SeqCst);

    io.cas_conflicts.store(MAX_RETRIES_PLUS, Ordering::SeqCst);
    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .expect("promise.get must produce a response");
    assert_eq!(status_of(&resp), 200);
    assert_eq!(io.save_calls.load(Ordering::SeqCst), saves_after_create);
}

#[tokio::test]
async fn write_survives_a_conflict_burst_longer_than_the_old_limit() {
    let io = MemIo::default();
    io.cas_conflicts.store(8, Ordering::SeqCst);
    let mut cache: Cache = HashMap::new();
    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap()
    .expect("promise.create must produce a response");
    assert_eq!(status_of(&resp), 200);
}

fn seed_leased_timeout(io: &MemIo, until: i64) {
    let mut state = OriginState::new(ORIGIN);
    state.timeouts.push(OutgoingTimeout {
        source: durable_nats::protocol::TimeoutSource::Request,
        lease: Some(durable_nats::protocol::OutboxLease { owner: 7, until }),
        op: "publish".to_owned(),
        subject: "subject".to_owned(),
        schedule_at: String::new(),
        target: String::new(),
        headers: None,
        message: None,
    });
    io.store
        .lock()
        .unwrap()
        .insert(ORIGIN.to_owned(), (state, 1));
}

#[tokio::test]
async fn entry_under_a_live_lease_is_left_to_its_holder() {
    let io = MemIo::default();
    seed_leased_timeout(&io, i64::MAX);
    let mut cache: Cache = HashMap::new();

    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("missing"),
        opts(),
    )
    .await
    .unwrap();

    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);
    assert_eq!(
        io.store
            .lock()
            .unwrap()
            .get(ORIGIN)
            .unwrap()
            .0
            .timeouts
            .len(),
        1
    );
}

#[tokio::test]
async fn entry_under_an_expired_lease_is_published_and_cleared() {
    let io = MemIo::default();
    seed_leased_timeout(&io, 1);
    let mut cache: Cache = HashMap::new();

    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("missing"),
        opts(),
    )
    .await
    .unwrap();

    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 1);
    assert!(io
        .store
        .lock()
        .unwrap()
        .get(ORIGIN)
        .unwrap()
        .0
        .timeouts
        .is_empty());
}

#[tokio::test]
async fn failed_publish_releases_the_lease_for_recovery() {
    let io = MemIo {
        fail_publish: true,
        ..MemIo::default()
    };
    let mut cache: Cache = HashMap::new();
    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        opts(),
    )
    .await
    .unwrap();
    assert!(io
        .store
        .lock()
        .unwrap()
        .get(ORIGIN)
        .unwrap()
        .0
        .timeouts
        .iter()
        .all(|t| t.lease.is_none()));
}

const SKEW_MS: i64 = 20_000;

fn real_now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn clock_skewed_by(skew_ms: i64) -> ServerClock {
    ServerClock::with_local_source(move || real_now() + skew_ms)
}

fn synced_clock_skewed_by(skew_ms: i64) -> ServerClock {
    let clock = clock_skewed_by(skew_ms);
    clock.observe_at(real_now(), MonotonicMillis(real_now() + skew_ms));
    clock
}

fn opts_on(clock: &ServerClock) -> ExecuteOptions<'_> {
    ExecuteOptions { clock, ..opts() }
}

#[tokio::test]
async fn servers_with_clocks_twenty_seconds_apart_still_exclude_each_other() {
    let io = MemIo {
        gate_publish: true,
        ..MemIo::default()
    };
    let ahead = synced_clock_skewed_by(SKEW_MS);
    let behind = synced_clock_skewed_by(-SKEW_MS);
    let first = async {
        let mut cache: Cache = HashMap::new();
        execute_request_with_io(
            &io,
            None,
            &mut cache,
            ORIGIN,
            &promise_create_req("p1"),
            opts_on(&behind),
        )
        .await
        .unwrap()
    };
    let second = async {
        io.in_publish.notified().await;
        let mut cache: Cache = HashMap::new();
        let resp = execute_request_with_io(
            &io,
            None,
            &mut cache,
            ORIGIN,
            &promise_get_req("p1"),
            opts_on(&ahead),
        )
        .await
        .unwrap();
        io.release_publish.notify_one();
        resp
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!(status_of(&first.unwrap()), 200);
    assert_eq!(status_of(&second.unwrap()), 200);
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fast_local_clock_does_not_expire_a_live_lease_early() {
    let io = MemIo::default();
    seed_leased_timeout(&io, real_now() + 60_000);
    let mut cache: Cache = HashMap::new();
    let clock = synced_clock_skewed_by(SKEW_MS * 10);

    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("missing"),
        opts_on(&clock),
    )
    .await
    .unwrap();

    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn slow_local_clock_does_not_keep_an_expired_lease_alive() {
    let io = MemIo::default();
    seed_leased_timeout(&io, real_now() - 1_000);
    let mut cache: Cache = HashMap::new();
    let clock = synced_clock_skewed_by(-SKEW_MS);

    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("missing"),
        opts_on(&clock),
    )
    .await
    .unwrap();

    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn crashed_publishers_lease_expires_within_seconds() {
    let io = MemIo::default();
    let crashed_at = real_now();
    seed_leased_timeout(&io, crashed_at + durable_nats::constants::OUTBOX_LEASE_MS);
    let later = ServerClock::with_local_source(move || {
        crashed_at + durable_nats::constants::OUTBOX_LEASE_MS + 1
    });
    let mut cache: Cache = HashMap::new();

    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_get_req("missing"),
        opts_on(&later),
    )
    .await
    .unwrap();

    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 1);
}

#[test]
fn clock_follows_the_least_delayed_delivery() {
    let clock = ServerClock::with_local_source(|| 1_000);
    clock.observe_at(11_000, MonotonicMillis(1_000));
    clock.observe_at(10_600, MonotonicMillis(1_000));
    assert_eq!(clock.now(), 11_000);
}

#[test]
fn clock_forgets_offsets_older_than_its_window() {
    let clock = ServerClock::with_local_source(|| 0);
    clock.observe_at(5_000, MonotonicMillis(0));
    for _ in 0..32 {
        clock.observe_at(100, MonotonicMillis(0));
    }
    assert_eq!(clock.now(), 100);
}

fn request(kind: &str, data: serde_json::Value) -> RawRequest {
    RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: format!("{kind}-corr"),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

fn schedule_create_req(id: &str) -> RawRequest {
    request(
        "schedule.create",
        serde_json::json!({
            "id": id,
            "cron": "* * * * *",
            "promiseId": "{{.id}}.{{.timestamp}}",
            "promiseTimeout": 60_000,
        }),
    )
}

fn schedule_delete_req(id: &str) -> RawRequest {
    request("schedule.delete", serde_json::json!({ "id": id }))
}

fn task_create_req(id: &str) -> RawRequest {
    request(
        "task.create",
        serde_json::json!({
            "pid": "worker-1",
            "ttl": 30_000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "action", "version": VERSION},
                "data": {
                    "id": id,
                    "timeoutAt": 60_000,
                    "param": {},
                    "tags": {"workflow:target": "nats://workers/main"},
                },
            },
        }),
    )
}

#[tokio::test]
async fn renewing_a_listener_keeps_its_original_registration_and_delivers_once() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let create = request(
        "promise.create",
        serde_json::json!({
            "id": "listener-renewal",
            "timeoutAt": 60_000,
            "param": {},
            "tags": { "workflow:external": "true" },
        }),
    );
    let first = request(
        "promise.register_listener",
        serde_json::json!({"awaited": "listener-renewal", "address": "nats://first-listener"}),
    );
    let second = request(
        "promise.register_listener",
        serde_json::json!({"awaited": "listener-renewal", "address": "nats://second-listener"}),
    );
    for req in [&create, &first, &second] {
        let response = execute_request_with_io(&io, None, &mut cache, ORIGIN, req, opts())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status_of(&response), 200);
    }
    let revision = cache[ORIGIN].revision;
    for _ in 0..8 {
        let response = execute_request_with_io(&io, None, &mut cache, ORIGIN, &first, opts())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status_of(&response), 200);
    }
    assert_eq!(cache[ORIGIN].revision, revision);
    assert_eq!(
        cache[ORIGIN].state.listeners["listener-renewal"],
        ["nats://first-listener", "nats://second-listener"]
    );

    let settle = request(
        "promise.settle",
        serde_json::json!({"id": "listener-renewal", "state": "resolved", "value": {}}),
    );
    let response = execute_request_with_io(&io, None, &mut cache, ORIGIN, &settle, opts())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status_of(&response), 200);
    assert!(!cache[ORIGIN]
        .state
        .listeners
        .contains_key("listener-renewal"));
    assert_eq!(io.published_messages.load(Ordering::SeqCst), 2);
}

const LEASE_TASK: &str = "lease-ordering";

async fn lease_request_at(
    io: &MemIo,
    cache: &mut Cache,
    req: &RawRequest,
    now: i64,
) -> Result<Option<serde_json::Value>, ExecuteError> {
    execute_request_with_io(
        io,
        None,
        cache,
        ORIGIN,
        req,
        ExecuteOptions { now, ..opts() },
    )
    .await
    .map(|response| response.map(|bytes| serde_json::from_slice(&bytes).unwrap()))
}

async fn create_lease(io: &MemIo, cache: &mut Cache) -> i64 {
    let response = lease_request_at(io, cache, &task_create_req(LEASE_TASK), 1_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response["head"]["status"], 200);
    assert_eq!(response["data"]["task"]["version"], 1);
    assert_eq!(response["data"]["task"]["pid"], "worker-1");
    let state = &cache[ORIGIN].state;
    assert!(state.promises[LEASE_TASK].is_pending());
    assert!(
        state.timeouts.is_empty(),
        "the original timer was handed off"
    );
    let deadline = state.tasks[LEASE_TASK].timeout_at.unwrap();
    assert!(deadline < state.promises[LEASE_TASK].timeout_at);
    deadline
}

fn lease_timeout_req(deadline: i64) -> RawRequest {
    request(
        "task.timeout",
        serde_json::json!({
            "id": LEASE_TASK,
            "version": 1,
            "type": durable_nats::protocol::TASK_TIMEOUT_TYPE_LEASE,
            "timeoutAt": deadline,
        }),
    )
}

fn original_heartbeat_req() -> RawRequest {
    request(
        "task.heartbeat",
        serde_json::json!({ "pid": "worker-1", "tasks": [{ "id": LEASE_TASK, "version": 1 }] }),
    )
}

fn lease_fulfill_req(version: i32, receipt: &str) -> RawRequest {
    request(
        "task.fulfill",
        serde_json::json!({
            "id": LEASE_TASK,
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": { "corrId": "action", "version": VERSION },
                "data": { "id": LEASE_TASK, "state": "resolved", "value": { "data": receipt } },
            },
        }),
    )
}

async fn assert_old_lease_is_fenced(io: &MemIo, cache: &mut Cache, wake: &RawRequest, now: i64) {
    let revision = cache[ORIGIN].revision;
    let timeouts = io.published_timeouts.load(Ordering::SeqCst);
    for (request, status) in [
        (&original_heartbeat_req(), Some(200)),
        (&lease_fulfill_req(1, "stale-receipt"), Some(409)),
        (wake, None),
    ] {
        let response = lease_request_at(io, cache, request, now).await.unwrap();
        assert_eq!(
            response.map(|r| r["head"]["status"].as_i64().unwrap()),
            status
        );
        assert_eq!(cache[ORIGIN].revision, revision);
    }
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), timeouts);
}

#[tokio::test]
async fn early_lease_wake_rearms_and_late_heartbeat_supersedes_its_duplicates() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let deadline = create_lease(&io, &mut cache).await;
    let wake = lease_timeout_req(deadline);
    let messages = io.published_messages.load(Ordering::SeqCst);
    let timeouts = io.published_timeouts.load(Ordering::SeqCst);

    assert!(lease_request_at(&io, &mut cache, &wake, deadline - 1)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        cache[ORIGIN].state.tasks[LEASE_TASK].timeout_at,
        Some(deadline)
    );
    assert_eq!(cache[ORIGIN].state.tasks[LEASE_TASK].state, "acquired");
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), timeouts + 1);
    assert_eq!(io.published_messages.load(Ordering::SeqCst), messages);

    let heartbeat_at = deadline + 100;
    let heartbeat = lease_request_at(&io, &mut cache, &original_heartbeat_req(), heartbeat_at)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(heartbeat["head"]["status"], 200);
    let revision = cache[ORIGIN].revision;
    let renewed_deadline = heartbeat_at + 30_000;
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), timeouts + 2);

    for now in [heartbeat_at + 100, heartbeat_at + 200] {
        assert!(lease_request_at(&io, &mut cache, &wake, now)
            .await
            .unwrap()
            .is_none());
        assert_eq!(cache[ORIGIN].revision, revision);
    }
    let state = &cache[ORIGIN].state;
    let task = &state.tasks[LEASE_TASK];
    assert_eq!(task.state, "acquired");
    assert_eq!(task.version, 1);
    assert_eq!(task.pid.as_deref(), Some("worker-1"));
    assert_eq!(task.timeout_at, Some(renewed_deadline));
    assert!(state.promises[LEASE_TASK].is_pending());
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), timeouts + 2);
    assert_eq!(io.published_messages.load(Ordering::SeqCst), messages);
}

#[tokio::test]
async fn late_fulfillment_wins_when_due_lease_revocation_cannot_commit() {
    let mut io = MemIo::default();
    let mut cache = Cache::new();
    let deadline = create_lease(&io, &mut cache).await;
    let old_revision = cache[ORIGIN].revision;
    let wake = lease_timeout_req(deadline);
    let messages = io.published_messages.load(Ordering::SeqCst);
    let timeouts = io.published_timeouts.load(Ordering::SeqCst);
    io.fail_save_on_call = Some(io.save_calls.load(Ordering::SeqCst) + 1);

    let error = lease_request_at(&io, &mut cache, &wake, deadline + 100)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ExecuteError::Save(StoreError::Kv(message)) if message == "injected save failure")
    );
    assert!(cache.is_empty());
    {
        let persisted = io.store.lock().unwrap();
        let (state, revision) = &persisted[ORIGIN];
        assert_eq!(*revision, old_revision);
        assert_eq!(state.tasks[LEASE_TASK].state, "acquired");
        assert!(state.promises[LEASE_TASK].is_pending());
    }
    assert_eq!(io.published_messages.load(Ordering::SeqCst), messages);
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), timeouts);

    let fulfilled = lease_request_at(
        &io,
        &mut cache,
        &lease_fulfill_req(1, "original-receipt"),
        deadline + 200,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fulfilled["head"]["status"], 200);
    assert_eq!(fulfilled["data"]["promise"]["state"], "resolved");
    assert_eq!(
        fulfilled["data"]["promise"]["value"]["data"],
        "original-receipt"
    );
    assert_eq!(cache[ORIGIN].state.tasks[LEASE_TASK].timeout_at, None);
    let revision = cache[ORIGIN].revision;
    let timeouts = io.published_timeouts.load(Ordering::SeqCst);

    assert!(lease_request_at(&io, &mut cache, &wake, deadline + 300)
        .await
        .unwrap()
        .is_none());
    assert_eq!(cache[ORIGIN].revision, revision);
    assert_eq!(cache[ORIGIN].state.tasks[LEASE_TASK].state, "fulfilled");
    assert_eq!(io.published_messages.load(Ordering::SeqCst), messages);
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), timeouts);
}

#[tokio::test]
async fn committed_lease_revocation_fences_old_worker_before_and_after_reacquisition() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let deadline = create_lease(&io, &mut cache).await;
    let wake = lease_timeout_req(deadline);
    let messages = io.published_messages.load(Ordering::SeqCst);
    let timeouts = io.published_timeouts.load(Ordering::SeqCst);

    assert!(lease_request_at(&io, &mut cache, &wake, deadline)
        .await
        .unwrap()
        .is_none());
    let state = &cache[ORIGIN].state;
    let pending = &state.tasks[LEASE_TASK];
    assert_eq!(pending.state, "pending");
    assert_eq!(pending.version, 1);
    assert_eq!(pending.pid, None);
    assert_eq!(pending.timeout_at, Some(deadline + opts().retry_ttl));
    assert!(state.promises[LEASE_TASK].is_pending());
    assert_eq!(io.published_messages.load(Ordering::SeqCst), messages + 1);
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), timeouts + 1);
    assert_old_lease_is_fenced(&io, &mut cache, &wake, deadline + 100).await;

    let acquired = lease_request_at(
        &io,
        &mut cache,
        &request(
            "task.acquire",
            serde_json::json!({ "id": LEASE_TASK, "version": 1, "pid": "worker-2", "ttl": 5_000 }),
        ),
        deadline + 200,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(acquired["head"]["status"], 200);
    assert_eq!(acquired["data"]["task"]["version"], 2);
    assert_eq!(acquired["data"]["task"]["pid"], "worker-2");
    assert_old_lease_is_fenced(&io, &mut cache, &wake, deadline + 300).await;
    assert_eq!(
        cache[ORIGIN].state.tasks[LEASE_TASK].timeout_at,
        Some(deadline + 5_200)
    );
    assert!(cache[ORIGIN].state.promises[LEASE_TASK].is_pending());
    assert_eq!(io.published_messages.load(Ordering::SeqCst), messages + 1);

    let fulfilled = lease_request_at(
        &io,
        &mut cache,
        &lease_fulfill_req(2, "replacement-receipt"),
        deadline + 400,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fulfilled["head"]["status"], 200);
    assert_eq!(
        fulfilled["data"]["promise"]["value"]["data"],
        "replacement-receipt"
    );
    assert_eq!(cache[ORIGIN].state.tasks[LEASE_TASK].state, "fulfilled");
}

#[tokio::test]
async fn operation_queued_behind_one_still_being_published_reaches_the_broker_after_it() {
    let mut io = MemIo::default();
    let subject = durable_nats::stream::schedule_timeout_subject(ORIGIN, "s1");
    let mut cache: Cache = HashMap::new();
    let created = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &schedule_create_req("s1"),
        opts(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status_of(&created), 200);
    io.gate_publish = true;

    let deleting = async {
        let mut cache: Cache = HashMap::new();
        execute_request_with_io(
            &io,
            None,
            &mut cache,
            ORIGIN,
            &schedule_delete_req("s1"),
            opts(),
        )
        .await
        .unwrap()
    };
    let recreating = async {
        io.in_publish.notified().await;
        let mut cache: Cache = HashMap::new();
        let resp = execute_request_with_io(
            &io,
            None,
            &mut cache,
            ORIGIN,
            &schedule_create_req("s1"),
            opts(),
        )
        .await
        .unwrap();
        io.release_publish.notify_one();
        resp
    };
    let (deleted, recreated) = tokio::join!(deleting, recreating);
    assert_eq!(status_of(&deleted.unwrap()), 200);
    assert_eq!(status_of(&recreated.unwrap()), 200);

    assert_eq!(
        *io.sent_timeouts.lock().unwrap(),
        vec![
            format!("publish {subject}"),
            format!("purge {subject}"),
            format!("publish {subject}"),
        ],
        "the recreated schedule must not be purged by the delete still in flight"
    );
    let store = io.store.lock().unwrap();
    assert!(store.get(ORIGIN).unwrap().0.timeouts.is_empty());
}

#[tokio::test]
async fn task_create_answers_success_when_only_its_outbox_publish_fails() {
    let io = MemIo {
        publish_failures: AtomicUsize::new(1),
        ..MemIo::default()
    };
    let recovery = OutboxRecovery::new();
    let mut cache: Cache = HashMap::new();

    let resp = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &task_create_req("t1"),
        ExecuteOptions {
            recovery: &recovery,
            ..opts()
        },
    )
    .await
    .unwrap()
    .expect("task.create must produce a response");

    assert_eq!(
        status_of(&resp),
        200,
        "the task was created and acquired, so the worker must be told so"
    );
    assert!(recovery.is_scheduled(ORIGIN));
}

fn virtual_clock() -> ServerClock {
    let base = real_now();
    let started = tokio::time::Instant::now();
    ServerClock::with_local_source(move || base + started.elapsed().as_millis() as i64)
}

async fn until_outbox_sent(io: &MemIo, expected: usize) {
    loop {
        let drained = io
            .store
            .lock()
            .unwrap()
            .get(ORIGIN)
            .is_some_and(|(state, _)| state.timeouts.is_empty());
        if drained && io.published_timeouts.load(Ordering::SeqCst) == expected {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn recovery_resends_an_outbox_whose_publish_failed_without_new_requests() {
    let io = MemIo {
        publish_failures: AtomicUsize::new(2),
        ..MemIo::default()
    };
    let recovery = OutboxRecovery::new();
    let clock = virtual_clock();
    let mut cache: Cache = HashMap::new();
    execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &promise_create_req("p1"),
        ExecuteOptions {
            recovery: &recovery,
            ..opts_on(&clock)
        },
    )
    .await
    .unwrap();
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);

    let (_running, ctx) = tokio::sync::watch::channel(true);
    let debug_mode = DebugMode::default();
    tokio::select! {
        _ = recovery.run(&io, &clock, &debug_mode, ctx) => panic!("recovery stopped"),
        _ = until_outbox_sent(&io, 1) => {}
        _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => panic!("outbox never resent"),
    }
}

#[tokio::test(start_paused = true)]
async fn recovery_waits_out_a_lease_it_could_not_release() {
    let io = MemIo::default();
    let clock = virtual_clock();
    seed_leased_timeout(&io, clock.now() + durable_nats::constants::OUTBOX_LEASE_MS);
    let recovery = OutboxRecovery::new();
    recovery.schedule(ORIGIN);

    let (_running, ctx) = tokio::sync::watch::channel(true);
    let debug_mode = DebugMode::default();
    tokio::select! {
        _ = recovery.run(&io, &clock, &debug_mode, ctx) => panic!("recovery stopped"),
        _ = until_outbox_sent(&io, 1) => {}
        _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => panic!("outbox never resent"),
    }
}

#[tokio::test]
async fn flush_reports_entries_another_request_is_publishing_as_held() {
    let io = MemIo::default();
    seed_leased_timeout(&io, i64::MAX);
    let mut cache: Cache = HashMap::new();
    assert_eq!(
        flush_outbox(&io, &mut cache, ORIGIN, &LOCAL_CLOCK).await,
        OutboxStatus::Held
    );
    assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn recovery_moves_to_another_transport_when_the_one_resending_stops() {
    let io = MemIo {
        publish_failures: AtomicUsize::new(1),
        ..MemIo::default()
    };
    let clock = virtual_clock();
    let recovery = OutboxRecovery::new();
    let debug_mode = DebugMode::default();
    let (stop_first, first_ctx) = tokio::sync::watch::channel(true);
    let (_second_running, second_ctx) = tokio::sync::watch::channel(true);

    let first = recovery.supervise(&io, &clock, &debug_mode, first_ctx, || true);
    let second = async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        recovery
            .supervise(&io, &clock, &debug_mode, second_ctx, || true)
            .await;
    };
    let scenario = async {
        seed_leased_timeout(&io, 0);
        recovery.schedule(ORIGIN);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(io.published_timeouts.load(Ordering::SeqCst), 0);
        stop_first.send(false).unwrap();
        until_outbox_sent(&io, 1).await;
    };
    tokio::select! {
        _ = second => panic!("the waiting transport gave recovery up"),
        _ = async { tokio::join!(first, scenario) } => {}
        _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => panic!("outbox never resent"),
    }
}

/// A transport's connection to the shared store, which publishes nothing once
/// it is down.
struct Link<'a> {
    io: &'a MemIo,
    up: &'a std::sync::atomic::AtomicBool,
}

impl Link<'_> {
    fn check(&self) -> anyhow::Result<()> {
        if self.up.load(Ordering::SeqCst) {
            Ok(())
        } else {
            anyhow::bail!("connection closed")
        }
    }
}

impl PipelineIo for Link<'_> {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        self.io.load(cache, origin).await
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        self.io.save(cache, origin, state, revision).await
    }

    async fn publish_messages(&self, msgs: &[OutgoingMessage]) -> anyhow::Result<()> {
        self.check()?;
        self.io.publish_messages(msgs).await
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.check()?;
        self.io.publish_timeouts(timeouts).await
    }
}

#[tokio::test(start_paused = true)]
async fn recovery_moves_off_a_transport_whose_connection_closed() {
    let io = MemIo::default();
    let clock = virtual_clock();
    let recovery = OutboxRecovery::new();
    let debug_mode = DebugMode::default();
    let first_connected = std::sync::atomic::AtomicBool::new(true);
    let (_first_running, first_ctx) = tokio::sync::watch::channel(true);
    let (_second_running, second_ctx) = tokio::sync::watch::channel(true);

    let first_link = Link {
        io: &io,
        up: &first_connected,
    };
    let first = recovery.supervise(&first_link, &clock, &debug_mode, first_ctx, || {
        first_connected.load(Ordering::SeqCst)
    });
    let second = async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        recovery
            .supervise(&io, &clock, &debug_mode, second_ctx, || true)
            .await;
    };
    let scenario = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        first_connected.store(false, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        seed_leased_timeout(&io, 0);
        recovery.schedule(ORIGIN);
        until_outbox_sent(&io, 1).await;
    };
    tokio::select! {
        _ = first => panic!("a transport that is still serving gave recovery up"),
        _ = second => panic!("the waiting transport gave recovery up"),
        _ = scenario => {}
        _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => panic!("outbox never resent"),
    }
}
