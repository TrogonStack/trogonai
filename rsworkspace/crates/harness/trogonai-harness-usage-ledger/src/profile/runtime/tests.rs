use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::report::{Completeness, Coverage};
use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_types::{GatewayTimestamp, GenerationCost, GenerationTokens, ModelId, Profile};

use crate::profile::store::{load_from_bytes, write_coverage, write_generation};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const NOW_MS: i64 = 100 * DAY_MS;

fn id(suffix: char) -> GenerationId {
    let mut raw = String::from("gen_");
    raw.push_str(&"0".repeat(25));
    raw.push(suffix);
    GenerationId::parse(&raw).expect("a generation id")
}

fn fact(suffix: char, created_at_ms: i64) -> GenerationRecord {
    GenerationRecord {
        id: id(suffix),
        created_at: GatewayTimestamp::from_millis(created_at_ms),
        model: ModelId::new("anthropic/claude-opus-4").expect("a model id"),
        cost: GenerationCost::new(0.25).expect("a cost"),
        tokens: GenerationTokens::new(120, 40, 8, 4, Some(16)).expect("token counts"),
        billable_web_search_calls: 0,
    }
}

fn ledger(started_at_ms: i64, facts: &[GenerationRecord]) -> Loaded {
    let mut bytes = String::new();
    write_coverage(&mut bytes, UnixMillis::new(started_at_ms));
    for fact in facts {
        write_generation(&mut bytes, fact);
    }
    load_from_bytes(bytes.as_bytes()).expect("a ledger")
}

fn taken(loaded: &Loaded, recovery: &Recovery) -> Snapshot {
    rolling_snapshot(Scope::Days7, UnixMillis::new(NOW_MS), loaded, recovery).expect("a snapshot")
}

fn home() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn at(now_ms: i64) -> (FixedClock, FixedTimer) {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(
        u64::try_from(now_ms).expect("a moment after the epoch"),
    ));
    let timer = FixedTimer::on(clock.clone());
    (clock, timer)
}

fn recording() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    (Tracer::disabled().with_sink(sink.clone()), sink)
}

fn available() -> (Arc<MemoryPrivateDir>, Runtime) {
    let (dir, store) = home();
    let mut runtime = Runtime::default();
    assert_eq!(
        block_on(runtime.initialize(Some(&store), &Tracer::disabled())),
        InitializeOutcome::Available
    );
    (dir, runtime)
}

fn publish(runtime: &mut Runtime, event: &ProfileEvent, now_ms: i64) -> Result<(), RuntimeError> {
    let (clock, timer) = at(now_ms);
    block_on(runtime.publish_event(event, &clock, &timer, &CancelToken::new()))
}

fn report(runtime: &mut Runtime, scope: Scope, recovery: &Recovery) -> Result<Snapshot, RuntimeError> {
    let (clock, timer) = at(NOW_MS);
    block_on(runtime.snapshot(
        scope,
        UnixMillis::new(NOW_MS),
        recovery,
        &clock,
        &timer,
        &CancelToken::new(),
    ))
}

#[test]
fn a_run_with_no_profile_directory_goes_on_without_a_ledger() {
    let mut runtime = Runtime::default();

    let outcome = block_on(runtime.initialize(None, &Tracer::disabled()));

    assert_eq!(outcome, InitializeOutcome::Unavailable);
    assert!(!runtime.is_available());
    assert_eq!(runtime.last_error(), None, "having no profile is not a refusal");
}

#[test]
fn a_profile_that_is_not_there_yet_still_opens_a_ledger() {
    let (_dir, runtime) = available();

    assert!(runtime.is_available());
    assert_eq!(runtime.last_error(), None);
}

#[test]
fn a_profile_name_held_by_something_else_is_said_out_loud() {
    let (dir, store) = home();
    dir.put_file(Profile::DIR_NAME, b"not a directory", Mode::PRIVATE_FILE);
    let (tracer, sink) = recording();
    let mut runtime = Runtime::default();

    let outcome = block_on(runtime.initialize(Some(&store), &tracer));

    assert_eq!(outcome, InitializeOutcome::Unavailable);
    assert!(!runtime.is_available());
    assert_eq!(
        runtime.last_error(),
        Some(&RuntimeError::Ledger(LedgerError::PathUnsafe))
    );
    let lines = sink.lines();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains("profile usage initialization unavailable reason=DurablePathUnsafe"),
        "the trace names the refusal: {}",
        lines[0]
    );
}

#[test]
fn opening_a_second_profile_leaves_nothing_of_the_first() {
    let (_dir, mut runtime) = available();

    let outcome = block_on(runtime.initialize(None, &Tracer::disabled()));

    assert_eq!(outcome, InitializeOutcome::Unavailable);
    assert!(!runtime.is_available());
}

#[test]
fn publishing_with_no_ledger_is_refused_rather_than_dropped() {
    let mut runtime = Runtime::default();
    let event = ProfileEvent::Generation(fact('A', NOW_MS - DAY_MS));

    assert_eq!(publish(&mut runtime, &event, NOW_MS), Err(RuntimeError::Unavailable));
    assert_eq!(runtime.last_error(), None, "there was no ledger to refuse anything");
}

#[test]
fn an_account_contradicting_one_the_ledger_holds_is_a_conflict() {
    let (_dir, mut runtime) = available();
    let settled = fact('A', NOW_MS - DAY_MS);
    let mut otherwise = settled.clone();
    otherwise.cost = GenerationCost::new(0.75).expect("a cost");

    publish(&mut runtime, &ProfileEvent::Generation(settled), NOW_MS - DAY_MS).expect("a ledger trogonai can write");

    assert_eq!(
        publish(&mut runtime, &ProfileEvent::Generation(otherwise), NOW_MS - DAY_MS,),
        Err(RuntimeError::Conflicting)
    );
    assert_eq!(runtime.last_error(), Some(&RuntimeError::Conflicting));
}

#[test]
fn an_event_that_lands_clears_whatever_last_refused() {
    let (_dir, mut runtime) = available();
    let settled = fact('A', NOW_MS - DAY_MS);
    let mut otherwise = settled.clone();
    otherwise.cost = GenerationCost::new(0.75).expect("a cost");
    publish(&mut runtime, &ProfileEvent::Generation(settled), NOW_MS - DAY_MS).expect("a ledger trogonai can write");
    publish(&mut runtime, &ProfileEvent::Generation(otherwise), NOW_MS - DAY_MS)
        .expect_err("an account the ledger contradicts");

    publish(
        &mut runtime,
        &ProfileEvent::Generation(fact('B', NOW_MS - DAY_MS)),
        NOW_MS - DAY_MS,
    )
    .expect("a ledger trogonai can write");

    assert_eq!(runtime.last_error(), None);
}

#[test]
fn a_session_reports_on_itself_before_any_ledger_is_reached_for() {
    let mut runtime = Runtime::default();

    assert_eq!(
        report(&mut runtime, Scope::Session, &Recovery::default()),
        Err(RuntimeError::Report(BuildError::InvalidSnapshotTime)),
        "the scope is refused ahead of the missing ledger"
    );
}

#[test]
fn a_report_with_no_ledger_behind_it_is_refused() {
    let mut runtime = Runtime::default();

    assert_eq!(
        report(&mut runtime, Scope::Days7, &Recovery::default()),
        Err(RuntimeError::Unavailable)
    );
}

#[test]
fn a_report_holds_what_was_published_and_what_was_recovered() {
    let (_dir, mut runtime) = available();
    publish(
        &mut runtime,
        &ProfileEvent::Generation(fact('A', NOW_MS - DAY_MS)),
        NOW_MS - DAY_MS,
    )
    .expect("a ledger trogonai can write");

    let snapshot = report(
        &mut runtime,
        Scope::Days7,
        &Recovery {
            facts: vec![fact('B', NOW_MS - 2 * DAY_MS)],
            ..Recovery::default()
        },
    )
    .expect("a report");

    assert_eq!(snapshot.totals.expect("totals").requests, Some(2));
    assert_eq!(
        snapshot.completeness,
        Completeness::Pending,
        "one of the two is spending trogonai cannot yet prove"
    );
    assert_eq!(runtime.last_error(), None);
}

#[test]
fn a_report_with_nothing_to_recover_is_the_ledger_read_back() {
    let loaded = ledger(NOW_MS - 30 * DAY_MS, &[fact('A', NOW_MS - DAY_MS)]);
    let snapshot = taken(&loaded, &Recovery::default());

    assert_eq!(snapshot.completeness, Completeness::Complete);
    assert_eq!(snapshot.coverage, Coverage::Full);
    assert_eq!(
        snapshot.totals.expect("totals").requests,
        Some(1),
        "the one generation the ledger holds"
    );
}

#[test]
fn a_recovered_generation_the_ledger_already_has_is_nothing_new() {
    let settled = fact('A', NOW_MS - DAY_MS);
    let loaded = ledger(NOW_MS - 30 * DAY_MS, std::slice::from_ref(&settled));
    let snapshot = taken(
        &loaded,
        &Recovery {
            facts: vec![settled],
            ..Recovery::default()
        },
    );

    assert_eq!(snapshot.completeness, Completeness::Complete);
    assert_eq!(snapshot.totals.expect("totals").requests, Some(1));
}

#[test]
fn a_recovered_generation_the_ledger_lacks_is_counted_and_admitted_to() {
    let loaded = ledger(NOW_MS - 30 * DAY_MS, &[]);
    let snapshot = taken(
        &loaded,
        &Recovery {
            facts: vec![fact('A', NOW_MS - DAY_MS)],
            ..Recovery::default()
        },
    );

    assert_eq!(snapshot.completeness, Completeness::Pending);
    assert_eq!(snapshot.totals.expect("totals").requests, Some(1));
}

#[test]
fn a_marker_nobody_settled_marks_the_window_without_counting_anything() {
    let loaded = ledger(NOW_MS - 30 * DAY_MS, &[]);
    let snapshot = taken(
        &loaded,
        &Recovery {
            pending: vec![PendingMarker {
                id: id('A'),
                observed_at: UnixMillis::new(NOW_MS - DAY_MS),
            }],
            ..Recovery::default()
        },
    );

    assert_eq!(snapshot.completeness, Completeness::Pending);
    assert_eq!(
        snapshot.totals.expect("totals").requests,
        Some(0),
        "a marker names a generation without accounting for it"
    );
}

#[test]
fn a_marker_the_ledger_has_since_settled_marks_nothing() {
    let settled = fact('A', NOW_MS - DAY_MS);
    let loaded = ledger(NOW_MS - 30 * DAY_MS, &[settled]);
    let snapshot = taken(
        &loaded,
        &Recovery {
            pending: vec![PendingMarker {
                id: id('A'),
                observed_at: UnixMillis::new(NOW_MS - DAY_MS),
            }],
            ..Recovery::default()
        },
    );

    assert_eq!(snapshot.completeness, Completeness::Complete);
}

#[test]
fn a_record_no_window_could_hold_is_an_unknown_rather_than_a_moment() {
    let loaded = ledger(NOW_MS - 30 * DAY_MS, &[]);
    for recovery in [
        Recovery {
            facts: vec![fact('A', NOW_MS)],
            ..Recovery::default()
        },
        Recovery {
            pending: vec![PendingMarker {
                id: id('A'),
                observed_at: UnixMillis::new(NOW_MS + DAY_MS),
            }],
            ..Recovery::default()
        },
        Recovery {
            unknown_pending: true,
            ..Recovery::default()
        },
    ] {
        let snapshot = taken(&loaded, &recovery);
        assert_eq!(snapshot.completeness, Completeness::Incomplete);
    }
}

#[test]
fn the_report_never_claims_to_have_started_after_what_it_reports() {
    let recovered_at = NOW_MS - 3 * DAY_MS;
    let loaded = ledger(NOW_MS - DAY_MS, &[]);
    assert_eq!(taken(&loaded, &Recovery::default()).coverage, Coverage::Partial);

    let snapshot = taken(
        &loaded,
        &Recovery {
            facts: vec![fact('A', recovered_at)],
            ..Recovery::default()
        },
    );
    assert_eq!(snapshot.coverage_started_at, Some(UnixMillis::new(recovered_at)));

    let by_incident = taken(
        &loaded,
        &Recovery {
            incidents: vec![Incident {
                occurred_at: UnixMillis::new(recovered_at),
                kind: IncidentKind::Incomplete,
            }],
            ..Recovery::default()
        },
    );
    assert_eq!(by_incident.coverage_started_at, Some(UnixMillis::new(recovered_at)));
    assert_eq!(by_incident.completeness, Completeness::Incomplete);
}

#[test]
fn a_session_reports_on_itself_and_has_no_profile_ledger_to_read() {
    let loaded = ledger(NOW_MS - 30 * DAY_MS, &[]);
    assert_eq!(
        rolling_snapshot(Scope::Session, UnixMillis::new(NOW_MS), &loaded, &Recovery::default()),
        Err(BuildError::InvalidSnapshotTime)
    );
}

#[test]
fn every_rolling_window_is_built_from_one_ledger_read() {
    let (_dir, mut runtime) = available();
    publish(
        &mut runtime,
        &ProfileEvent::Generation(fact('A', NOW_MS - DAY_MS)),
        NOW_MS - DAY_MS,
    )
    .expect("a ledger trogonai can write");

    let (clock, timer) = at(NOW_MS);
    let snapshots = block_on(runtime.rolling_snapshots(
        UnixMillis::new(NOW_MS),
        &Recovery::default(),
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .expect("three windows");

    assert_eq!(snapshots.len(), 3);
    assert!(snapshots.iter().all(|snapshot| snapshot.totals.is_some()));
}
