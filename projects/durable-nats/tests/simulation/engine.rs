//! In-memory transport for the production request pipeline.
//!
//! The simulator drives `execute_request_with_io`, the same entry point the
//! NATS and Connect transports use. Only storage, publishing, and the clock
//! are replaced by deterministic in-memory implementations. A second engine
//! wraps the real NATS storage and publishing edges so the same schedule can
//! be replayed against a broker as a model drift check.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{
    execute_request_with_io, flush_outbox, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest, TASK_RETRY_TTL};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use serde_json::Value;

pub const ORIGIN: &str = "simulation-origin";
pub const START_TIME_MS: i64 = 1_000_000;

#[derive(Clone)]
pub struct SimClock {
    now: Arc<AtomicI64>,
    server: ServerClock,
}

impl SimClock {
    pub fn new(now: i64) -> Self {
        let now = Arc::new(AtomicI64::new(now));
        let source = Arc::clone(&now);
        Self {
            now,
            server: ServerClock::with_local_source(move || source.load(Ordering::SeqCst)),
        }
    }

    pub fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    pub fn advance(&self, millis: i64) {
        self.now.fetch_add(millis, Ordering::SeqCst);
    }

    pub fn server(&self) -> &ServerClock {
        &self.server
    }
}

#[derive(Debug, Clone)]
pub enum Published {
    Message(OutgoingMessage),
    Timeout(OutgoingTimeout),
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub status: Option<i64>,
    pub body: Value,
}

impl Reply {
    fn empty() -> Self {
        Self {
            status: None,
            body: Value::Null,
        }
    }

    pub fn status(&self) -> i64 {
        self.status.unwrap_or(0)
    }
}

pub(crate) trait Engine {
    fn now(&self) -> i64;
    fn advance_clock(&mut self, millis: i64);
    fn state(&self) -> OriginState;
    fn call<'a>(
        &'a mut self,
        req: &'a RawRequest,
    ) -> impl Future<Output = Result<Reply, String>> + 'a;
    fn drain_published(&mut self) -> Vec<Published>;
    fn recover_outbox(&mut self) -> impl Future<Output = ()> + '_;
}

#[derive(Default)]
struct SimIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    published: Mutex<Vec<Published>>,
}

impl SimIo {
    fn drain(&self) -> Vec<Published> {
        self.published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }
}

impl PipelineIo for SimIo {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if cache.contains_key(origin) {
            return Ok(());
        }
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let current = store.get(origin).map(|(_, rev)| *rev).unwrap_or(0);
        if current != revision {
            return Err(StoreError::CasConflict);
        }
        let new_revision = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), new_revision));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: new_revision,
            },
        );
        Ok(new_revision)
    }

    async fn publish_messages(&self, msgs: &[OutgoingMessage]) -> anyhow::Result<()> {
        let mut published = self.published.lock().unwrap_or_else(|e| e.into_inner());
        published.extend(msgs.iter().cloned().map(Published::Message));
        Ok(())
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        let mut published = self.published.lock().unwrap_or_else(|e| e.into_inner());
        published.extend(timeouts.iter().cloned().map(Published::Timeout));
        Ok(())
    }
}

pub struct SimEngine {
    io: SimIo,
    cache: Cache,
    clock: SimClock,
    recovery: OutboxRecovery,
}

impl SimEngine {
    pub fn new() -> Self {
        Self::with_start(START_TIME_MS)
    }

    pub fn with_start(start: i64) -> Self {
        Self {
            io: SimIo::default(),
            cache: HashMap::new(),
            clock: SimClock::new(start),
            recovery: OutboxRecovery::new(),
        }
    }
}

impl Engine for SimEngine {
    fn now(&self) -> i64 {
        self.clock.now()
    }

    fn advance_clock(&mut self, millis: i64) {
        self.clock.advance(millis);
    }

    fn state(&self) -> OriginState {
        if let Some(entry) = self.cache.get(ORIGIN) {
            return entry.state.clone();
        }
        self.io
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(ORIGIN)
            .map(|(state, _)| state.clone())
            .unwrap_or_else(|| OriginState::new(ORIGIN))
    }

    async fn call(&mut self, req: &RawRequest) -> Result<Reply, String> {
        let response = execute_request_with_io(
            &self.io,
            None,
            &mut self.cache,
            ORIGIN,
            req,
            ExecuteOptions {
                now: self.clock.now(),
                headers: None,
                debug: false,
                publish_outbox: true,
                server_url: "",
                retry_ttl: TASK_RETRY_TTL,
                clock: self.clock.server(),
                recovery: &self.recovery,
            },
        )
        .await;
        match response {
            Ok(Some(bytes)) => decode_reply(&bytes),
            Ok(None) => Ok(Reply::empty()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn drain_published(&mut self) -> Vec<Published> {
        self.io.drain()
    }

    async fn recover_outbox(&mut self) {
        let mut cache = HashMap::new();
        if flush_outbox(&self.io, &mut cache, ORIGIN, self.clock.server()).await
            == OutboxStatus::Stalled
        {
            self.recovery.schedule(ORIGIN);
        }
    }
}

fn decode_reply(bytes: &[u8]) -> Result<Reply, String> {
    let body: Value =
        serde_json::from_slice(bytes).map_err(|error| format!("decode engine reply: {error}"))?;
    let status = body
        .get("head")
        .and_then(|head| head.get("status"))
        .and_then(Value::as_i64);
    Ok(Reply { status, body })
}

// ---- Real broker engine used by the ignored drift tests ----

pub struct NatsEngine<'a> {
    io: RecordingIo<'a>,
    cache: Cache,
    clock: SimClock,
    recovery: OutboxRecovery,
}

pub struct RecordingIo<'a> {
    inner: durable_nats::pipeline::NatsIo<'a>,
    published: Mutex<Vec<Published>>,
}

impl<'a> RecordingIo<'a> {
    fn drain(&self) -> Vec<Published> {
        self.published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }
}

impl PipelineIo for RecordingIo<'_> {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        self.inner.load(cache, origin).await
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        self.inner.save(cache, origin, state, revision).await
    }

    async fn publish_messages(&self, msgs: &[OutgoingMessage]) -> anyhow::Result<()> {
        self.published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(msgs.iter().cloned().map(Published::Message));
        self.inner.publish_messages(msgs).await
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(timeouts.iter().cloned().map(Published::Timeout));
        self.inner.publish_timeouts(timeouts).await
    }

    async fn reconcile_timers(
        &self,
        cache: &mut Cache,
        origin: &str,
        clock: &ServerClock,
    ) -> Result<bool, StoreError> {
        self.inner.reconcile_timers(cache, origin, clock).await
    }
}

impl<'a> NatsEngine<'a> {
    pub fn with_start(
        nc: &'a async_nats::Client,
        js: &'a async_nats::jetstream::Context,
        kv: &'a async_nats::jetstream::kv::Store,
        start: i64,
    ) -> Self {
        Self {
            io: RecordingIo {
                inner: durable_nats::pipeline::NatsIo { nc, js, kv },
                published: Mutex::new(Vec::new()),
            },
            cache: HashMap::new(),
            clock: SimClock::new(start),
            recovery: OutboxRecovery::new(),
        }
    }

    async fn ensure_loaded(&mut self) {
        if self.cache.contains_key(ORIGIN) {
            return;
        }
        let _ = durable_nats::store::load_state_bounded(
            self.io.inner.kv,
            &mut self.cache,
            ORIGIN,
            durable_nats::store::PayloadLimit::unbounded(),
        )
        .await;
    }
}

impl Engine for NatsEngine<'_> {
    fn now(&self) -> i64 {
        self.clock.now()
    }

    fn advance_clock(&mut self, millis: i64) {
        self.clock.advance(millis);
    }

    fn state(&self) -> OriginState {
        self.cache
            .get(ORIGIN)
            .map(|entry| entry.state.clone())
            .unwrap_or_else(|| OriginState::new(ORIGIN))
    }

    async fn call(&mut self, req: &RawRequest) -> Result<Reply, String> {
        let response = execute_request_with_io(
            &self.io,
            None,
            &mut self.cache,
            ORIGIN,
            req,
            ExecuteOptions {
                now: self.clock.now(),
                headers: None,
                debug: false,
                publish_outbox: true,
                server_url: "",
                retry_ttl: TASK_RETRY_TTL,
                clock: self.clock.server(),
                recovery: &self.recovery,
            },
        )
        .await;
        self.ensure_loaded().await;
        match response {
            Ok(Some(bytes)) => decode_reply(&bytes),
            Ok(None) => Ok(Reply::empty()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn drain_published(&mut self) -> Vec<Published> {
        self.io.drain()
    }

    async fn recover_outbox(&mut self) {
        let mut cache = HashMap::new();
        if flush_outbox(&self.io, &mut cache, ORIGIN, self.clock.server()).await
            == OutboxStatus::Stalled
        {
            self.recovery.schedule(ORIGIN);
        }
        self.ensure_loaded().await;
    }
}
