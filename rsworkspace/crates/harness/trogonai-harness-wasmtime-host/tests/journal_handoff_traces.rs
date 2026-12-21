//! Random walks of the worker claim protocol through the real stores, checked
//! against the TLA+ model in `tlaworkspace/harness-journal-handoff`.
//!
//! Each walk drives workers through claims, starts, claimed appends, reloads,
//! settlements, admissions, crashes and clock ticks, choosing only what the
//! model's worker could do next, and records every response as the model's
//! `op` record. Here the walks check that both backends answer alike and keep
//! every acknowledged append. With `TROGONAI_HARNESS_JOURNAL_TRACES` set to a
//! directory they are also written as JSON Lines, and `mise run tla:harness-traces`
//! has `everystate conform` confirm the model admits each one.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_executor::block_on;
use std::os::unix::fs::DirBuilderExt;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, Settlement, WorkerAdmissionId,
    WorkerAdmissionMetadata, WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerClaim, WorkerId,
    worker_admission_fingerprint,
};
use trogonai_harness_host::journal::{JournalCursor, JournalId, JournalSequence, JournalStoreError, LoadBounds};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_types::UnixMillis;

// The model's constants, which the written trace configs repeat.
const WORKERS: [&str; 3] = ["w1", "w2", "w3"];
const LEASE: i64 = 3;
const LIMIT: usize = 1;
const STEPS: usize = 60;
const MAX_TICKS: i64 = 8;
const MAX_APPENDS: usize = 6;
const WALKS: u64 = 64;
// The trace configs' MaxTime and MaxEvents: loose enough never to refuse a
// recorded walk.
const TRACE_BOUND: usize = 100;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// A temporary admitted directory, removed when the walk ends.
struct NativeDirectory(PathBuf);

impl NativeDirectory {
    fn new() -> Self {
        let root = std::fs::canonicalize(std::env::temp_dir()).expect("native temporary root");
        loop {
            let number = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("trogonai-handoff-trace-{}-{number}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private fixture directory: {error}"),
            }
        }
    }
}

impl Drop for NativeDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The store under test, and how the walk may fail its storage.
enum Backend {
    /// The directory is held only so it outlives the store.
    Durable(
        DurableJournalStore,
        #[allow(dead_code, reason = "removed on drop")] NativeDirectory,
    ),
    Memory(MemoryJournalStore),
    /// The memory store with acknowledgements lost before and after writes.
    Lossy(MemoryJournalStore),
}

impl Backend {
    fn store(&self) -> &dyn HandoffStore {
        match self {
            Self::Durable(store, _) => store,
            Self::Memory(store) | Self::Lossy(store) => store,
        }
    }

    fn lossy(&self) -> Option<&MemoryJournalStore> {
        match self {
            Self::Lossy(store) => Some(store),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Durable,
    Memory,
    Lossy,
}

impl Kind {
    fn open(self, clock: Arc<FixedClock>) -> Backend {
        match self {
            Self::Durable => {
                let directory = NativeDirectory::new();
                let store = DurableJournalStore::new(
                    PrivateStore::new(open_private_dir(&directory.0).expect("native handle")),
                    clock,
                    Arc::new(BlockingTimer),
                    CancelToken::new(),
                    DurableJournalLimits::default(),
                )
                .expect("bounded native configuration");
                Backend::Durable(store, directory)
            }
            Self::Memory => Backend::Memory(MemoryJournalStore::with_clock(clock)),
            Self::Lossy => Backend::Lossy(MemoryJournalStore::with_clock(clock)),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Durable => "durable",
            Self::Memory => "memory",
            Self::Lossy => "lossy",
        }
    }
}

/// A fixed-seed generator, so a walk is reproducible from its seed alone.
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % bound as u64).expect("bounded choice")
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pc {
    Idle,
    Claiming,
    Admitting,
    Holding,
    Running,
    Done,
}

/// The model's worker: what one invocation knows.
struct Worker {
    name: &'static str,
    pc: Pc,
    request: Option<(ClaimRequest, bool)>,
    claim: Option<WorkerClaim>,
    cursor: Option<u64>,
    pending: u64,
    next: u64,
    admission: Option<WorkerAdmissionReceipt>,
    acked: Vec<(u64, Vec<u8>)>,
    /// A settlement whose answer was lost: it may or may not be recorded.
    uncertain_settlement: bool,
    /// The outcome of the last settlement this worker sent.
    sent_settlement: Option<Settlement>,
}

impl Worker {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            pc: Pc::Idle,
            request: None,
            claim: None,
            cursor: None,
            pending: 0,
            next: 1,
            admission: None,
            acked: Vec::new(),
            uncertain_settlement: false,
            sent_settlement: None,
        }
    }

    fn event(&self, number: u64) -> Vec<u8> {
        format!("{}:{number}", self.name).into_bytes()
    }
}

/// One `op` record, spelled as the model spells it.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Op {
    action: &'static str,
    worker: Option<&'static str>,
    response: Option<String>,
    destination: Option<&'static str>,
}

impl Op {
    fn new(action: &'static str, worker: Option<&'static str>, response: Option<String>) -> Self {
        Self {
            action,
            worker,
            response,
            destination: None,
        }
    }

    /// One observation for `everystate conform`: the `op` variable after the
    /// step. Every value is a fixed identifier, so none needs escaping. The
    /// string "None" matches the model value of that name.
    fn json(&self) -> String {
        let value = |value: Option<&str>| format!("\"{}\"", value.unwrap_or("None"));
        let destination = self
            .destination
            .map_or_else(String::new, |destination| format!(",\"d\":\"{destination}\""));
        format!(
            "{{\"state\":{{\"op\":{{\"a\":\"{}\",\"w\":{},\"r\":{}{destination}}}}}}}",
            self.action,
            value(self.worker),
            value(self.response.as_deref())
        )
    }
}

fn handoff_name(error: &HandoffError) -> String {
    match error {
        HandoffError::Storage(error) => store_name(*error),
        other => format!("{other:?}"),
    }
}

fn store_name(error: JournalStoreError) -> String {
    format!("{error:?}")
}

fn answer(result: Result<(), HandoffError>) -> String {
    result.map_or_else(|error| handoff_name(&error), |()| "ok".to_owned())
}

/// What a completed walk leaves behind.
struct Walk {
    ops: Vec<Op>,
    ticks: i64,
}

#[allow(clippy::too_many_lines, reason = "one arm per model action reads best together")]
fn walk(kind: Kind, seed: u64) -> Walk {
    let clock = Arc::new(FixedClock::new());
    let backend = kind.open(clock.clone());
    let store = backend.store();
    let id = JournalId::new("trace").expect("journal identity");
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut workers: Vec<Worker> = WORKERS.iter().map(|name| Worker::new(name)).collect();
    let mut ops = Vec::new();
    let mut now = 0_i64;
    let mut appends = 0_usize;

    for _ in 0..STEPS {
        // Candidate moves, by the model's enabling conditions.
        let mut moves: Vec<(usize, usize)> = Vec::new();
        // Ticks are rare in most walks so that claims live long enough to be
        // used, and frequent in every third so that claims expire while held.
        let tick_percent = if seed.is_multiple_of(3) { 70 } else { 30 };
        if now < MAX_TICKS && rng.chance(tick_percent) {
            moves.push((usize::MAX, 0));
        }
        for (index, worker) in workers.iter().enumerate() {
            match worker.pc {
                Pc::Idle if worker.request.is_none() => moves.push((index, 1)),
                Pc::Claiming => moves.push((index, 2)),
                // An admission races its source's writes; give it a fair chance.
                Pc::Admitting => moves.extend([(index, 3), (index, 3), (index, 3)]),
                Pc::Holding | Pc::Running => {
                    moves.extend([(index, 4), (index, 5), (index, 6)]);
                    if worker.cursor.is_some() && appends < MAX_APPENDS {
                        moves.extend([(index, 7), (index, 7), (index, 7)]);
                    }
                    if worker.pending != 0 {
                        moves.extend([(index, 8), (index, 8)]);
                    }
                    if worker.cursor.is_some() {
                        moves.extend([(index, 9), (index, 9)]);
                    }
                    // A worker unsure of its settlement mostly reads it back.
                    moves.push((index, 11));
                    if worker.uncertain_settlement {
                        moves.extend([(index, 11), (index, 11), (index, 11)]);
                    }
                }
                _ => {}
            }
            if worker.pc != Pc::Done && rng.chance(10) {
                moves.push((index, 10));
            }
        }
        if moves.is_empty() {
            break;
        }
        let (index, action) = moves[rng.below(moves.len())];
        if index == usize::MAX {
            now += 1;
            clock.advance(Duration::from_millis(1));
            ops.push(Op::new("tick", None, None));
            continue;
        }
        let name = workers[index].name;
        let lose = |rng: &mut Rng| backend.lossy().filter(|_| rng.chance(20));
        let op = match action {
            1 => {
                let load = block_on(store.load(&id, LoadBounds::default())).expect("journal read");
                let epoch = load.cursor.epoch;
                let terminal = rng.chance(20);
                let request = ClaimRequest {
                    journal_id: id.clone(),
                    worker: WorkerId::new(name).expect("worker identity"),
                    predecessor: (epoch.get() > 1).then_some(epoch),
                    deadline: UnixMillis::new(now + LEASE),
                    recovery_limit: RecoveryLimit::new(LIMIT).expect("recovery bound"),
                };
                let worker = &mut workers[index];
                worker.request = Some((request, terminal));
                worker.pc = Pc::Claiming;
                Op::new(
                    "request",
                    Some(name),
                    Some(if terminal { "terminal" } else { "execution" }.to_owned()),
                )
            }
            2 => {
                if let Some(memory) = lose(&mut rng) {
                    if rng.chance(50) {
                        memory.fail_next_claim();
                    } else {
                        memory.fail_next_claim_after_write();
                    }
                }
                let (request, terminal) = workers[index].request.clone().expect("request");
                let result = block_on(if terminal {
                    store.claim_terminal(request)
                } else {
                    store.claim(request)
                });
                let worker = &mut workers[index];
                let response = match result {
                    Ok(claim) => {
                        worker.claim = Some(claim);
                        worker.pc = Pc::Holding;
                        "ok".to_owned()
                    }
                    Err(HandoffError::Storage(JournalStoreError::Unavailable)) => "Unavailable".to_owned(),
                    Err(error) => {
                        worker.pc = Pc::Done;
                        handoff_name(&error)
                    }
                };
                Op::new("claim", Some(name), Some(response))
            }
            3 => {
                if let Some(memory) = lose(&mut rng) {
                    if rng.chance(50) {
                        memory.fail_next_claim();
                    } else {
                        memory.fail_next_claim_after_write();
                    }
                }
                let receipt = workers[index].admission.clone().expect("admission");
                let result = block_on(store.admit_worker_admission(&receipt));
                let worker = &mut workers[index];
                let response = match result {
                    Ok(claim) => {
                        worker.claim = Some(claim);
                        worker.pc = Pc::Holding;
                        "ok".to_owned()
                    }
                    Err(HandoffError::Storage(JournalStoreError::Unavailable)) => "Unavailable".to_owned(),
                    Err(error) => {
                        worker.pc = Pc::Done;
                        handoff_name(&error)
                    }
                };
                Op::new("admit", Some(name), Some(response))
            }
            4 => {
                if let Some(memory) = lose(&mut rng) {
                    if rng.chance(50) {
                        memory.fail_next_start();
                    } else {
                        memory.fail_next_start_after_write();
                    }
                }
                let claim = workers[index].claim.clone().expect("claim");
                let result = block_on(store.start(&claim));
                if result.is_ok() {
                    workers[index].pc = Pc::Running;
                }
                Op::new("start", Some(name), Some(answer(result)))
            }
            5 => {
                let claim = workers[index].claim.clone().expect("claim");
                let result = block_on(store.load_claimed(&claim, ClaimAccess::Journal, LoadBounds::default()));
                let worker = &mut workers[index];
                let response = match result {
                    Ok(load) => {
                        worker.cursor = Some(load.cursor.sequence.get());
                        if worker.pending != 0 {
                            let bytes = worker.event(worker.pending);
                            let found: Vec<u64> = (1_u64..)
                                .zip(&load.events)
                                .filter(|(_, event)| **event == bytes)
                                .map(|(position, _)| position)
                                .collect();
                            if !found.is_empty() {
                                worker.next = worker.pending + 1;
                                for position in found {
                                    worker.acked.push((position, bytes.clone()));
                                }
                            }
                            worker.pending = 0;
                        }
                        "ok".to_owned()
                    }
                    Err(error) => {
                        worker.pc = Pc::Done;
                        handoff_name(&error)
                    }
                };
                Op::new("load", Some(name), Some(response))
            }
            6 => {
                let claim = workers[index].claim.clone().expect("claim");
                let outcomes = [
                    Settlement::Completed,
                    Settlement::Failed,
                    Settlement::Cutoff,
                    Settlement::EngineStopped,
                ];
                // After a lost answer, mostly send a different outcome: the
                // store must refuse it if the first one was recorded.
                let mut outcome = outcomes[rng.below(4)];
                if let Some(sent) = workers[index].sent_settlement
                    && rng.chance(80)
                {
                    while outcome == sent {
                        outcome = outcomes[rng.below(4)];
                    }
                }
                workers[index].sent_settlement = Some(outcome);
                if let Some(memory) = lose(&mut rng) {
                    memory.fail_next_settlement_after_write();
                }
                let result = block_on(store.settle(&claim, outcome));
                if matches!(result, Err(HandoffError::Storage(JournalStoreError::Unavailable))) {
                    workers[index].uncertain_settlement = true;
                } else {
                    workers[index].pc = Pc::Done;
                }
                let mut op = Op::new("settle", Some(name), Some(answer(result)));
                op.action = match outcome {
                    Settlement::Completed => "settle-completed",
                    Settlement::Failed => "settle-failed",
                    Settlement::Cutoff => "settle-cutoff",
                    Settlement::EngineStopped => "settle-engine-stopped",
                };
                op
            }
            7 => {
                appends += 1;
                if let Some(memory) = lose(&mut rng) {
                    if rng.chance(50) {
                        memory.fail_next_append();
                    } else {
                        memory.fail_next_append_after_write();
                    }
                }
                let worker = &mut workers[index];
                let claim = worker.claim.clone().expect("claim");
                let number = if worker.pending == 0 {
                    worker.next
                } else {
                    worker.pending
                };
                let sequence = worker.cursor.expect("cursor");
                let expected = JournalCursor {
                    epoch: claim.epoch(),
                    sequence: JournalSequence::new(sequence),
                };
                let bytes = worker.event(number);
                let response = match block_on(store.append_claimed(&claim, expected, &bytes)) {
                    Ok(receipt) => {
                        assert_eq!(receipt.sequence.get(), sequence + 1, "receipt position");
                        worker.cursor = Some(sequence + 1);
                        worker.pending = 0;
                        worker.next = number + 1;
                        worker.acked.push((sequence + 1, bytes));
                        "ok".to_owned()
                    }
                    Err(JournalStoreError::Unavailable) => {
                        worker.pending = number;
                        "Unavailable".to_owned()
                    }
                    Err(error) => {
                        worker.pc = Pc::Done;
                        store_name(error)
                    }
                };
                Op::new("append", Some(name), Some(response))
            }
            8 => {
                let worker = &mut workers[index];
                worker.next = worker.pending + 1;
                worker.pending = 0;
                Op::new("rewrite", Some(name), None)
            }
            9 => {
                let candidates: Vec<usize> = (0..workers.len())
                    .filter(|&other| {
                        other != index
                            && workers[other].pc == Pc::Idle
                            && workers[other].request.is_none()
                            && workers[other].admission.is_none()
                    })
                    .collect();
                if candidates.is_empty() {
                    continue;
                }
                let destination = candidates[rng.below(candidates.len())];
                let source = &workers[index];
                let claim = source.claim.clone().expect("claim");
                let load = block_on(store.load(&id, LoadBounds::default())).expect("journal read");
                let request = WorkerAdmissionRequest {
                    id: WorkerAdmissionId::new(format!("{}-{}", source.name, workers[destination].name))
                        .expect("admission identity"),
                    source: claim.clone(),
                    expected: JournalCursor {
                        epoch: claim.epoch(),
                        sequence: JournalSequence::new(source.cursor.expect("cursor")),
                    },
                    prefix_fingerprint: worker_admission_fingerprint(&load),
                    destination: ClaimRequest {
                        journal_id: id.clone(),
                        worker: WorkerId::new(workers[destination].name).expect("worker identity"),
                        predecessor: Some(claim.epoch()),
                        deadline: UnixMillis::new(now + LEASE),
                        recovery_limit: RecoveryLimit::new(LIMIT).expect("recovery bound"),
                    },
                    metadata: WorkerAdmissionMetadata::new(b"trace".to_vec()).expect("admission metadata"),
                };
                let destination_request = request.destination.clone();
                let result = block_on(store.prepare_worker_admission(request));
                let response = match result {
                    Ok(receipt) => {
                        let target = &mut workers[destination];
                        target.admission = Some(receipt);
                        target.request = Some((destination_request, false));
                        target.pc = Pc::Admitting;
                        "ok".to_owned()
                    }
                    Err(error) => handoff_name(&error),
                };
                let mut op = Op::new("prepare", Some(name), Some(response));
                op.destination = Some(workers[destination].name);
                op
            }
            11 => {
                let claim = workers[index].claim.clone().expect("claim");
                let response = match block_on(store.settlement(&claim)) {
                    Ok(Some(outcome)) => format!("{outcome:?}"),
                    Ok(None) => "None".to_owned(),
                    Err(error) => handoff_name(&error),
                };
                workers[index].uncertain_settlement = false;
                Op::new("settlement", Some(name), Some(response))
            }
            _ => {
                workers[index].pc = Pc::Done;
                Op::new("crash", Some(name), None)
            }
        };
        ops.push(op);
    }

    // Every append a worker saw acknowledged is still where it was acknowledged.
    let load = block_on(store.load(&id, LoadBounds::default())).expect("journal read");
    for worker in &workers {
        for (position, bytes) in &worker.acked {
            let index = usize::try_from(*position - 1).expect("position");
            assert_eq!(
                load.events.get(index),
                Some(bytes),
                "{} walk {seed}: acknowledged {} lost at {position}",
                kind.name(),
                String::from_utf8_lossy(bytes)
            );
        }
    }
    if let Some(directory) = std::env::var_os("TROGONAI_HARNESS_JOURNAL_TRACES") {
        write_trace(Path::new(&directory), kind, Some(seed), &ops);
    }
    Walk { ops, ticks: now }
}

/// Writes one walk as JSON Lines for `everystate conform`, with the model
/// configuration for its kind of store beside it.
fn write_trace(directory: &Path, kind: Kind, seed: Option<u64>, ops: &[Op]) {
    std::fs::create_dir_all(directory).expect("trace directory");
    let scenario = seed.map_or_else(|| "checkpoint".to_owned(), |seed| format!("{seed:03}"));
    let initial = Op::new("init", None, None);
    let lines: Vec<String> = std::iter::once(&initial).chain(ops).map(Op::json).collect();
    std::fs::write(
        directory.join(format!("{}-{scenario}.jsonl", kind.name())),
        lines.join("\n") + "\n",
    )
    .expect("trace");
    write_config(directory, kind);

    // A control: the first durable walk with a successful append is written
    // again with that append answered Fenced. The checker must report that it
    // does not conform, which shows the validation compares every response.
    if seed.is_some()
        && matches!(kind, Kind::Durable)
        && let Some(step) = ops
            .iter()
            .position(|op| op.action == "append" && op.response.as_deref() == Some("ok"))
        && !directory.join("tampered.jsonl").exists()
    {
        let mut changed = lines;
        // The initial observation comes first, so step `step` is line `step + 1`.
        changed[step + 1] = changed[step + 1].replace("\"r\":\"ok\"", "\"r\":\"Fenced\"");
        std::fs::write(directory.join("tampered.jsonl"), changed.join("\n") + "\n").expect("tampered trace");
    }
}

/// The model configuration a walk of this kind of store is checked under. The
/// safety invariants apply too: a recorded run that reaches a state the model
/// forbids fails even when every response matched.
fn write_config(directory: &Path, kind: Kind) {
    let loss = if matches!(kind, Kind::Lossy) {
        "{\"before\", \"after\"}"
    } else {
        "{}"
    };
    let workers: Vec<String> = WORKERS.iter().map(|name| format!("\"{name}\"")).collect();
    let config = format!(
        "SPECIFICATION CheckpointSpec\n\
         CONSTANTS\n    Workers = {{{}}}\n    Lease = {LEASE}\n    MaxTime = {TRACE_BOUND}\n    \
         MaxEvents = {TRACE_BOUND}\n    Limit = {LIMIT}\n    MaxTerminal = {}\n    \
         AckLoss = {loss}\n    Admissions = TRUE\n    None = None\n\
         INVARIANTS\n    AckedAppendsDurable\n    WritesByCurrentClaim\n    EpochsOrdered\n    \
         ClaimChain\n    RecoveryBounded\n    StartedOnlyExecution\n    AdmissionBound\n",
        workers.join(", "),
        trogonai_harness_host::handoff::MAX_TERMINAL_REPAIRS,
    );
    std::fs::write(directory.join(format!("{}.cfg", kind.name())), config).expect("trace config");
}

#[test]
fn memory_and_durable_stores_answer_the_same_walks_alike() {
    for seed in 1..=WALKS {
        let durable = walk(Kind::Durable, seed);
        let memory = walk(Kind::Memory, seed);
        assert_eq!(durable.ticks, memory.ticks, "walk {seed} clock");
        for (step, (left, right)) in durable.ops.iter().zip(&memory.ops).enumerate() {
            assert_eq!(left, right, "walk {seed} step {step}: durable vs memory");
        }
        assert_eq!(durable.ops.len(), memory.ops.len(), "walk {seed} length");
    }
}

#[test]
fn acknowledged_appends_survive_walks_that_lose_acknowledgements() {
    for seed in 1..=WALKS {
        walk(Kind::Lossy, seed);
    }
}

#[test]
fn a_superseded_claim_cannot_replace_the_successors_snapshot_even_with_its_cursor() {
    for kind in [Kind::Memory, Kind::Durable] {
        let backend = kind.open(Arc::new(FixedClock::new()));
        let store = backend.store();
        let id = JournalId::new("checkpoint").expect("journal identity");
        let mut ops = Vec::new();
        let mut claim_and_load = |name, predecessor| {
            let request = ClaimRequest {
                journal_id: id.clone(),
                worker: WorkerId::new(name).expect("worker identity"),
                predecessor,
                deadline: UnixMillis::new(LEASE),
                recovery_limit: RecoveryLimit::new(LIMIT).expect("recovery bound"),
            };
            let claim = block_on(store.claim(request)).expect("claim");
            let load = block_on(store.load_claimed(&claim, ClaimAccess::Journal, LoadBounds::default()))
                .expect("claimed load");
            ops.extend([
                Op::new("request", Some(name), Some("execution".to_owned())),
                Op::new("claim", Some(name), Some("ok".to_owned())),
                Op::new("load", Some(name), Some("ok".to_owned())),
            ]);
            (claim, load.cursor)
        };
        let (first, old_cursor) = claim_and_load("w1", None);
        let (successor, cursor) = claim_and_load("w2", Some(first.epoch()));
        let current = block_on(store.append_claimed(&successor, cursor, b"event")).expect("append");
        ops.push(Op::new("append", Some("w2"), Some("ok".to_owned())));
        block_on(store.checkpoint_claimed(&successor, current, b"w2")).expect("checkpoint");
        ops.push(Op::new("checkpoint", Some("w2"), Some("ok".to_owned())));

        let read = || block_on(store.load(&id, LoadBounds::default())).expect("read journal");
        let fresh_cursor = read().cursor;
        for (action, expected) in [("checkpoint", old_cursor), ("checkpoint-current", fresh_cursor)] {
            let error =
                block_on(store.checkpoint_claimed(&first, expected, b"w1")).expect_err("former owner must be fenced");
            assert_eq!(error, JournalStoreError::Fenced);
            ops.push(Op::new(action, Some("w1"), Some(store_name(error))));
        }
        let restored = read();
        assert_eq!(restored.cursor, current);
        assert!(restored.events.is_empty());
        let snapshot = String::from_utf8(restored.snapshot.expect("successor snapshot")).expect("worker name");
        assert_eq!(snapshot, "w2");
        ops.push(Op::new("read-snapshot", None, Some(snapshot)));
        if let Some(directory) = std::env::var_os("TROGONAI_HARNESS_JOURNAL_TRACES") {
            write_trace(Path::new(&directory), kind, None, &ops);
        }
    }
}
