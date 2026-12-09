use std::cell::RefCell;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::Clock;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{GatewayTimestamp, GenerationCost, GenerationId, GenerationTokens, ModelId, UnixMillis};

use trogonai_harness_host::trace::CapturingTraceSink;

use crate::report::Completeness;
use crate::report::IncidentKind;
use crate::session::ledger::DeliveryOutcome;
use crate::session::ledger::Ledger;
use crate::session::usage::GatewayOrigin;

use super::*;

/// A profile that records what it was handed and can be told to refuse.
struct Probe {
    refuse_generations: Mutex<usize>,
    refuse_incidents: bool,
    seen: Mutex<Vec<String>>,
}

impl Probe {
    fn accepting() -> Self {
        Self {
            refuse_generations: Mutex::new(0),
            refuse_incidents: false,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn refusing_generations(times: usize) -> Self {
        let mut probe = Self::accepting();
        probe.refuse_generations = Mutex::new(times);
        probe
    }

    fn refusing_incidents() -> Self {
        let mut probe = Self::accepting();
        probe.refuse_incidents = true;
        probe
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("no panicking test").clone()
    }
}

#[async_trait]
impl ProfilePublisher for Probe {
    async fn publish(&self, event: &ProfileEvent) -> Result<(), PublishError> {
        let label = match event {
            ProfileEvent::Generation(record) => format!("generation:{}", record.id.as_str()),
            ProfileEvent::Pending(marker) => format!("pending:{}", marker.id.as_str()),
            ProfileEvent::Incident(incident) => {
                format!("incident:{}", incident.occurred_at.as_millis())
            }
        };
        self.seen.lock().expect("no panicking test").push(label);
        match event {
            ProfileEvent::Generation(_) => {
                let mut left = self.refuse_generations.lock().expect("no panicking test");
                if *left > 0 {
                    *left -= 1;
                    return Err(PublishError::new("injected publication failure"));
                }
                Ok(())
            }
            ProfileEvent::Incident(_) if self.refuse_incidents => {
                Err(PublishError::new("injected publication failure"))
            }
            _ => Ok(()),
        }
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

fn record(id: &str, model: &str) -> GenerationRecord {
    GenerationRecord {
        id: generation(id),
        created_at: GatewayTimestamp::parse("2024-05-01T00:00:00.000Z").expect("an instant"),
        model: ModelId::new(model).expect("a well-formed model id"),
        cost: GenerationCost::new(0.25).expect("a cost"),
        tokens: GenerationTokens::new(10, 2, 1, 0, Some(1)).expect("in range"),
        billable_web_search_calls: 0,
    }
}

fn observe(ledger: &RefCell<Ledger>, id: &str) {
    let mut ledger = ledger.borrow_mut();
    let sequence = ledger.reserve_invocation().expect("a free invocation number");
    ledger
        .finish_observed_invocation(
            sequence,
            Duration::from_millis(10),
            DeliveryOutcome::ObservedGeneration,
            &generation(id),
            &GatewayOrigin::new("https://gateway.example").expect("a printable origin"),
            None,
        )
        .expect("a generation nothing else claims");
}

#[test]
fn a_session_with_nowhere_to_write_itself_down_still_counts_what_it_spent() {
    let ledger = ledger();
    let probe = Probe::refusing_generations(1);
    let publisher = Publisher::new(&ledger, &probe);
    observe(&ledger, "A");

    block_on(publisher.apply_generation(&record("A", "openai/gpt-5"))).expect("a counted fact");

    let mut ledger = ledger.borrow_mut();
    assert_eq!(
        ledger.snapshot().cost,
        GenerationCost::new(0.25).expect("a cost"),
        "with no checkpoint to make holding it back recoverable, the cost is counted now"
    );
    assert!(
        ledger.publication_backlog().is_empty(),
        "the retried flush handed the held fact over"
    );
}

#[test]
fn a_fact_the_profile_took_is_reported_as_held() {
    let ledger = ledger();
    let probe = Probe::accepting();
    let publisher = Publisher::new(&ledger, &probe);

    let result = block_on(publisher.publish_fact(&record("A", "rust/provider-model")));

    assert_eq!(result, PublicationResult::Durable);
    assert_eq!(probe.seen(), [format!("generation:{}", generation("A").as_str())]);
}

#[test]
fn a_fact_the_profile_refused_leaves_the_totals_alone() {
    let ledger = ledger();
    let probe = Probe::refusing_generations(1);
    let publisher = Publisher::new(&ledger, &probe);

    let result = block_on(publisher.publish_fact(&record("A", "rust/provider-model")));

    assert_eq!(result, PublicationResult::Failed);
    assert_eq!(ledger.borrow_mut().billing(), Completeness::Complete);
}

#[test]
fn a_fact_is_only_kept_for_a_generation_the_session_is_still_waiting_on() {
    let ledger = ledger();

    ledger
        .borrow_mut()
        .stage_publication_backlog(&record("A", "rust/provider-model"))
        .expect("a generation nobody is waiting on is not an error");

    assert!(ledger.borrow_mut().publication_backlog().is_empty());
}

#[test]
fn keeping_the_same_fact_twice_is_what_a_retry_looks_like() {
    let ledger = ledger();
    observe(&ledger, "A");
    let fact = record("A", "rust/provider-model");

    let mut held = ledger.borrow_mut();
    held.stage_publication_backlog(&fact).expect("room for it");
    held.stage_publication_backlog(&fact).expect("the same fact");

    assert_eq!(held.publication_backlog().len(), 1);
    assert_eq!(held.billing(), Completeness::Pending);
}

#[test]
fn two_accounts_of_one_generation_leave_the_session_unable_to_vouch_for_itself() {
    let ledger = ledger();
    observe(&ledger, "A");

    let mut held = ledger.borrow_mut();
    held.stage_publication_backlog(&record("A", "rust/provider-model"))
        .expect("room for it");
    let refused = held.stage_publication_backlog(&record("A", "provider/other"));

    assert_eq!(refused, Err(crate::session::ledger::LedgerError::ConflictingIdentity));
    assert_eq!(held.billing(), Completeness::Incomplete);
    assert_eq!(held.snapshot().incidents.len(), 1);
}

#[test]
fn a_generation_restored_without_a_first_sighting_is_given_one() {
    let source = ledger();
    observe(&source, "A");
    let mut written = source.borrow_mut().snapshot();
    written.pending[0].observed_at = None;
    let restored = ledger();
    restored
        .borrow_mut()
        .restore(&written, None)
        .expect("a ledger's own snapshot");

    let batch = restored.borrow_mut().snapshot_profile_publications();

    assert!(batch.checkpoint_changed);
    assert_eq!(batch.pending[0].observed_at, UnixMillis::new(1_700_000_000_000));
    assert!(restored.borrow_mut().is_dirty());
}

#[test]
fn a_generation_stamped_when_it_was_seen_is_not_stamped_again() {
    let ledger = ledger();
    observe(&ledger, "A");
    let batch = ledger.borrow_mut().snapshot_profile_publications();

    assert!(
        !batch.checkpoint_changed,
        "a generation is stamped when it is first seen, not when it is offered"
    );
    assert_eq!(batch.pending[0].observed_at, UnixMillis::new(1_700_000_000_000));
}

#[test]
fn a_flush_offers_the_outstanding_generation_before_the_facts_it_is_holding() {
    let ledger = ledger();
    observe(&ledger, "A");
    ledger
        .borrow_mut()
        .stage_publication_backlog(&record("A", "rust/provider-model"))
        .expect("room for it");
    let probe = Probe::accepting();

    let outcome = block_on(Publisher::new(&ledger, &probe).flush());

    let id = generation("A");
    assert_eq!(
        probe.seen(),
        [
            format!("pending:{}", id.as_str()),
            format!("generation:{}", id.as_str()),
        ]
    );
    assert!(outcome.checkpoint_owed);
}

#[test]
fn a_fact_the_profile_took_settles_the_session_and_stops_being_held() {
    let ledger = ledger();
    observe(&ledger, "A");
    ledger
        .borrow_mut()
        .stage_publication_backlog(&record("A", "rust/provider-model"))
        .expect("room for it");

    let _ = block_on(Publisher::new(&ledger, &Probe::accepting()).flush());

    let mut held = ledger.borrow_mut();
    assert!(held.publication_backlog().is_empty());
    assert!(held.pending().is_empty());
    assert_eq!(held.billing(), Completeness::Complete);
    let snapshot = held.snapshot();
    assert_eq!(snapshot.tokens.input(), 11, "the cache read counts as input");
    assert_eq!(snapshot.tokens.output(), 3, "the reasoning counts as output");
    assert_eq!(snapshot.tokens.cache_read(), 1);
}

#[test]
fn a_session_that_leaves_holding_facts_says_so_on_the_way_out() {
    let sink = Arc::new(CapturingTraceSink::new());
    let ledger = ledger();
    observe(&ledger, "A");
    ledger
        .borrow_mut()
        .stage_publication_backlog(&record("A", "rust/provider-model"))
        .expect("room for it");
    let probe = Probe::refusing_generations(1);
    let publisher = Publisher::new(&ledger, &probe).with_tracer(Tracer::disabled().with_sink(sink.clone()));

    let outcome = block_on(publisher.flush_before_shutdown());

    assert!(!outcome.checkpoint_owed);
    assert!(
        sink.written().contains("usage profile publication incomplete facts=1"),
        "what the profile will never hear about is named, not swallowed: {}",
        sink.written()
    );
}

#[test]
fn a_session_that_leaves_owing_nothing_says_nothing() {
    let sink = Arc::new(CapturingTraceSink::new());
    let ledger = ledger();
    observe(&ledger, "A");
    ledger
        .borrow_mut()
        .stage_publication_backlog(&record("A", "rust/provider-model"))
        .expect("room for it");
    let probe = Probe::accepting();
    let publisher = Publisher::new(&ledger, &probe).with_tracer(Tracer::disabled().with_sink(sink.clone()));

    let _ = block_on(publisher.flush_before_shutdown());

    assert!(
        !sink.written().contains("publication incomplete"),
        "a flush that handed everything over has nothing to report"
    );
}

#[test]
fn a_fact_the_profile_refused_stays_held_and_the_generation_stays_outstanding() {
    let ledger = ledger();
    observe(&ledger, "A");
    ledger
        .borrow_mut()
        .stage_publication_backlog(&record("A", "rust/provider-model"))
        .expect("room for it");
    let probe = Probe::refusing_generations(1);

    let outcome = block_on(Publisher::new(&ledger, &probe).flush());

    let held = ledger.borrow_mut();
    assert_eq!(held.publication_backlog().len(), 1);
    assert_eq!(held.pending().len(), 1);
    assert_eq!(held.billing(), Completeness::Pending);
    assert!(
        !outcome.checkpoint_owed,
        "a flush that changed nothing has nothing to write down"
    );
}

#[test]
fn a_fact_the_totals_refuse_after_the_profile_took_it_is_given_up_on() {
    let ledger = ledger();
    observe(&ledger, "A");
    let unprintable = record("A", &format!("provider/{}", "m".repeat(1024)));
    ledger
        .borrow_mut()
        .stage_publication_backlog(&unprintable)
        .expect("room for it");

    let _ = block_on(Publisher::new(&ledger, &Probe::accepting()).flush());

    let mut held = ledger.borrow_mut();
    assert!(held.publication_backlog().is_empty());
    assert_eq!(held.pending().len(), 1, "the cost was never counted");
    assert_eq!(held.billing(), Completeness::Incomplete);
    assert_eq!(
        held.snapshot().incidents,
        [Incident {
            occurred_at: UnixMillis::new(1_714_521_600_000),
            kind: IncidentKind::Incomplete,
        }]
    );
}

#[test]
fn an_incident_the_profile_took_stops_being_the_sessions_to_report() {
    let ledger = ledger();
    ledger.borrow_mut().reject_pending_generation(&generation("A"));
    ledger.borrow_mut().mark_billing_incomplete();

    let outcome = block_on(Publisher::new(&ledger, &Probe::accepting()).flush());

    assert!(outcome.checkpoint_owed);
    assert!(ledger.borrow_mut().snapshot().incidents.is_empty());
}

#[test]
fn an_incident_the_profile_refused_stays_the_sessions_to_report() {
    let ledger = ledger();
    ledger.borrow_mut().mark_billing_incomplete();
    let probe = Probe::refusing_incidents();

    let outcome = block_on(Publisher::new(&ledger, &probe).flush());

    assert!(!outcome.checkpoint_owed);
    assert_eq!(ledger.borrow_mut().snapshot().incidents.len(), 1);
}

#[test]
fn a_flush_with_nothing_to_say_leaves_nothing_to_write_down() {
    let ledger = ledger();

    let outcome = block_on(Publisher::new(&ledger, &Probe::accepting()).flush());

    assert!(!outcome.checkpoint_owed);
    assert!(!ledger.borrow_mut().is_dirty());
}

#[test]
fn a_held_fact_that_outlived_its_generation_stops_being_held() {
    let ledger = ledger();
    observe(&ledger, "A");
    let fact = record("A", "rust/provider-model");
    {
        let mut held = ledger.borrow_mut();
        held.stage_publication_backlog(&fact).expect("room for it");
        held.apply_generation(&fact).expect("a settled generation");
    }

    let _ = block_on(Publisher::new(&ledger, &Probe::accepting()).flush());

    let mut held = ledger.borrow_mut();
    assert!(held.publication_backlog().is_empty());
    assert_eq!(held.snapshot().tokens.input(), 11, "counted exactly once");
}
