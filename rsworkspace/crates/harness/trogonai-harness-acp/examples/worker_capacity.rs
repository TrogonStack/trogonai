#![allow(clippy::expect_used)]
//! Offline worker lifetime measurements through the production embedding API.

#[path = "support/worker_capacity_host.rs"]
mod host;

use std::cell::Cell;
use std::error::Error;
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use std::time::Instant;

use futures_executor::block_on;
use serde::Serialize;
use trogonai_harness_acp::durable_event_replay::{DurableEventCursor, ReplayLimit};
use trogonai_harness_acp::worker_handoff::{WorkerInbox, WorkerSession};
use trogonai_harness_agent::portable_journal::JournalInputId;
use trogonai_harness_host::handoff::{ClaimRequest, RecoveryLimit, Settlement, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore};
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver};
use trogonai_harness_types::{SessionId, TurnId, UnixMillis};

#[derive(Serialize)]
struct LatencyRecord<'a> {
    record: &'static str,
    stage: &'a str,
    sample: usize,
    elapsed_ns: u64,
}

#[derive(Serialize)]
struct SnapshotRecord<'a> {
    record: &'static str,
    stage: &'a str,
    sessions: usize,
    journal_snapshot_tail_bytes: usize,
    journal_tail_events: usize,
    retained_inputs: usize,
    pending_inputs: usize,
    input_payload_bytes: usize,
    history_turns: usize,
    open_turns: usize,
    retained_workers: usize,
    successful_claims: usize,
    provider_requests: usize,
    live_provider_streams: usize,
    rss_bytes: Option<u64>,
}

#[derive(Serialize)]
struct ConfigurationRecord {
    record: &'static str,
    schema_version: u32,
    scope: &'static str,
    sessions: usize,
    turns: usize,
    input_bytes: usize,
    scripted_response_bytes: usize,
    clock: &'static str,
    rss_probe: &'static str,
    source_revision: Option<String>,
    source_content_sha256: Option<String>,
    debug_assertions: bool,
    target_os: &'static str,
    target_arch: &'static str,
    unsupported: [&'static str; 8],
}

/// Writes one record as a compact JSON line on standard output.
fn emit<T: Serialize>(record: &T) {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, record).expect("write measurement record");
    out.write_all(b"\n").expect("write measurement record");
}

struct Config {
    sessions: usize,
    turns: usize,
    input_bytes: usize,
}

impl Config {
    fn parse() -> Result<Self, Box<dyn Error>> {
        let mut config = Self {
            sessions: 16,
            turns: 2,
            input_bytes: 1_024,
        };
        let mut arguments = std::env::args().skip(1);
        while let Some(argument) = arguments.next() {
            let value = arguments.next().ok_or("argument needs a value")?.parse()?;
            match argument.as_str() {
                "--sessions" => config.sessions = value,
                "--turns" => config.turns = value,
                "--input-bytes" => config.input_bytes = value,
                _ => return Err("unknown argument".into()),
            }
        }
        if !(1..=128).contains(&config.sessions)
            || !(1..=32).contains(&config.turns)
            || !(1..=65_536).contains(&config.input_bytes)
            || config.sessions * config.turns * config.input_bytes > 64 * 1024 * 1024
        {
            return Err("workload exceeds the measurement safety bounds".into());
        }
        Ok(config)
    }
}

struct FirstOutput {
    started: Instant,
    first_ns: Cell<Option<u64>>,
}

impl FirstOutput {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            first_ns: Cell::new(None),
        }
    }
}

impl SessionObserver for FirstOutput {
    fn observe(&self, _: &SessionId, _: TurnId, event: SessionEvent) {
        if matches!(event, SessionEvent::TextChunk { .. }) && self.first_ns.get().is_none() {
            self.first_ns.set(Some(nanos(self.started)));
        }
    }
}

fn nanos(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn rss_bytes() -> Option<u64> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return None;
    }
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(1_024)
}

fn journal_id(index: usize) -> JournalId {
    JournalId::new(format!("capacity-{index}")).expect("bounded synthetic identity")
}

fn input_id(index: usize) -> JournalInputId {
    JournalInputId::new(format!("input-{index}")).expect("bounded synthetic identity")
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The example reads its optional source identity from the invoking environment."
    )
)]
fn source_identity(name: &str, lengths: &[usize]) -> Result<Option<String>, Box<dyn Error>> {
    match std::env::var(name) {
        Ok(value) if lengths.contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            Ok(Some(value))
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        _ => Err("source identity must be a hexadecimal digest".into()),
    }
}

fn latency(stage: &str, index: usize, elapsed_ns: u64) {
    emit(&LatencyRecord {
        record: "latency",
        stage,
        sample: index,
        elapsed_ns,
    });
}

async fn snapshot(
    stage: &str,
    store: &MemoryJournalStore,
    sessions: usize,
    retained_workers: usize,
    successful_claims: usize,
    model: &host::ScriptedModel,
) -> Result<(), Box<dyn Error>> {
    let mut journal_bytes = 0;
    let mut journal_events = 0;
    let mut retained_inputs = 0;
    let mut pending_inputs = 0;
    let mut input_payload_bytes = 0;
    let mut history_turns = 0;
    let mut open_turns = 0;
    for index in 0..sessions {
        let id = journal_id(index);
        let load = store.load(&id, LoadBounds::default()).await?;
        journal_events += load.events.len();
        journal_bytes += load.snapshot.as_ref().map_or(0, Vec::len) + load.events.iter().map(Vec::len).sum::<usize>();
        let inbox = WorkerInbox::new(Arc::new(store.clone()), id);
        let state = inbox.reconnect().await?;
        retained_inputs += state.inputs().len();
        pending_inputs += state.pending_inputs().count();
        input_payload_bytes += state.inputs().iter().map(|input| input.input.text.len()).sum::<usize>();
        history_turns += state.history().len();
        open_turns += usize::from(state.open_turn().is_some());
    }
    emit(&SnapshotRecord {
        record: "snapshot",
        stage,
        sessions,
        journal_snapshot_tail_bytes: journal_bytes,
        journal_tail_events: journal_events,
        retained_inputs,
        pending_inputs,
        input_payload_bytes,
        history_turns,
        open_turns,
        retained_workers,
        successful_claims,
        provider_requests: model.requests.load(Ordering::SeqCst),
        live_provider_streams: model.live_streams.load(Ordering::SeqCst),
        rss_bytes: rss_bytes(),
    });
    Ok(())
}

async fn measure(config: Config) -> Result<(), Box<dyn Error>> {
    let source_revision = source_identity("TROGONAI_AGENT_MEASURE_SOURCE_REVISION", &[40, 64])?;
    let source_content = source_identity("TROGONAI_AGENT_MEASURE_SOURCE_CONTENT_SHA256", &[64])?;
    emit(&ConfigurationRecord {
        record: "configuration",
        schema_version: 1,
        scope: "native-rust-memory-journal",
        sessions: config.sessions,
        turns: config.turns,
        input_bytes: config.input_bytes,
        scripted_response_bytes: "scripted response ".len() * 64,
        clock: "fixed-authority-clock-real-monotonic-measurements",
        rss_probe: "ps-rss-kib-to-bytes-on-macos-linux",
        source_revision,
        source_content_sha256: source_content,
        debug_assertions: cfg!(debug_assertions),
        target_os: std::env::consts::OS,
        target_arch: std::env::consts::ARCH,
        unsupported: [
            "disk-crash-durability",
            "guest-linear-memory",
            "component-instantiation",
            "subscription-owners",
            "mcp-owners",
            "tool-processes",
            "cloud-cost",
            "scheduler-fairness",
        ],
    });
    let clock = Arc::new(FixedClock::new());
    let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
    let model = Arc::new(host::ScriptedModel::default());
    snapshot("empty", &store, 0, 0, 0, &model).await?;
    let payload = "x".repeat(config.input_bytes);
    for index in 0..config.sessions {
        let inbox = WorkerInbox::new(store.clone(), journal_id(index));
        for turn in 0..config.turns {
            let started = Instant::now();
            inbox.enqueue(input_id(turn), &payload, &[]).await?;
            latency("enqueue", index * config.turns + turn, nanos(started));
        }
    }
    assert_eq!(model.requests.load(Ordering::SeqCst), 0);
    snapshot("queued", &store, config.sessions, 0, 0, &model).await?;
    for index in 0..config.sessions {
        let started = Instant::now();
        let inbox = WorkerInbox::new(store.clone(), journal_id(index));
        let state = inbox.reconnect().await?;
        assert_eq!(state.pending_inputs().count(), config.turns);
        latency("inbox-reopen", index, nanos(started));
    }
    let mut epochs: Vec<Option<JournalEpoch>> = vec![None; config.sessions];
    let mut claims = 0;
    for turn in 0..config.turns {
        for (index, epoch) in epochs.iter_mut().enumerate() {
            let started = Instant::now();
            let runtime = host::runtime(model.clone(), clock.clone(), index + 1).await?;
            latency("runtime-open", index * config.turns + turn, nanos(started));
            let session = runtime.id().clone();
            let started = Instant::now();
            let worker = WorkerSession::claim(
                runtime,
                store.clone(),
                ClaimRequest {
                    journal_id: journal_id(index),
                    worker: WorkerId::new(format!("worker-{turn}"))?,
                    predecessor: *epoch,
                    deadline: UnixMillis::new(60_000),
                    recovery_limit: RecoveryLimit::default(),
                },
            )
            .await?;
            *epoch = Some(worker.claim_receipt().epoch());
            claims += 1;
            latency("claim-restore", index * config.turns + turn, nanos(started));
            let observer = Rc::new(FirstOutput::new());
            worker.observe(observer.clone()).await;
            let started = Instant::now();
            assert_eq!(worker.run().await?.await?, Settlement::Completed);
            latency("run-settlement", index * config.turns + turn, nanos(started));
            latency(
                "first-output",
                index * config.turns + turn,
                observer
                    .first_ns
                    .get()
                    .ok_or("scripted provider produced no observed text")?,
            );
            drop(worker);
            let inbox = WorkerInbox::new(store.clone(), journal_id(index));
            let first = inbox.events_after(&session, None, ReplayLimit::default()).await?;
            let cursor = DurableEventCursor::from_json(&first.cursor.to_json())?;
            assert!(
                inbox
                    .events_after(&session, Some(&cursor), ReplayLimit::default())
                    .await?
                    .events
                    .is_empty()
            );
        }
    }
    assert_eq!(model.requests.load(Ordering::SeqCst), config.sessions * config.turns);
    assert_eq!(model.live_streams.load(Ordering::SeqCst), 0);
    snapshot("completed-workers-dropped", &store, config.sessions, 0, claims, &model).await?;
    model.hold.store(true, Ordering::SeqCst);
    let mut held = Vec::new();
    for (index, epoch) in epochs.iter().enumerate() {
        let inbox = WorkerInbox::new(store.clone(), journal_id(index));
        inbox.enqueue(input_id(config.turns), &payload, &[]).await?;
        let runtime = host::runtime(model.clone(), clock.clone(), index + 1).await?;
        let worker = WorkerSession::claim(
            runtime,
            store.clone(),
            ClaimRequest {
                journal_id: journal_id(index),
                worker: WorkerId::new("held-worker")?,
                predecessor: *epoch,
                deadline: UnixMillis::new(60_000),
                recovery_limit: RecoveryLimit::default(),
            },
        )
        .await?;
        claims += 1;
        let mut task = worker.run().await?;
        assert!(matches!(
            task.as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref())),
            Poll::Pending
        ));
        held.push((worker, task));
    }
    assert_eq!(model.live_streams.load(Ordering::SeqCst), config.sessions);
    snapshot(
        "held-provider-streams",
        &store,
        config.sessions,
        held.len(),
        claims,
        &model,
    )
    .await?;
    for (worker, task) in held {
        worker.engine_stop().await?;
        drop(task);
        drop(worker);
    }
    assert_eq!(model.live_streams.load(Ordering::SeqCst), 0);
    snapshot("stopped-workers-dropped", &store, config.sessions, 0, claims, &model).await?;
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    block_on(measure(Config::parse()?))
}
