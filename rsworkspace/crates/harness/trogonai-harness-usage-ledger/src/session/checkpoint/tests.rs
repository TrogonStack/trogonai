use std::cell::RefCell;
use std::sync::Arc;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::Clock;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{GatewayTimestamp, GenerationCost, GenerationTokens, ModelId};

use crate::report::ProfileEvent;
use crate::session::ledger::Ledger;
use crate::session::publication::{ProfilePublisher, PublishError};
use crate::session::usage::Availability;

use super::*;

/// A store that records what it was handed and can be told to refuse.
struct Disk {
    refuse: Mutex<usize>,
    writes: Mutex<usize>,
}

impl Disk {
    fn working() -> Self {
        Self {
            refuse: Mutex::new(0),
            writes: Mutex::new(0),
        }
    }

    fn refusing(times: usize) -> Self {
        Self {
            refuse: Mutex::new(times),
            writes: Mutex::new(0),
        }
    }

    fn writes(&self) -> usize {
        *self.writes.lock().expect("no panicking test")
    }
}

#[async_trait(?Send)]
impl CheckpointWriter for Disk {
    async fn persist(&self, _snapshot: &Snapshot) -> Result<(), CheckpointError> {
        *self.writes.lock().expect("no panicking test") += 1;
        let mut left = self.refuse.lock().expect("no panicking test");
        if *left > 0 {
            *left -= 1;
            return Err(CheckpointError::new("injected checkpoint failure"));
        }
        Ok(())
    }
}

/// A profile that can be told to refuse.
struct Profile {
    refuse: bool,
    seen: Mutex<Vec<String>>,
}

impl Profile {
    fn accepting() -> Self {
        Self {
            refuse: false,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn refusing() -> Self {
        Self {
            refuse: true,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("no panicking test").clone()
    }
}

#[async_trait]
impl ProfilePublisher for Profile {
    async fn publish(&self, event: &ProfileEvent) -> Result<(), PublishError> {
        let label = match event {
            ProfileEvent::Generation(record) => format!("generation:{}", record.id.as_str()),
            ProfileEvent::Pending(marker) => format!("pending:{}", marker.id.as_str()),
            ProfileEvent::Incident(incident) => {
                format!("incident:{}", incident.occurred_at.as_millis())
            }
        };
        self.seen.lock().expect("no panicking test").push(label);
        if self.refuse {
            return Err(PublishError::new("injected publication failure"));
        }
        Ok(())
    }
}

fn ledger() -> RefCell<Ledger> {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_millis(1_700_000_000_000));
    RefCell::new(Ledger::fresh(clock as Arc<dyn Clock>))
}

fn generation(tag: &str) -> GenerationId {
    GenerationId::parse(&format!("gen_{tag:0>26}")).expect("a well-formed generation id")
}

fn origin() -> GatewayOrigin {
    GatewayOrigin::new("https://gateway.example").expect("a printable origin")
}

fn record(id: &str) -> GenerationRecord {
    GenerationRecord {
        id: generation(id),
        created_at: GatewayTimestamp::parse("2024-05-01T00:00:00.000Z").expect("an instant"),
        model: ModelId::new("openai/gpt-5").expect("a well-formed model id"),
        cost: GenerationCost::new(0.25).expect("a cost"),
        tokens: GenerationTokens::new(10, 2, 1, 0, Some(1)).expect("in range"),
        billable_web_search_calls: 0,
    }
}

fn observe(durable: &DurableLedger<'_>, id: &str) {
    let sequence = block_on(durable.reserve_invocation()).expect("a free invocation number");
    block_on(durable.finish_observed_invocation(
        sequence,
        Duration::from_millis(10),
        DeliveryOutcome::ObservedGeneration,
        &generation(id),
        &origin(),
        None,
    ));
}

#[test]
fn a_reservation_nobody_could_recover_is_given_back() {
    let ledger = ledger();
    let disk = Disk::refusing(1);
    let durable = DurableLedger::new(&ledger, &disk);

    let error = block_on(durable.reserve_invocation()).expect_err("the store refused");

    assert!(matches!(error, DurableError::Checkpoint(_)));
    assert_eq!(
        ledger.borrow_mut().snapshot().settled_through_sequence,
        1,
        "a reservation that could not be written down is not still held"
    );
}

#[test]
fn a_reservation_that_was_written_down_is_handed_out() {
    let ledger = ledger();
    let disk = Disk::working();
    let durable = DurableLedger::new(&ledger, &disk);

    block_on(durable.reserve_invocation()).expect("a free invocation number");

    assert_eq!(
        ledger.borrow_mut().snapshot().settled_through_sequence,
        0,
        "a reservation that was written down is still outstanding"
    );
    assert_eq!(disk.writes(), 1);
}

#[test]
fn finishing_an_invocation_writes_the_account_down() {
    let ledger = ledger();
    let disk = Disk::working();
    let durable = DurableLedger::new(&ledger, &disk);

    let sequence = block_on(durable.reserve_invocation()).expect("a free invocation number");
    block_on(durable.finish_invocation(sequence, Duration::from_millis(5), DeliveryOutcome::Unbilled));

    assert_eq!(disk.writes(), 2);
    assert_eq!(ledger.borrow_mut().snapshot().settled_through_sequence, 1);
}

#[test]
fn a_store_that_stops_working_costs_the_session_its_whole_total() {
    let ledger = ledger();
    let disk = Disk::refusing(2);
    let durable = DurableLedger::new(&ledger, &disk);

    assert!(!block_on(durable.persist_checkpoint()));

    assert_eq!(
        ledger.borrow_mut().billing(),
        Availability::Incomplete,
        "an account that could not be written down is no longer one to stand behind"
    );
}

#[test]
fn a_generation_the_ledger_cannot_take_is_still_reported_as_a_gap() {
    let ledger = ledger();
    let disk = Disk::working();
    let durable = DurableLedger::new(&ledger, &disk);

    let sequence = block_on(durable.reserve_invocation()).expect("a free invocation number");
    block_on(durable.finish_observed_invocation(
        sequence,
        Duration::from_millis(10),
        DeliveryOutcome::ObservedGeneration,
        &generation("A"),
        &origin(),
        None,
    ));
    let sequence = block_on(durable.reserve_invocation()).expect("a free invocation number");
    block_on(durable.finish_observed_invocation(
        sequence,
        Duration::from_millis(10),
        DeliveryOutcome::ObservedGeneration,
        &generation("A"),
        &origin(),
        None,
    ));

    assert_eq!(
        ledger.borrow_mut().billing(),
        Availability::Incomplete,
        "a generation two invocations both claim is a gap the report has to admit"
    );
}

#[test]
fn a_cost_the_profile_has_not_taken_is_not_counted_yet() {
    let ledger = ledger();
    let disk = Disk::working();
    let durable = DurableLedger::new(&ledger, &disk);
    observe(&durable, "A");

    block_on(durable.apply_generation(&record("A"))).expect("a staged fact");

    let mut ledger = ledger.borrow_mut();
    assert_eq!(
        ledger.pending().len(),
        1,
        "the generation stays outstanding so a crash can still fetch its cost"
    );
    assert_eq!(ledger.publication_backlog().len(), 1);
    assert_eq!(ledger.snapshot().cost, GenerationCost::FREE);
}

#[test]
fn a_cost_the_profile_took_is_counted_and_the_backlog_copy_is_spent() {
    let ledger = ledger();
    let disk = Disk::working();
    let profile = Profile::accepting();
    let publisher = Publisher::new(&ledger, &profile);
    let durable = DurableLedger::new(&ledger, &disk).publishing_to(&publisher);
    observe(&durable, "A");

    block_on(durable.apply_generation(&record("A"))).expect("a counted fact");

    let mut ledger = ledger.borrow_mut();
    assert!(ledger.pending().is_empty());
    assert!(ledger.publication_backlog().is_empty());
    assert_eq!(ledger.snapshot().cost, GenerationCost::new(0.25).expect("a cost"));
}

#[test]
fn a_cost_the_profile_refused_is_held_rather_than_counted() {
    let ledger = ledger();
    let disk = Disk::working();
    let profile = Profile::refusing();
    let publisher = Publisher::new(&ledger, &profile);
    let durable = DurableLedger::new(&ledger, &disk).publishing_to(&publisher);
    observe(&durable, "A");

    block_on(durable.apply_generation(&record("A"))).expect("a staged fact");

    assert!(
        profile.seen().iter().any(|event| event.starts_with("generation:")),
        "the profile was offered the fact before it was held back"
    );
    let mut ledger = ledger.borrow_mut();
    assert_eq!(ledger.publication_backlog().len(), 1);
    assert_eq!(ledger.snapshot().cost, GenerationCost::FREE);
}

#[test]
fn a_staged_fact_that_could_not_be_written_down_is_reported_as_unrecoverable() {
    let ledger = ledger();
    let disk = Disk::working();
    let durable = DurableLedger::new(&ledger, &disk);
    observe(&durable, "A");

    let refusing = Disk::refusing(1);
    let durable = DurableLedger::new(&ledger, &refusing);
    let error = block_on(durable.apply_generation(&record("A"))).expect_err("no recovery");

    assert_eq!(error, DurableError::RecoveryUnavailable);
}

#[test]
fn a_record_no_report_could_print_is_refused_before_anything_is_offered() {
    let ledger = ledger();
    let disk = Disk::working();
    let profile = Profile::accepting();
    let publisher = Publisher::new(&ledger, &profile);
    let durable = DurableLedger::new(&ledger, &disk).publishing_to(&publisher);

    let mut unprintable = record("A");
    unprintable.model = ModelId::new("m".repeat(1025)).expect("a long model id");
    let error = block_on(durable.apply_generation(&unprintable)).expect_err("not reportable");

    assert_eq!(error, DurableError::Ledger(LedgerError::InvalidRecord));
    assert!(
        profile.seen().is_empty(),
        "a record no report could print is not the profile's problem"
    );
}

#[test]
fn what_the_session_is_holding_is_offered_again_once_the_profile_answers() {
    let ledger = ledger();
    let disk = Disk::working();
    let profile = Profile::refusing();
    let publisher = Publisher::new(&ledger, &profile);
    let durable = DurableLedger::new(&ledger, &disk).publishing_to(&publisher);
    observe(&durable, "A");
    block_on(durable.apply_generation(&record("A"))).expect("a staged fact");

    let working = Profile::accepting();
    let publisher = Publisher::new(&ledger, &working);
    block_on(publisher.flush());

    let mut ledger = ledger.borrow_mut();
    assert!(ledger.publication_backlog().is_empty());
    assert_eq!(ledger.snapshot().cost, GenerationCost::new(0.25).expect("a cost"));
}

#[test]
fn a_durable_ledger_says_whether_it_is_telling_a_profile_anything() {
    let ledger = ledger();
    let disk = Disk::working();
    assert!(format!("{:?}", DurableLedger::new(&ledger, &disk)).contains("publishing: false"));
}
