use std::future::poll_fn;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_types::GenerationId;

use crate::generation::lookup::LookupOutcome;
use crate::generation::provider::{LookupError, LookupRequest, NoGenerationUsage};
use crate::report::ProfileEvent;
use crate::session::checkpoint::CheckpointError;
use crate::session::ledger::{DeliveryOutcome, Ledger};
use crate::session::publication::PublishError;
use crate::session::usage::{GatewayOrigin, Snapshot};

use super::*;

fn credential() -> Credential {
    Credential::new("sk-test-secret").expect("a credential")
}

fn surroundings(provider: Arc<dyn GenerationUsageProvider>) -> ReconciliationSurroundings {
    ReconciliationSurroundings {
        provider,
        timer: Arc::new(FixedTimer::on(FixedClock::new())),
    }
}

fn runtime() -> SharedLedger {
    Rc::new(RefCell::new(Ledger::fresh(Arc::new(FixedClock::new()))))
}

fn runtime_waiting_on(tags: &[&str]) -> SharedLedger {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_millis(1_700_000_000_000));
    let runtime: SharedLedger = Rc::new(RefCell::new(Ledger::fresh(clock)));
    for tag in tags {
        let mut ledger = runtime.borrow_mut();
        let sequence = ledger.reserve_invocation().expect("room to reserve");
        ledger
            .finish_observed_invocation(
                sequence,
                Duration::from_millis(10),
                DeliveryOutcome::ObservedGeneration,
                &GenerationId::parse(&format!("gen_{tag:0>26}")).expect("a generation id"),
                &GatewayOrigin::new("https://ai-gateway.vercel.sh").expect("an origin"),
                None,
            )
            .expect("an invocation the ledger was waiting for");
    }
    runtime
}

struct Asked(Mutex<Vec<String>>);

#[async_trait]
impl GenerationUsageProvider for Asked {
    async fn lookup(&self, request: LookupRequest<'_>) -> Result<LookupOutcome, LookupError> {
        self.0
            .lock()
            .expect("no panicking test")
            .push(request.generation.as_str().to_owned());
        Ok(LookupOutcome::Reject)
    }
}

struct Publishing(Mutex<usize>);

#[async_trait]
impl ProfilePublisher for Publishing {
    async fn publish(&self, _event: &ProfileEvent) -> Result<(), PublishError> {
        *self.0.lock().expect("no panicking test") += 1;
        Ok(())
    }
}

struct Checkpoints;

#[async_trait(?Send)]
impl CheckpointWriter for Checkpoints {
    async fn persist(&self, _snapshot: &Snapshot) -> Result<(), CheckpointError> {
        Ok(())
    }
}

fn drive(workers: &SessionUsageWorkers) {
    block_on(poll_fn(|cx| workers.poll_worker(cx)));
}

#[test]
fn nothing_pending_starts_no_worker() {
    let workers = SessionUsageWorkers::new();

    workers.start_reconciliation(runtime(), &credential(), surroundings(Arc::new(NoGenerationUsage)));

    assert!(!workers.is_reconciling());
}

#[test]
fn a_pending_generation_starts_a_worker_that_asks_about_it() {
    let workers = SessionUsageWorkers::new();
    let asked = Arc::new(Asked(Mutex::new(Vec::new())));

    workers.start_reconciliation(runtime_waiting_on(&["1"]), &credential(), surroundings(asked.clone()));
    assert!(workers.is_reconciling());
    drive(&workers);

    assert!(!workers.is_reconciling());
    assert_eq!(
        asked.0.lock().expect("no panicking test").as_slice(),
        ["gen_00000000000000000000000001"]
    );
}

#[test]
fn offering_the_same_credential_keeps_the_running_worker() {
    let workers = SessionUsageWorkers::new();
    let asked = Arc::new(Asked(Mutex::new(Vec::new())));
    let runtime = runtime_waiting_on(&["1"]);

    workers.start_reconciliation(runtime.clone(), &credential(), surroundings(asked.clone()));
    workers.start_reconciliation(runtime, &credential(), surroundings(asked.clone()));
    drive(&workers);

    assert_eq!(asked.0.lock().expect("no panicking test").len(), 1);
}

#[test]
fn cancelling_drops_the_worker() {
    let workers = SessionUsageWorkers::new();

    workers.start_reconciliation(
        runtime_waiting_on(&["1"]),
        &credential(),
        surroundings(Arc::new(NoGenerationUsage)),
    );
    workers.cancel_reconciliation();

    assert!(!workers.is_reconciling());
}

#[test]
fn a_cancelled_credential_can_be_offered_again() {
    let workers = SessionUsageWorkers::new();
    let asked = Arc::new(Asked(Mutex::new(Vec::new())));
    let runtime = runtime_waiting_on(&["1"]);

    workers.start_reconciliation(runtime.clone(), &credential(), surroundings(asked.clone()));
    workers.cancel_reconciliation();
    workers.start_reconciliation(runtime, &credential(), surroundings(asked.clone()));

    assert!(workers.is_reconciling());
}

#[test]
fn a_publication_sink_is_flushed_to_as_soon_as_it_is_configured() {
    let workers = SessionUsageWorkers::new();
    let runtime = runtime_waiting_on(&["1"]);
    let sink = Rc::new(Publishing(Mutex::new(0)));

    block_on(workers.configure_publication_sink(Some(sink.clone()), runtime.as_ref()));

    assert!(workers.has_publication_sink());
    assert!(*sink.0.lock().expect("no panicking test") > 0);
    block_on(workers.configure_publication_sink(None, runtime.as_ref()));
    assert!(!workers.has_publication_sink());
}

#[test]
fn a_checkpoint_sink_is_kept_until_cleared() {
    let workers = SessionUsageWorkers::new();

    workers.configure_checkpoint_sink(Some(Rc::new(Checkpoints)));
    assert!(workers.checkpoint_sink().is_some());

    workers.configure_checkpoint_sink(None);
    assert!(workers.checkpoint_sink().is_none());
}

#[test]
fn finishing_without_a_sink_leaves_the_backlog_where_it_is() {
    let workers = SessionUsageWorkers::new();
    let runtime = runtime_waiting_on(&["1"]);
    let before = runtime.borrow_mut().publication_backlog().len();

    block_on(workers.finish_profile_publications_before_shutdown(runtime.as_ref(), &Tracer::disabled()));

    assert_eq!(runtime.borrow_mut().publication_backlog().len(), before);
}
