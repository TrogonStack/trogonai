use std::cell::{Cell, RefCell};
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use async_trait::async_trait;
use serde_json::{Value, json};
use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerInbox, WorkerSession};
use trogonai_harness_acp::worker_scheduler::{SchedulerBounds, WorkerActivationSource, WorkerBinding, WorkerScheduler};
use trogonai_harness_agent::portable_journal::JournalInputId;
use trogonai_harness_host::handoff::{ClaimRequest, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore, OfflineTransport};
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::hash::ContentHash;

use crate::host;

pub(crate) type Scheduler = WorkerScheduler<OfflineTransport>;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ActivationFault {
    #[default]
    None,
    Admission,
    PanicBeforeClaim,
    PanicAfterClaim,
}

pub(crate) struct Source {
    pub(crate) model: Arc<host::ScriptedModel>,
    pub(crate) binding: WorkerBinding,
    pub(crate) activations: Cell<usize>,
    pub(crate) fault: Cell<ActivationFault>,
    pub(crate) last_claim: RefCell<Option<WorkerClaim>>,
    identity: usize,
    clock: Arc<FixedClock>,
    store: Arc<MemoryJournalStore>,
    predecessor: Cell<Option<JournalEpoch>>,
}

impl Source {
    pub(crate) async fn new(identity: usize, clock: Arc<FixedClock>, store: Arc<MemoryJournalStore>) -> Rc<Self> {
        let model = Arc::new(host::ScriptedModel::default());
        let established = host::runtime(model.clone(), clock.clone(), identity)
            .await
            .expect("actual host establishes its canonical session identity");
        let binding = WorkerBinding {
            session: established.id().clone(),
            journal: JournalId::new(format!("burst-{identity}")).unwrap(),
        };
        drop(established);
        Rc::new(Self {
            model,
            binding,
            activations: Cell::new(0),
            fault: Cell::new(ActivationFault::None),
            last_claim: RefCell::new(None),
            identity,
            clock,
            store,
            predecessor: Cell::new(None),
        })
    }

    pub(crate) fn inbox(&self) -> WorkerInbox {
        WorkerInbox::new(self.store.clone(), self.binding.journal.clone())
    }
}

#[async_trait(?Send)]
impl WorkerActivationSource<OfflineTransport> for Source {
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
        assert_eq!(binding, &self.binding);
        self.activations.set(self.activations.get() + 1);
        let fault = self.fault.replace(ActivationFault::None);
        match fault {
            ActivationFault::Admission => {
                return Err(WorkerError::Admission("scripted host admission refusal".into()));
            }
            ActivationFault::PanicBeforeClaim => panic!("scripted activation panic before claim"),
            _ => {}
        }
        let runtime = host::runtime(self.model.clone(), self.clock.clone(), self.identity)
            .await
            .map_err(WorkerError::Admission)?;
        assert_eq!(runtime.id(), &binding.session);
        let worker = WorkerSession::claim(
            runtime,
            self.store.clone(),
            ClaimRequest {
                journal_id: binding.journal.clone(),
                worker: WorkerId::new(format!("burst-activation-{}", self.activations.get()))?,
                predecessor: self.predecessor.get(),
                deadline: UnixMillis::new(60_000),
                recovery_limit: RecoveryLimit::default(),
            },
        )
        .await?;
        self.predecessor.set(Some(worker.claim_receipt().epoch()));
        self.last_claim.replace(Some(worker.claim_receipt().clone()));
        if matches!(fault, ActivationFault::PanicAfterClaim) {
            panic!("scripted activation panic after acknowledged claim");
        }
        Ok(worker)
    }
}

pub(crate) fn bounds(registered: usize, ready: usize, bytes: usize, active: usize) -> SchedulerBounds {
    SchedulerBounds {
        registered_scopes: NonZeroUsize::new(registered).unwrap(),
        ready_scopes: NonZeroUsize::new(ready).unwrap(),
        hint_bytes: NonZeroUsize::new(bytes).unwrap(),
        active_workers: NonZeroUsize::new(active).unwrap(),
    }
}

pub(crate) fn id(scope: usize, input: usize) -> JournalInputId {
    JournalInputId::new(format!("s{scope}-input-{input:03}")).unwrap()
}

pub(crate) fn nanos(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

pub(crate) fn emit(record: Value) {
    println!("{record}");
}

pub(crate) fn configuration(scenario: &str, limits: SchedulerBounds) {
    let sources: [(&str, &[u8]); 6] = [
        ("worker_scheduler", include_bytes!("../../src/worker_scheduler.rs")),
        ("worker_handoff", include_bytes!("../../src/worker_handoff.rs")),
        (
            "runtime_fixture",
            include_bytes!("../../examples/support/worker_capacity_host.rs"),
        ),
        (
            "portable_journal",
            include_bytes!("../../../trogonai-harness-agent/src/portable_journal.rs"),
        ),
        ("burst_support", include_bytes!("worker_scheduler_burst.rs")),
        ("burst_conformance", include_bytes!("../worker_scheduler_burst.rs")),
    ];
    let hashes: serde_json::Map<String, Value> = sources
        .into_iter()
        .map(|(name, bytes)| (name.into(), json!(ContentHash::of(bytes).to_string())))
        .collect();
    emit(json!({"record":"configuration","scenario":scenario,"schema_version":1,
        "source_sha256":hashes,"source_identity_scope":"compile-time-selected-source-map",
        "limits":{"registered_scopes":limits.registered_scopes.get(),"ready_scopes":limits.ready_scopes.get(),
            "hint_bytes":limits.hint_bytes.get(),"active_workers":limits.active_workers.get()},
        "rss_scope":"whole-test-process-including-allocator-retention",
        "target_os":std::env::consts::OS,
        "target_arch":std::env::consts::ARCH,"debug_assertions":cfg!(debug_assertions),
        "authority_clock":"fixed","queue_age_clock":"observed-real-monotonic",
        "provider":"scripted-real-runtime-no-tools","storage":"memory-journal",
        "performance_claims":false,
        "excludes":["disk-crash-durability","component-memory","production-model-latency","SLA","p95"]}));
}

pub(crate) fn bounded(scheduler: &Scheduler, limits: SchedulerBounds) {
    let stats = scheduler.stats();
    assert!(stats.registered_scopes <= limits.registered_scopes.get());
    assert!(stats.ready_scopes <= limits.ready_scopes.get());
    assert!(stats.hint_bytes <= limits.hint_bytes.get());
    assert!(stats.active_workers <= limits.active_workers.get());
}

pub(crate) fn live(sources: &[Rc<Source>]) -> usize {
    sources
        .iter()
        .map(|source| source.model.live_streams.load(Ordering::SeqCst))
        .sum()
}

pub(crate) async fn snapshot(
    scenario: &str,
    stage: &str,
    scheduler: &Scheduler,
    store: &MemoryJournalStore,
    sources: &[Rc<Source>],
) {
    let mut bytes = 0;
    let mut accepted = 0;
    let mut pending = 0;
    let mut open = 0;
    for source in sources {
        let load = store
            .load(&source.binding.journal, LoadBounds::default())
            .await
            .unwrap();
        bytes += load.snapshot.as_ref().map_or(0, Vec::len) + load.events.iter().map(Vec::len).sum::<usize>();
        let state = source.inbox().reconnect().await.unwrap();
        accepted += state.inputs().len();
        pending += state.pending_inputs().count();
        open += usize::from(state.open_turn().is_some());
    }
    let rss = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .and_then(|kib| kib.checked_mul(1024));
    let stats = scheduler.stats();
    emit(json!({"record":"resources","scenario":scenario,"stage":stage,
        "registered_scopes":stats.registered_scopes,"ready_scopes":stats.ready_scopes,
        "hint_bytes":stats.hint_bytes,"active_workers":stats.active_workers,
        "live_provider_streams":live(sources),"accepted_inputs":accepted,
        "pending_inputs":pending,"open_turns":open,"journal_snapshot_tail_bytes":bytes,
        "provider_requests":sources.iter().map(|source|source.model.requests.load(Ordering::SeqCst)).sum::<usize>(),
        "rss_bytes":rss}));
}
