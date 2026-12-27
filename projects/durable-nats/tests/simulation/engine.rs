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

use super::storage::{Fault, Io, Paused, Storage};
use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{
    execute_request_with_io, flush_outbox, ExecuteError, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest, TASK_RETRY_TTL};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, OriginState, StoreError};
use serde_json::Value;
use tokio::sync::mpsc;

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
    fn drain_trace(&self) -> Vec<String> {
        Vec::new()
    }
    fn recover_outbox(&mut self) -> impl Future<Output = ()> + '_;
}

pub struct SimEngine {
    pub db: Arc<Storage>,
    pub cache: Cache,
    pub clock: SimClock,
    pub recovery: OutboxRecovery,
    id: usize,
    calls: u64,
    pub limit: durable_nats::store::PayloadLimit,
}

impl SimEngine {
    pub fn new() -> Self {
        Self::with_start(START_TIME_MS)
    }

    pub fn with_start(start: i64) -> Self {
        Self::on(Arc::new(Storage::new(true)), 0, start)
    }

    pub fn on(db: Arc<Storage>, id: usize, start: i64) -> Self {
        Self {
            db,
            id,
            calls: 0,
            limit: durable_nats::store::PayloadLimit::unbounded(),
            cache: Cache::new(),
            clock: SimClock::new(start),
            recovery: OutboxRecovery::new(),
        }
    }

    pub fn context(&mut self, origin: &str, operation: &str) -> String {
        self.calls += 1;
        format!(
            "engine={} request={} time={} origin={origin} op={operation}",
            self.id,
            self.calls,
            self.clock.now()
        )
    }

    pub fn delivery(&self, event: &str) {
        self.db.log(format!(
            "engine={} request={} time={} {event}",
            self.id,
            self.calls,
            self.clock.now()
        ));
    }

    pub async fn execute(
        &mut self,
        req: &RawRequest,
        fault: Fault,
        pause: Option<mpsc::UnboundedSender<Paused>>,
    ) -> Result<Reply, ExecuteError> {
        let origin = &req.head.origin;
        let context = self.context(origin, &req.kind);
        let mut io = Io::new(&self.db, context, fault);
        io.limit = self.limit;
        io.pause = pause;
        io.log("start");
        self.db.observe("request", (&io.context, req));
        let response = execute_request_with_io(
            &io,
            None,
            &mut self.cache,
            origin,
            req,
            ExecuteOptions {
                now: self.clock.now(),
                headers: None,
                debug: false,
                publish_outbox: fault != Fault::HoldOutbox,
                server_url: "",
                retry_ttl: TASK_RETRY_TTL,
                clock: self.clock.server(),
                recovery: &self.recovery,
            },
        )
        .await
        .map(|bytes| bytes.map_or_else(Reply::empty, |v| decode_reply(&v).unwrap()));
        let result = match &response {
            Ok(r) => format!(
                "status={} promise={} version={}",
                r.status(),
                r.body["data"]["promise"]["state"],
                r.body["data"]["task"]["version"]
            ),
            Err(e) => match e {
                ExecuteError::Load(_) => "error=load",
                ExecuteError::Save(_) => "error=save",
                ExecuteError::CasExhausted => "error=cas_exhausted",
                ExecuteError::StateTooLarge { .. } => "error=size",
                ExecuteError::ClockUnavailable => "error=clock",
                ExecuteError::ArchiveUnavailable => "error=archive",
            }
            .to_owned(),
        };
        io.log(format!("finish {result}"));
        self.db.observe(
            "response",
            (&io.context, result, response.as_ref().ok().map(|r| &r.body)),
        );
        response
    }

    pub async fn recover(&mut self, origin: &str) -> OutboxStatus {
        let context = self.context(origin, "recovery");
        let io = Io::new(&self.db, context, Fault::Healthy);
        let result = flush_outbox(&io, &mut Cache::new(), origin, self.clock.server()).await;
        if result == OutboxStatus::Stalled {
            self.recovery.schedule(origin);
        }
        result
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
        self.db.state(ORIGIN)
    }

    async fn call(&mut self, req: &RawRequest) -> Result<Reply, String> {
        self.execute(req, Fault::Healthy, None)
            .await
            .map_err(|e| e.to_string())
    }

    fn drain_published(&mut self) -> Vec<Published> {
        self.db.drain()
    }

    fn drain_trace(&self) -> Vec<String> {
        std::mem::take(&mut *self.db.trace.lock().unwrap())
    }

    async fn recover_outbox(&mut self) {
        self.recover(ORIGIN).await;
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
