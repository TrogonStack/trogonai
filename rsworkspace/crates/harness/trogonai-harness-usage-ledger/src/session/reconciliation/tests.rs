use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_types::{
    GatewayTimestamp, GenerationCost, GenerationId, GenerationRecord, GenerationTokens, ModelId,
};

use crate::report::Completeness;
use crate::session::ledger::DeliveryOutcome;
use crate::session::ledger::Ledger;
use crate::session::usage::GatewayOrigin;

use super::*;
use std::time::Duration;

/// A timer that agrees the wait happened.
struct NoWait;

#[async_trait]
impl Timer for NoWait {
    async fn sleep(&self, _duration: Duration) {}
}

/// A provider that answers from a script and counts what it was asked.
struct Scripted {
    answers: Mutex<VecDeque<Result<LookupOutcome, LookupError>>>,
    fallback: fn() -> Result<LookupOutcome, LookupError>,
    asked: Mutex<Vec<String>>,
}

impl Scripted {
    fn answering(answers: Vec<Result<LookupOutcome, LookupError>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            fallback: || Err(LookupError::Unavailable),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn always(fallback: fn() -> Result<LookupOutcome, LookupError>) -> Self {
        Self {
            answers: Mutex::new(VecDeque::new()),
            fallback,
            asked: Mutex::new(Vec::new()),
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("no panicking test").clone()
    }
}

#[async_trait]
impl GenerationUsageProvider for Scripted {
    async fn lookup(&self, request: LookupRequest<'_>) -> Result<LookupOutcome, LookupError> {
        self.asked
            .lock()
            .expect("no panicking test")
            .push(request.generation.as_str().to_owned());
        let scripted = self.answers.lock().expect("no panicking test").pop_front();
        scripted.unwrap_or_else(self.fallback)
    }
}

fn generation(tag: &str) -> GenerationId {
    GenerationId::parse(&format!("gen_{tag:0>26}")).expect("a well-formed generation id")
}

fn origin() -> GatewayOrigin {
    GatewayOrigin::new("https://ai-gateway.vercel.sh").expect("a printable origin")
}

fn record(tag: &str, cost: f64) -> GenerationRecord {
    GenerationRecord {
        id: generation(tag),
        created_at: GatewayTimestamp::parse("2026-05-22T00:00:00Z").expect("a UTC instant"),
        model: ModelId::new("rust/provider-model").expect("a non-empty model"),
        cost: GenerationCost::new(cost).expect("a cost that is not negative"),
        tokens: GenerationTokens::new(100, 50, 0, 0, None).expect("counts that add up"),
        billable_web_search_calls: 0,
    }
}

fn found(tag: &str, cost: f64) -> Result<LookupOutcome, LookupError> {
    Ok(LookupOutcome::Found(Box::new(record(tag, cost))))
}

fn waiting_on(tags: &[&str]) -> RefCell<Ledger> {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_millis(1_700_000_000_000));
    let mut ledger = Ledger::fresh(Arc::clone(&clock) as Arc<dyn Clock>);
    for tag in tags {
        let sequence = ledger.reserve_invocation().expect("room to reserve");
        ledger
            .finish_observed_invocation(
                sequence,
                Duration::from_millis(10),
                DeliveryOutcome::ObservedGeneration,
                &generation(tag),
                &origin(),
                None,
            )
            .expect("an invocation the ledger was waiting for");
    }
    RefCell::new(ledger)
}

fn credential() -> Credential {
    Credential::new("sk-test-secret").expect("a credential")
}

fn reconcile(ledger: &RefCell<Ledger>, provider: &Scripted, attempts: usize) {
    let cancel = CancelToken::new();
    block_on(Reconciler::new(ledger, provider, &NoWait).run(&credential(), &cancel, attempts));
}

#[test]
fn a_generation_the_gateway_priced_is_added_to_the_account() {
    let ledger = waiting_on(&["1"]);
    let provider = Scripted::answering(vec![found("1", 0.25)]);

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    let ledger = ledger.borrow_mut();
    assert!(ledger.pending().is_empty());
    assert_eq!(ledger.billing(), Completeness::Complete);
}

#[test]
fn a_generation_the_gateway_has_not_written_up_yet_is_asked_about_again() {
    let ledger = waiting_on(&["1"]);
    let provider = Scripted::answering(vec![Ok(LookupOutcome::Retry), found("1", 0.25)]);

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    assert_eq!(provider.asked().len(), 2);
    assert!(ledger.borrow_mut().pending().is_empty());
}

#[test]
fn a_lookup_nobody_authorized_leaves_the_generation_pending_and_stops_asking() {
    let ledger = waiting_on(&["1"]);
    let provider = Scripted::always(|| Ok(LookupOutcome::PreservePending));

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    assert_eq!(
        provider.asked().len(),
        1,
        "a credential that will not do is not fixed by asking harder"
    );
    let ledger = ledger.borrow_mut();
    assert_eq!(ledger.pending().len(), 1);
    assert_eq!(ledger.billing(), Completeness::Pending);
}

#[test]
fn a_generation_that_will_never_be_accounted_for_stops_the_ledger_vouching() {
    let ledger = waiting_on(&["1"]);
    let provider = Scripted::always(|| Ok(LookupOutcome::Reject));

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    let ledger = ledger.borrow_mut();
    assert!(ledger.pending().is_empty());
    assert_eq!(
        ledger.billing(),
        Completeness::Incomplete,
        "dropping a generation is a smaller lie than a total that omits it silently"
    );
}

#[test]
fn every_outstanding_generation_is_asked_about_in_one_round() {
    let ledger = waiting_on(&["1", "2", "3"]);
    let provider = Scripted::answering(vec![found("1", 0.1), found("2", 0.2), found("3", 0.3)]);

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    assert_eq!(provider.asked().len(), 3);
    assert!(ledger.borrow_mut().pending().is_empty());
}

#[test]
fn one_generation_that_is_not_ready_does_not_hold_up_the_one_that_is() {
    let ledger = waiting_on(&["1", "2"]);
    let provider = Scripted::answering(vec![Ok(LookupOutcome::Retry), found("2", 0.2), found("1", 0.1)]);

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    let ledger = ledger.borrow_mut();
    assert!(ledger.pending().is_empty());
    assert_eq!(ledger.billing(), Completeness::Complete);
}

#[test]
fn a_caller_that_gave_up_mid_round_stops_asking_and_keeps_what_is_outstanding() {
    let ledger = waiting_on(&["1", "2"]);
    let provider = Scripted::always(|| Err(LookupError::Cancelled));

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    assert_eq!(provider.asked().len(), 1);
    assert_eq!(ledger.borrow_mut().pending().len(), 2);
}

#[test]
fn a_gateway_that_never_answers_is_given_the_rounds_it_was_allowed_and_no_more() {
    let ledger = waiting_on(&["1"]);
    let provider = Scripted::always(|| Err(LookupError::Unavailable));

    reconcile(&ledger, &provider, 3);

    assert_eq!(provider.asked().len(), 3);
    let ledger = ledger.borrow_mut();
    assert_eq!(
        ledger.pending().len(),
        1,
        "a gateway trogonai could not reach proves nothing about the generation"
    );
    assert_eq!(ledger.billing(), Completeness::Pending);
}

#[test]
fn a_ledger_with_nothing_outstanding_asks_nothing() {
    let ledger = waiting_on(&[]);
    let provider = Scripted::always(|| Ok(LookupOutcome::Reject));

    reconcile(&ledger, &provider, MAX_ATTEMPTS);

    assert!(provider.asked().is_empty());
}

#[test]
fn a_caller_that_gave_up_before_the_first_round_never_asks_at_all() {
    let ledger = waiting_on(&["1"]);
    let provider = Scripted::always(|| Ok(LookupOutcome::Reject));
    let cancel = CancelToken::new();
    cancel.cancel();

    block_on(Reconciler::new(&ledger, &provider, &NoWait).run(&credential(), &cancel, MAX_ATTEMPTS));

    assert!(provider.asked().is_empty());
    assert_eq!(ledger.borrow_mut().pending().len(), 1);
}

#[test]
fn a_caller_that_gives_up_during_the_wait_does_not_start_another_round() {
    let ledger = waiting_on(&["1"]);
    let provider = Scripted::always(|| Ok(LookupOutcome::Retry));
    let cancel = CancelToken::new();

    struct CancelDuringWait<'a>(&'a CancelToken);

    #[async_trait]
    impl Timer for CancelDuringWait<'_> {
        async fn sleep(&self, _duration: Duration) {
            self.0.cancel();
        }
    }

    let timer = CancelDuringWait(&cancel);
    block_on(Reconciler::new(&ledger, &provider, &timer).run(&credential(), &cancel, MAX_ATTEMPTS));

    assert_eq!(provider.asked().len(), 1);
}

fn other_credential() -> Credential {
    Credential::new("sk-test-other").expect("a credential")
}

#[test]
fn a_producer_key_starts_the_work_and_offering_it_again_leaves_it_alone() {
    let mut supervisor = ReconciliationSupervisor::new();
    assert_eq!(
        supervisor.offer(&credential(), WorkerState::Idle),
        ReconciliationOrder::Restart
    );
    assert_eq!(
        supervisor.offer(&credential(), WorkerState::Running),
        ReconciliationOrder::Unchanged
    );
    assert_eq!(
        supervisor.offer(&credential(), WorkerState::Idle),
        ReconciliationOrder::Restart,
        "a worker that has finished is started again for the same key"
    );
}

#[test]
fn a_second_producer_key_does_not_displace_the_first() {
    let mut supervisor = ReconciliationSupervisor::new();
    supervisor.offer(&credential(), WorkerState::Idle);
    let epoch = supervisor.epoch();

    assert_eq!(
        supervisor.offer(&other_credential(), WorkerState::Running),
        ReconciliationOrder::Refused
    );
    assert_eq!(supervisor.epoch(), epoch, "a refused offer is not work arriving");
}

#[test]
fn the_host_key_displaces_whatever_a_producer_installed() {
    let mut supervisor = ReconciliationSupervisor::new();
    supervisor.offer(&credential(), WorkerState::Idle);

    assert_eq!(
        supervisor.install(&other_credential(), WorkerState::Running),
        ReconciliationOrder::Restart
    );
}

#[test]
fn a_rotation_holds_only_while_the_key_it_names_is_the_one_in_use() {
    let mut supervisor = ReconciliationSupervisor::new();
    supervisor.offer(&credential(), WorkerState::Idle);

    let rotated = Credential::new("sk-test-rotated").expect("a credential");
    assert_eq!(
        supervisor.rotate(&other_credential(), &rotated, WorkerState::Running),
        ReconciliationOrder::Refused,
        "a rotation of a key that is not in use is a rotation of nothing"
    );
    assert_eq!(
        supervisor.rotate(&credential(), &rotated, WorkerState::Running),
        ReconciliationOrder::Restart
    );
}

#[test]
fn a_cleared_credential_refuses_producers_until_the_host_installs_one() {
    let mut supervisor = ReconciliationSupervisor::new();
    supervisor.offer(&credential(), WorkerState::Idle);

    assert_eq!(supervisor.clear(), ReconciliationOrder::Stop);
    assert_eq!(
        supervisor.offer(&credential(), WorkerState::Idle),
        ReconciliationOrder::Refused,
        "the producer still holding the withdrawn key cannot put it back"
    );
    assert_eq!(
        supervisor.rotate(&credential(), &other_credential(), WorkerState::Idle),
        ReconciliationOrder::Refused
    );
    assert_eq!(
        supervisor.install(&other_credential(), WorkerState::Idle),
        ReconciliationOrder::Restart
    );
    assert_eq!(
        supervisor.offer(&other_credential(), WorkerState::Idle),
        ReconciliationOrder::Restart,
        "the host installing a key lifts the block for producers too"
    );
}

#[test]
fn work_that_arrives_while_a_round_is_finishing_moves_the_epoch() {
    let mut supervisor = ReconciliationSupervisor::new();
    supervisor.offer(&credential(), WorkerState::Idle);
    let observed = supervisor.epoch();
    assert!(!supervisor.work_arrived_since(observed));

    assert_eq!(
        supervisor.offer(&credential(), WorkerState::Running),
        ReconciliationOrder::Unchanged
    );
    assert!(
        supervisor.work_arrived_since(observed),
        "a worker on its way out has to notice the work it was told about"
    );
}

#[test]
fn a_worker_that_finishes_inside_the_budget_is_not_abandoned() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());

    assert_eq!(
        block_on(finish_before_shutdown(async {}, &timer)),
        ShutdownOutcome::Finished
    );
    assert_eq!(clock.elapsed(), Duration::ZERO);
}

#[test]
fn a_worker_that_outlasts_the_budget_is_left_where_it_stands() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());

    assert_eq!(
        block_on(finish_before_shutdown(futures_util::future::pending(), &timer)),
        ShutdownOutcome::Abandoned
    );
    assert_eq!(clock.elapsed(), SHUTDOWN_BUDGET);
}
