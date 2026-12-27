//! The single request-execution pipeline shared by both transports.
//!
//! Everything both entry points must agree on lives here: the CAS retry loop,
//! save semantics, outbox publish, outbox clear (and its failure policy), and
//! cache eviction. What legitimately differs per transport is captured by
//! `ExecuteOptions` and by how each caller maps `ExecuteError`:
//!
//! | difference        | NATS (server.rs)                  | Connect-RPC (connectrpc)      |
//! |-------------------|-----------------------------------|-------------------------------|
//! | now               | probe estimate per attempt        | probe estimate per attempt    |
//! | lease clock       | shared NATS server clock estimate | shared NATS server clock est. |
//! | headers           | broker message headers            | none                          |
//! | debug dispatch    | active debug session              | always false                  |
//! | publish_outbox    | false while debug mode is active  | false while debug mode active |
//! | server_url        | serving URL                       | empty                         |
//! | retry_ttl         | --retry-ttl CLI flag               | --retry-ttl CLI flag          |
//! | cache             | executor per worker               | executor per router           |
//! | error mapping     | NAK for redelivery                | RpcError to the caller        |
//!
//! Once a request's state is committed its response stands: an outbox that
//! fails to publish is left for [`OutboxRecovery`] to resend.
//!
//! The pipeline's storage and publish edges go through [`PipelineIo`] so
//! failure-path semantics can be pinned by tests with injected faults.

use std::collections::HashMap;

use crate::archive::{self, ArchiveContext, ArchiveEffect, ArchiveRef};
use crate::clock::ServerClock;
use crate::events::{self, OperationalEvent, RecoveryPassKind, Transport};
use crate::protocol::{OutboxLease, OutgoingMessage, OutgoingTimeout, RawRequest};
use crate::recovery::OutboxRecovery;
use crate::state_blob::NatsBlobKv;
use crate::store::{load_state_bounded, save_state_bounded, Cache, PayloadLimit, StoreError};

pub use crate::constants::MAX_CAS_RETRIES;

pub struct ExecuteOptions<'a> {
    /// Explicit workflow time for in-process execution only.
    pub now: i64,
    pub headers: Option<HashMap<String, String>>,
    pub debug: bool,
    pub publish_outbox: bool,
    pub server_url: &'a str,
    pub retry_ttl: i64,
    pub clock: &'a ServerClock,
    pub recovery: &'a OutboxRecovery,
}

#[derive(Debug)]
pub enum ExecuteError {
    Load(StoreError),
    Save(StoreError),
    StateTooLarge {
        size: usize,
        limit: usize,
    },
    CasExhausted,
    ClockUnavailable,
    /// A run archive the request needs is missing or corrupted.
    ArchiveUnavailable,
}

impl std::fmt::Display for ExecuteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecuteError::Load(e) => write!(f, "load state: {e}"),
            ExecuteError::Save(e) => write!(f, "save state: {e}"),
            ExecuteError::StateTooLarge { size, limit } => write!(
                f,
                "resulting state of {size} bytes exceeds the {limit} byte payload limit"
            ),
            ExecuteError::ClockUnavailable => write!(f, "workflow clock unavailable"),
            ExecuteError::CasExhausted => write!(f, "CAS retry limit exceeded"),
            ExecuteError::ArchiveUnavailable => {
                write!(f, "a run archive is missing or corrupted")
            }
        }
    }
}

/// Outbox entries that carry a lease.
pub(crate) trait Leased {
    fn lease(&self) -> &Option<OutboxLease>;
    fn lease_mut(&mut self) -> &mut Option<OutboxLease>;
    /// Entries sharing a sequence act on the same broker resource, so they
    /// must reach the broker in outbox order.
    fn sequence(&self) -> Option<&str>;
}

impl Leased for OutgoingMessage {
    fn lease(&self) -> &Option<OutboxLease> {
        &self.lease
    }

    fn lease_mut(&mut self) -> &mut Option<OutboxLease> {
        &mut self.lease
    }

    fn sequence(&self) -> Option<&str> {
        (!self.key.is_empty()).then_some(self.key.as_str())
    }
}

impl Leased for OutgoingTimeout {
    fn lease(&self) -> &Option<OutboxLease> {
        &self.lease
    }

    fn lease_mut(&mut self) -> &mut Option<OutboxLease> {
        &mut self.lease
    }

    fn sequence(&self) -> Option<&str> {
        Some(self.subject.as_str())
    }
}

/// Stamps `lease` on every entry nobody holds a live lease on and returns how
/// many it stamped. An entry queued behind one that another request is still
/// publishing waits, so operations on one broker resource never overtake each
/// other.
pub(crate) fn stamp<T: Leased>(entries: &mut [T], lease: &OutboxLease, now: i64) -> usize {
    let mut held: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut stamped = 0;
    for entry in entries {
        let waiting = entry.sequence().is_some_and(|s| held.contains(s));
        match entry.lease() {
            Some(holder) if holder.is_live(now) => {
                if holder.owner != lease.owner {
                    if let Some(sequence) = entry.sequence() {
                        held.insert(sequence.to_owned());
                    }
                }
            }
            _ if waiting => {}
            _ => {
                *entry.lease_mut() = Some(lease.clone());
                stamped += 1;
            }
        }
    }
    stamped
}

/// Whether a request could claim any outbox entry of `state` at `now`.
pub(crate) fn has_sendable(state: &crate::store::OriginState, now: i64) -> bool {
    // Actor message intents are durable work even though their recipient
    // enqueue happens inside the origin CAS rather than on the NATS outbox.
    // Include them in recovery scans so a process restart does not require a
    // fresh client request to deliver a committed message.
    if state
        .actor_messages
        .values()
        .any(|intent| !intent.delivered)
    {
        return true;
    }
    if crate::timer_migration::pending(state) {
        return true;
    }
    if crate::schedules::has_pending_catch_up(state) {
        return true;
    }
    let probe = OutboxLease {
        owner: rand::random(),
        until: now,
    };
    stamp(&mut state.messages.clone(), &probe, now)
        + stamp(&mut state.timeouts.clone(), &probe, now)
        > 0
}

pub(crate) fn leased_by<T: Leased + Clone>(entries: &[T], owner: u64) -> Vec<T> {
    entries
        .iter()
        .filter(|entry| entry.lease().as_ref().is_some_and(|l| l.owner == owner))
        .cloned()
        .collect()
}

fn release<T: Leased>(entries: &mut [T], owner: u64) -> bool {
    let mut released = false;
    for entry in entries {
        let slot = entry.lease_mut();
        if slot.as_ref().is_some_and(|l| l.owner == owner) {
            *slot = None;
            released = true;
        }
    }
    released
}

/// The pipeline's storage and publish edges.
pub trait PipelineIo {
    fn load(
        &self,
        cache: &mut Cache,
        origin: &str,
    ) -> impl std::future::Future<Output = Result<(), StoreError>> + Send;
    fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &crate::store::OriginState,
        revision: u64,
    ) -> impl std::future::Future<Output = Result<u64, StoreError>> + Send;
    fn publish_messages(
        &self,
        msgs: &[OutgoingMessage],
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send;
    fn publish_timeouts(
        &self,
        timeouts: &[OutgoingTimeout],
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send;

    /// Largest run archive object this edge can store. `None` refuses
    /// archiving, so a caller without object storage cannot lose records.
    fn archive_chunk_bytes(&self) -> Option<usize> {
        None
    }

    fn archive_payload_limit(&self) -> PayloadLimit {
        PayloadLimit::unbounded()
    }

    fn store_archive(
        &self,
        _reference: &ArchiveRef,
        _encoded: &[u8],
    ) -> impl std::future::Future<Output = Result<(), StoreError>> + Send {
        async { Err(StoreError::Kv("run archives are not supported".to_owned())) }
    }

    /// Returns `None` when the archive is missing or corrupted.
    fn load_archive(
        &self,
        _reference: &ArchiveRef,
    ) -> impl std::future::Future<Output = Result<Option<Vec<u8>>, StoreError>> + Send {
        async { Err(StoreError::Kv("run archives are not supported".to_owned())) }
    }

    fn delete_archive(
        &self,
        _reference: &ArchiveRef,
    ) -> impl std::future::Future<Output = Result<(), StoreError>> + Send {
        async { Err(StoreError::Kv("run archives are not supported".to_owned())) }
    }

    /// Rebuilds only timer registrations proven absent from the retained
    /// workflow stream. Test transports leave this disabled by default.
    fn reconcile_timers(
        &self,
        _cache: &mut Cache,
        _origin: &str,
        _clock: &ServerClock,
    ) -> impl std::future::Future<Output = Result<bool, StoreError>> + Send {
        async { Ok(false) }
    }
}

/// Production edges: JetStream KV storage and NATS/JetStream publishing.
pub struct NatsIo<'a> {
    pub nc: &'a async_nats::Client,
    pub js: &'a async_nats::jetstream::Context,
    pub kv: &'a async_nats::jetstream::kv::Store,
}

impl PipelineIo for NatsIo<'_> {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        load_state_bounded(
            self.kv,
            cache,
            origin,
            PayloadLimit::from_max_payload(self.nc.server_info().max_payload),
        )
        .await
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &crate::store::OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        let limit = PayloadLimit::from_max_payload(self.nc.server_info().max_payload);
        save_state_bounded(self.kv, cache, origin, state, revision, limit).await
    }

    async fn publish_messages(&self, msgs: &[OutgoingMessage]) -> anyhow::Result<()> {
        crate::server::publish_messages(self.nc, self.js, msgs).await
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        crate::server::publish_timeouts(self.js, timeouts).await
    }

    fn archive_chunk_bytes(&self) -> Option<usize> {
        Some(PayloadLimit::from_max_payload(self.nc.server_info().max_payload).bytes())
            .filter(|bytes| *bytes > 0)
    }

    fn archive_payload_limit(&self) -> PayloadLimit {
        PayloadLimit::from_max_payload(self.nc.server_info().max_payload)
    }

    async fn store_archive(
        &self,
        reference: &ArchiveRef,
        encoded: &[u8],
    ) -> Result<(), StoreError> {
        archive::store_objects_bounded(
            &NatsBlobKv { kv: self.kv },
            reference,
            encoded,
            self.archive_payload_limit(),
        )
        .await
    }

    async fn load_archive(&self, reference: &ArchiveRef) -> Result<Option<Vec<u8>>, StoreError> {
        archive::load_objects_bounded(
            &NatsBlobKv { kv: self.kv },
            reference,
            self.archive_payload_limit(),
        )
        .await
    }

    async fn delete_archive(&self, reference: &ArchiveRef) -> Result<(), StoreError> {
        archive::delete_objects_bounded(
            &NatsBlobKv { kv: self.kv },
            reference,
            self.archive_payload_limit(),
        )
        .await
    }

    async fn reconcile_timers(
        &self,
        cache: &mut Cache,
        origin: &str,
        clock: &ServerClock,
    ) -> Result<bool, StoreError> {
        crate::recovery::reconcile_missing_timers(self, cache, origin, clock).await
    }
}

/// Loads the origin state, dispatches the request under CAS, persists the
/// result, publishes the outbox, and clears it. Returns the serialized
/// response from the successful dispatch attempt (None for broker kinds that
/// produce no reply).
pub async fn execute_request(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
    req: &RawRequest,
    opts: ExecuteOptions<'_>,
) -> Result<Option<Vec<u8>>, ExecuteError> {
    let io = NatsIo { nc, js, kv };
    execute_request_with_io(&io, Some(js), cache, origin, req, opts).await
}

/// Same as [`execute_request`] with an optional execution limit for tasks
/// acquired through this request path.
#[allow(clippy::too_many_arguments)]
pub async fn execute_request_with_limit(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
    req: &RawRequest,
    opts: ExecuteOptions<'_>,
    task_execution_limit: Option<i64>,
) -> Result<Option<Vec<u8>>, ExecuteError> {
    let io = NatsIo { nc, js, kv };
    execute_request_with_io_and_limit_on_transport(
        &io,
        Some(js),
        cache,
        origin,
        req,
        opts,
        task_execution_limit,
        Transport::InProcess,
    )
    .await
}

/// Each server executor owns its speculative write cache. Requests check out
/// only their origin, so no lock is held over I/O. Concurrent requests for the
/// same origin can still run independently and compete through JetStream CAS.
#[derive(Default)]
pub(crate) struct RequestExecutor {
    idle: std::sync::Mutex<Cache>,
}

impl RequestExecutor {
    pub(crate) async fn execute(
        &self,
        io: NatsIo<'_>,
        origin: &str,
        req: &RawRequest,
        opts: ExecuteOptions<'_>,
        task_execution_limit: Option<i64>,
        transport: Transport,
    ) -> Result<Option<Vec<u8>>, ExecuteError> {
        durable_nats_tracing::operation(
            "execute request",
            self.execute_with_io(
                &io,
                Some(io.js),
                origin,
                req,
                opts,
                task_execution_limit,
                transport,
            ),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_with_io<IO: PipelineIo>(
        &self,
        io: &IO,
        js: Option<&async_nats::jetstream::Context>,
        origin: &str,
        req: &RawRequest,
        opts: ExecuteOptions<'_>,
        task_execution_limit: Option<i64>,
        transport: Transport,
    ) -> Result<Option<Vec<u8>>, ExecuteError> {
        let mut cache = Cache::new();
        if let Some((key, entry)) = self.idle.lock().unwrap().remove_entry(origin) {
            cache.insert(key, entry);
        }
        let reply = execute_request_with_io_and_limit_on_transport(
            io,
            js,
            &mut cache,
            origin,
            req,
            opts,
            task_execution_limit,
            transport,
        )
        .await?;
        if let Some((key, entry)) = cache.remove_entry(origin) {
            self.retain(key, entry);
        }
        Ok(reply)
    }

    fn retain(&self, key: String, entry: crate::store::CacheEntry) {
        // Bound idle state even for origins whose root never settles.
        const MAX_IDLE_ORIGINS: usize = 64;
        let mut idle = self.idle.lock().unwrap();
        if let Some(current) = idle.get(&key) {
            if current.revision >= entry.revision {
                return;
            }
        } else if idle.len() >= MAX_IDLE_ORIGINS {
            let victim = idle.keys().next().unwrap().clone();
            idle.remove(&victim);
        }
        idle.insert(key, entry);
    }
}

/// Transport-aware form of [`execute_request_with_limit`].
#[allow(clippy::too_many_arguments)]
pub async fn execute_request_with_limit_on_transport(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
    req: &RawRequest,
    opts: ExecuteOptions<'_>,
    task_execution_limit: Option<i64>,
    transport: Transport,
) -> Result<Option<Vec<u8>>, ExecuteError> {
    let io = NatsIo { nc, js, kv };
    execute_request_with_io_and_limit_on_transport(
        &io,
        Some(js),
        cache,
        origin,
        req,
        opts,
        task_execution_limit,
        transport,
    )
    .await
}

/// Same as [`execute_request`] with injectable IO edges. `js` is threaded to
/// `dispatch` only for signature compatibility; handlers do not use it.
pub async fn execute_request_with_io<IO: PipelineIo>(
    io: &IO,
    js: Option<&async_nats::jetstream::Context>,
    cache: &mut Cache,
    origin: &str,
    req: &RawRequest,
    opts: ExecuteOptions<'_>,
) -> Result<Option<Vec<u8>>, ExecuteError> {
    execute_request_with_io_and_limit(io, js, cache, origin, req, opts, None).await
}

/// Same as [`execute_request_with_io`] with an optional execution limit. The
/// limit is runtime configuration: it is applied to state in memory and is
/// never serialized.
#[allow(clippy::too_many_arguments)]
pub async fn execute_request_with_io_and_limit<IO: PipelineIo>(
    io: &IO,
    js: Option<&async_nats::jetstream::Context>,
    cache: &mut Cache,
    origin: &str,
    req: &RawRequest,
    opts: ExecuteOptions<'_>,
    task_execution_limit: Option<i64>,
) -> Result<Option<Vec<u8>>, ExecuteError> {
    execute_request_with_io_and_limit_on_transport(
        io,
        js,
        cache,
        origin,
        req,
        opts,
        task_execution_limit,
        Transport::InProcess,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_request_with_io_and_limit_on_transport<IO: PipelineIo>(
    io: &IO,
    js: Option<&async_nats::jetstream::Context>,
    cache: &mut Cache,
    origin: &str,
    req: &RawRequest,
    opts: ExecuteOptions<'_>,
    task_execution_limit: Option<i64>,
    transport: Transport,
) -> Result<Option<Vec<u8>>, ExecuteError> {
    // An unchanged read has no CAS to validate cached state. Start fresh
    // without bypassing dispatch: even a get can expire tasks or drain intents.
    if matches!(
        req.kind.as_str(),
        "promise.get"
            | "promise.search"
            | "task.get"
            | "task.search"
            | "schedule.get"
            | "schedule.search"
            | "object.get"
            | "cancel.get"
            | "compensation.get"
            // Archiving writes its object before the save can reject a stale
            // state, so it must not start from one.
            | archive::ARCHIVE_CREATE_KIND
            | archive::ARCHIVE_GET_KIND
            | archive::ARCHIVE_DELETE_KIND
    ) {
        cache.remove(origin);
    }
    let mut state_result = None;
    let mut final_revision: u64 = 0;
    let mut resp: Option<Vec<u8>> = None;
    let mut committed_events: Vec<OperationalEvent> = Vec::new();

    let lease_now = opts.clock.now();
    let lease = OutboxLease {
        owner: rand::random(),
        until: lease_now + crate::constants::OUTBOX_LEASE_MS,
    };
    let mut conflicts = 0;
    let mut attempts = 0;
    let mut archive_missing = false;
    let mut deleted_archive = None;
    let mut written_archive: Option<ArchiveRef> = None;
    let mut migration_batch = crate::timer_migration::BATCH_SIZE;
    let mut schedule_batch = crate::schedules::CATCH_UP_BATCH_SIZE;
    let mut pressure_bytes: usize = 0;
    let mut pressure_rounds = 0;
    let retention = crate::retention::policy();
    while attempts < MAX_CAS_RETRIES {
        attempts += 1;
        if conflicts > 0 {
            cas_backoff(conflicts).await;
        }
        let served_from_cache = cache.contains_key(origin);
        durable_nats_tracing::operation("load state", io.load(cache, origin))
            .await
            .map_err(ExecuteError::Load)?;
        let now = match transport {
            Transport::InProcess => opts.now,
            Transport::Nats | Transport::ConnectRpc => opts
                .clock
                .deadline_now()
                .ok_or(ExecuteError::ClockUnavailable)?,
        };
        let entry = match cache.get_mut(origin) {
            Some(e) => e,
            None => {
                return Err(ExecuteError::Load(StoreError::Kv(
                    "state missing from cache after load".to_owned(),
                )))
            }
        };
        entry.state.server_url = opts.server_url.to_owned();
        entry.state.retry_ttl = opts.retry_ttl;
        entry.state.task_execution_limit = task_execution_limit;
        let revision = entry.revision;
        entry.state.revision = revision;
        // Loaded archives belong to one attempt: a deletion committed since
        // then must be seen.
        entry.state.archives = ArchiveContext::new(io.archive_chunk_bytes());
        let before = serde_json::to_vec(&entry.state).ok();
        // Keep settled roots as idempotency tombstones while allowing deleted
        // archive metadata to expire automatically. This maintenance runs in
        // the same CAS transaction as the request and therefore yields to
        // concurrent live work without a separate destructive sweep.
        archive::expire_deleted_tombstones(
            &mut entry.state,
            now,
            archive::DEFAULT_TOMBSTONE_RETENTION_MS,
        );
        let needed =
            archive::lookups(&entry.state, req).map_err(|_| ExecuteError::ArchiveUnavailable)?;
        archive_missing = false;
        for lookup in needed {
            let encoded = io
                .load_archive(&lookup.reference)
                .await
                .map_err(ExecuteError::Load)?;
            let inserted = encoded.is_some_and(|encoded| {
                entry
                    .state
                    .archives
                    .insert(origin, lookup.run_id, &encoded)
                    .is_ok()
            });
            if !inserted && lookup.required {
                archive_missing = true;
                break;
            }
        }
        if archive_missing {
            // Usually a deletion that committed after this state was read.
            conflicts += 1;
            cache.remove(origin);
            continue;
        }
        crate::retention::maintain_receipts(&mut entry.state, now, &retention);
        let protected = (retention.window_ms > 0)
            .then(|| crate::retention::Protected::capture(&entry.state, req.data.get()));
        let migrating = crate::timer_migration::migrate_batch(&mut entry.state, migration_batch);

        events::begin_capture();
        let transport_guard = events::TransportGuard::new(transport);
        resp = crate::handler::dispatch_with_schedule_limit(
            &mut entry.state,
            req,
            opts.headers.clone(),
            js,
            now,
            opts.debug,
            schedule_batch,
        );
        // Actor checkpoints and completions persist outgoing intents in the
        // same origin mutation. Accept those intents into recipient inboxes
        // before the CAS save so a retry can recover exactly the same
        // messageId without publishing a duplicate.
        crate::invocations::dispatch_messages(&mut entry.state, now);
        drop(transport_guard);
        let attempt_events = events::end_capture();
        let archive_effect =
            std::mem::take(&mut cache.get_mut(origin).expect("loaded above").state.archives).effect;
        // Only the attempt that commits decides. An earlier one may have planned
        // a deletion that this one refuses.
        deleted_archive = None;
        let stored_archive = match archive_effect {
            Some(ArchiveEffect::Store(reference, encoded)) => Some((reference, encoded)),
            Some(ArchiveEffect::Delete(reference)) => {
                deleted_archive = Some(reference);
                None
            }
            None => None,
        };

        if opts.publish_outbox {
            let st = &mut cache.get_mut(origin).expect("loaded above").state;
            stamp(&mut st.messages, &lease, lease_now);
            stamp(&mut st.timeouts, &lease, lease_now);
        }

        // A request that changed nothing (a read) must not write, or it would
        // contend on the origin's single key and starve the writers. Without
        // the write's CAS check a cached state may be stale, so answer only
        // from freshly loaded state.
        if before.is_some() && before == serde_json::to_vec(&cache[origin].state).ok() {
            if served_from_cache {
                cache.remove(origin);
                continue;
            }
            final_revision = revision;
            state_result = Some(cache[origin].state.clone());
            committed_events.clear();
            break;
        }

        // The archive must exist before the commit that removes the records it
        // holds. A crash in between leaves both, and a retry finishes.
        if let Some((reference, encoded)) = stored_archive {
            let written = io.store_archive(&reference, &encoded).await;
            written_archive = Some(reference);
            if let Err(error) = written {
                cache.remove(origin);
                return Err(ExecuteError::Save(error));
            }
        }

        if let Some(protected) = protected {
            crate::retention::prune(
                &mut cache.get_mut(origin).expect("loaded above").state,
                now,
                &retention,
                &protected,
                (pressure_bytes > 0).then_some(crate::retention::Pressure {
                    free_bytes: pressure_bytes,
                }),
            );
        }
        let snapshot = cache[origin].state.clone();
        match durable_nats_tracing::operation(
            "save state",
            io.save(cache, origin, &snapshot, revision),
        )
        .await
        {
            Ok(new_rev) => {
                final_revision = new_rev;
                state_result = Some(cache[origin].state.clone());
                committed_events = attempt_events;
                break;
            }
            Err(StoreError::CasConflict) => {
                conflicts += 1;
                pressure_bytes = 0;
                cache.remove(origin);
                continue;
            }
            Err(StoreError::PayloadTooLarge { size, limit }) => {
                cache.remove(origin);
                if migrating && migration_batch > 1 {
                    migration_batch /= 2;
                    continue;
                }
                if req.kind == "schedule.timeout" && schedule_batch > 1 {
                    schedule_batch /= 2;
                    continue;
                }
                // Make room by evicting settled runs inside the retention
                // window before refusing the request.
                pressure_rounds += i32::from(pressure_bytes > 0);
                if pressure_rounds < 4 && retention.window_ms > 0 {
                    let short = size.saturating_sub(limit);
                    pressure_bytes = (short + short / 4 + 1024).max(pressure_bytes * 2);
                    continue;
                }
                return Err(ExecuteError::StateTooLarge { size, limit });
            }
            Err(e) => {
                // The cache entry holds dispatch mutations that were never
                // persisted; evict so a retry starts from stored state.
                cache.remove(origin);
                return Err(ExecuteError::Save(e));
            }
        }
    }

    let state = state_result.ok_or(if archive_missing {
        ExecuteError::ArchiveUnavailable
    } else {
        ExecuteError::CasExhausted
    })?;
    events::emit_all(committed_events);
    let pending_tasks = state
        .tasks
        .values()
        .filter(|task| task.state == "pending")
        .count();
    events::emit(OperationalEvent::QueueProgress {
        pending_tasks: u64::try_from(pending_tasks).unwrap_or(u64::MAX),
    });

    let pending_actor_messages = state
        .actor_messages
        .values()
        .any(|intent| !intent.delivered);

    if opts.publish_outbox {
        let delivery =
            publish_claimed(io, cache, origin, &state, final_revision, lease.owner).await;
        let drained = match delivery {
            Delivery::Stranded => false,
            Delivery::Cleared => {
                let sendable = cache
                    .get(origin)
                    .is_some_and(|entry| has_sendable(&entry.state, opts.clock.now()));
                !sendable
                    || flush_outbox(io, cache, origin, opts.clock).await != OutboxStatus::Stalled
            }
        };
        if !drained || pending_actor_messages {
            opts.recovery.schedule(origin);
        }
    }

    // Evict when the root promise settles to bound long-lived cache memory.
    if state
        .promises
        .get(origin)
        .map(|p| p.is_settled())
        .unwrap_or(false)
    {
        cache.remove(origin);
    }

    // The committed reference already says the archive is deleted, so readers
    // are refused before its objects go. A failure here is retried with the
    // request, which deletes again.
    //
    // The same applies when this request wrote an archive but lost the origin
    // to one that archived the run and then deleted it. The reference stays
    // deleted, so no later commit can need these objects.
    let revived = written_archive.filter(|written| {
        state
            .promises
            .values()
            .filter_map(archive::reference)
            .flatten()
            .any(|kept| {
                kept.state == archive::ArchiveState::Deleted && kept.digest == written.digest
            })
    });
    if let Some(reference) = deleted_archive.or(revived) {
        io.delete_archive(&reference)
            .await
            .map_err(ExecuteError::Save)?;
    }

    Ok(resp)
}

/// Where an origin's outbox stands after a flush.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxStatus {
    /// Nothing is left to send.
    Empty,
    /// What is left is being published by other requests, or queued behind
    /// entries they are publishing.
    Held,
    /// Entries could not be published or cleared and need another attempt.
    Stalled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Cleared,
    Stranded,
}

struct ClaimedOutbox {
    state: crate::store::OriginState,
    revision: u64,
    owner: u64,
}

enum Claim {
    Claimed(Box<ClaimedOutbox>),
    Idle(OutboxStatus, u64),
}

/// Claims and publishes every sendable outbox entry of `origin`, round after
/// round, until nothing more can be sent.
pub async fn flush_outbox<IO: PipelineIo>(
    io: &IO,
    cache: &mut Cache,
    origin: &str,
    clock: &ServerClock,
) -> OutboxStatus {
    let started = std::time::Instant::now();
    events::emit(OperationalEvent::RecoveryPassStarted {
        kind: RecoveryPassKind::Outbox,
    });
    let mut items_examined = 0;
    let mut items_repaired = 0;
    let status = flush_outbox_inner(
        io,
        cache,
        origin,
        clock,
        &mut items_examined,
        &mut items_repaired,
    )
    .await;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    events::emit(OperationalEvent::RecoveryPassFinished {
        kind: RecoveryPassKind::Outbox,
        items_examined,
        items_repaired,
        duration_ms,
    });
    status
}

async fn flush_outbox_inner<IO: PipelineIo>(
    io: &IO,
    cache: &mut Cache,
    origin: &str,
    clock: &ServerClock,
    items_examined: &mut u64,
    items_repaired: &mut u64,
) -> OutboxStatus {
    for _ in 0..crate::constants::MAX_OUTBOX_ROUNDS {
        let claimed = match claim_outbox(io, cache, origin, clock).await {
            Ok(Claim::Claimed(claimed)) => claimed,
            Ok(Claim::Idle(status, examined)) => {
                *items_examined = items_examined.saturating_add(examined);
                return status;
            }
            Err(e) => {
                tracing::warn!(err = %e, origin = %origin, "claim outbox failed");
                cache.remove(origin);
                return OutboxStatus::Stalled;
            }
        };
        *items_examined = items_examined
            .saturating_add(claimed.state.messages.len() as u64)
            .saturating_add(claimed.state.timeouts.len() as u64);
        let leased = leased_count(&claimed.state.messages, claimed.owner)
            .saturating_add(leased_count(&claimed.state.timeouts, claimed.owner));
        let delivery = publish_claimed(
            io,
            cache,
            origin,
            &claimed.state,
            claimed.revision,
            claimed.owner,
        )
        .await;
        if delivery == Delivery::Stranded {
            return OutboxStatus::Stalled;
        }
        *items_repaired = items_repaired.saturating_add(leased);
    }
    OutboxStatus::Stalled
}

fn leased_count<T: Leased>(entries: &[T], owner: u64) -> u64 {
    entries
        .iter()
        .filter(|entry| {
            entry
                .lease()
                .as_ref()
                .is_some_and(|lease| lease.owner == owner)
        })
        .count() as u64
}

async fn claim_outbox<IO: PipelineIo>(
    io: &IO,
    cache: &mut Cache,
    origin: &str,
    clock: &ServerClock,
) -> Result<Claim, StoreError> {
    let mut migration_batch = crate::timer_migration::BATCH_SIZE;
    let mut schedule_batch = crate::schedules::CATCH_UP_BATCH_SIZE;
    for attempt in 1..=MAX_CAS_RETRIES {
        cache.remove(origin);
        io.load(cache, origin).await?;
        let entry = cache
            .get(origin)
            .ok_or_else(|| StoreError::Kv("state missing from cache after load".to_owned()))?;
        let mut state = entry.state.clone();
        let revision = entry.revision;
        let migrating = crate::timer_migration::migrate_batch(&mut state, migration_batch);
        let (catching_up, catch_up_events) =
            crate::schedules::resume_catch_up(&mut state, schedule_batch)?;
        let now = clock.now();
        // A committed actor message may predate the current process. Accept it
        // into the recipient inbox during recovery even when no NATS outbox
        // entry was written for the original request.
        let actor_messages = crate::invocations::dispatch_messages(&mut state, now) > 0;
        let lease = OutboxLease {
            owner: rand::random(),
            until: now + crate::constants::OUTBOX_LEASE_MS,
        };
        if stamp(&mut state.messages, &lease, now) + stamp(&mut state.timeouts, &lease, now) == 0
            && !migrating
            && !catching_up
            && !actor_messages
        {
            let status = if state.messages.is_empty() && state.timeouts.is_empty() {
                OutboxStatus::Empty
            } else {
                OutboxStatus::Held
            };
            let examined =
                (state.messages.len() as u64).saturating_add(state.timeouts.len() as u64);
            return Ok(Claim::Idle(status, examined));
        }
        match io.save(cache, origin, &state, revision).await {
            Ok(revision) => {
                events::emit_all(catch_up_events);
                return Ok(Claim::Claimed(Box::new(ClaimedOutbox {
                    state,
                    revision,
                    owner: lease.owner,
                })));
            }
            Err(StoreError::CasConflict) => cas_backoff(attempt).await,
            Err(StoreError::PayloadTooLarge { .. }) if migrating && migration_batch > 1 => {
                migration_batch /= 2;
            }
            Err(StoreError::PayloadTooLarge { .. }) if catching_up && schedule_batch > 1 => {
                schedule_batch /= 2;
            }
            Err(e) => return Err(e),
        }
    }
    cache.remove(origin);
    Err(StoreError::CasConflict)
}

/// Publishes the entries `owner` leased in the committed `state` and clears
/// them from the stored outbox.
async fn publish_claimed<IO: PipelineIo>(
    io: &IO,
    cache: &mut Cache,
    origin: &str,
    state: &crate::store::OriginState,
    revision: u64,
    owner: u64,
) -> Delivery {
    let published_messages = leased_by(&state.messages, owner);
    let published_timeouts = leased_by(&state.timeouts, owner);
    if published_messages.is_empty() && published_timeouts.is_empty() {
        return Delivery::Cleared;
    }
    let published = async {
        io.publish_messages(&published_messages).await?;
        io.publish_timeouts(&published_timeouts).await
    }
    .await;
    if let Err(e) = published {
        tracing::warn!(err = %e, origin = %origin, "publish outbox failed; leaving it for recovery");
        release_lease(io, cache, origin, owner).await;
        return Delivery::Stranded;
    }
    let mut cleared = state.clone();
    remove_published(&mut cleared.messages, &published_messages);
    remove_published(&mut cleared.timeouts, &published_timeouts);
    let mut clear_result = io.save(cache, origin, &cleared, revision).await;
    for attempt in 1..=MAX_CAS_RETRIES {
        if !matches!(clear_result, Err(StoreError::CasConflict)) {
            break;
        }
        cache.remove(origin);
        cas_backoff(attempt).await;
        clear_result =
            clear_published(io, cache, origin, &published_messages, &published_timeouts).await;
    }
    if let Err(e) = clear_result {
        // The outbox was already published, so recovery resends it only once
        // the lease runs out, where Nats-Msg-Id dedup absorbs confirmed sends.
        tracing::warn!(err = %e, origin = %origin, "clear outbox failed; leaving it for recovery");
        cache.remove(origin);
        return Delivery::Stranded;
    }
    Delivery::Cleared
}

/// Gives back the leases of entries whose publish failed, so recovery can send
/// them instead of waiting for the lease to expire. Failing to release is
/// harmless: the lease expires on its own.
async fn release_lease<IO: PipelineIo>(io: &IO, cache: &mut Cache, origin: &str, owner: u64) {
    for attempt in 1..=MAX_CAS_RETRIES {
        cache.remove(origin);
        if io.load(cache, origin).await.is_err() {
            return;
        }
        let Some(entry) = cache.get(origin) else {
            return;
        };
        let revision = entry.revision;
        let mut state = entry.state.clone();
        let released_messages = release(&mut state.messages, owner);
        let released_timeouts = release(&mut state.timeouts, owner);
        if !released_messages && !released_timeouts {
            return;
        }
        match io.save(cache, origin, &state, revision).await {
            Err(StoreError::CasConflict) => cas_backoff(attempt).await,
            _ => {
                cache.remove(origin);
                return;
            }
        }
    }
    cache.remove(origin);
}

/// Jittered pause before a CAS retry, so requests contending for one origin
/// stop colliding in lockstep.
async fn cas_backoff(attempt: usize) {
    let ceiling_ms = 2u64 << attempt.min(5);
    let delay_ms = rand::Rng::gen_range(&mut rand::thread_rng(), 0..=ceiling_ms);
    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
}

/// Reloads the stored state and removes exactly the published outbox entries,
/// so entries added by concurrent requests stay queued for their own publish.
async fn clear_published<IO: PipelineIo>(
    io: &IO,
    cache: &mut Cache,
    origin: &str,
    published_messages: &[OutgoingMessage],
    published_timeouts: &[OutgoingTimeout],
) -> Result<u64, StoreError> {
    io.load(cache, origin).await?;
    let entry = cache
        .get(origin)
        .ok_or_else(|| StoreError::Kv("state missing from cache after load".to_owned()))?;
    let revision = entry.revision;
    let mut state = entry.state.clone();
    let removed_messages = remove_published(&mut state.messages, published_messages);
    let removed_timeouts = remove_published(&mut state.timeouts, published_timeouts);
    if !removed_messages && !removed_timeouts {
        return Ok(revision);
    }
    io.save(cache, origin, &state, revision).await
}

fn identity<T: Leased + serde::Serialize + Clone>(item: &T) -> Option<Vec<u8>> {
    let mut bare = item.clone();
    *bare.lease_mut() = None;
    serde_json::to_vec(&bare).ok()
}

pub(crate) fn remove_published<T: Leased + serde::Serialize + Clone>(
    current: &mut Vec<T>,
    published: &[T],
) -> bool {
    let mut pending: std::collections::HashMap<Vec<u8>, usize> = std::collections::HashMap::new();
    for item in published {
        if let Some(key) = identity(item) {
            *pending.entry(key).or_default() += 1;
        }
    }
    let before = current.len();
    current.retain(|item| {
        let Some(key) = identity(item) else {
            return true;
        };
        match pending.get_mut(&key) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        }
    });
    current.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timeout(op: &str, subject: &str, lease: Option<OutboxLease>) -> OutgoingTimeout {
        OutgoingTimeout {
            source: crate::protocol::TimeoutSource::Request,
            op: op.to_owned(),
            subject: subject.to_owned(),
            schedule_at: String::new(),
            target: String::new(),
            headers: None,
            message: None,
            lease,
        }
    }

    fn lease(owner: u64, until: i64) -> OutboxLease {
        OutboxLease { owner, until }
    }

    fn owners(entries: &[OutgoingTimeout]) -> Vec<Option<u64>> {
        entries
            .iter()
            .map(|t| t.lease.as_ref().map(|l| l.owner))
            .collect()
    }

    #[test]
    fn entry_waits_while_an_earlier_one_for_its_subject_is_being_published() {
        let mut entries = vec![
            timeout("purge", "s", Some(lease(7, 2_000))),
            timeout("publish", "s", None),
            timeout("publish", "other", None),
        ];

        let stamped = stamp(&mut entries, &lease(9, 6_000), 1_000);

        assert_eq!(stamped, 1);
        assert_eq!(owners(&entries), vec![Some(7), None, Some(9)]);
    }

    #[test]
    fn entries_behind_an_expired_lease_are_claimed_with_it_in_order() {
        let mut entries = vec![
            timeout("purge", "s", Some(lease(7, 500))),
            timeout("publish", "s", None),
        ];

        let stamped = stamp(&mut entries, &lease(9, 6_000), 1_000);

        assert_eq!(stamped, 2);
        assert_eq!(owners(&entries), vec![Some(9), Some(9)]);
    }

    #[test]
    fn sendable_ignores_entries_held_by_other_requests() {
        let mut state = crate::store::OriginState::new("origin");
        state.timeouts = vec![
            timeout("purge", "s", Some(lease(7, 2_000))),
            timeout("publish", "s", None),
        ];
        assert!(!has_sendable(&state, 1_000));
        assert!(has_sendable(&state, 2_000));
    }
}

#[cfg(test)]
mod deadline_tests;
