use super::*;
use crate::session::constants::MAX_USAGE_INCIDENTS;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::gateway::GatewayTimestamp;
use trogonai_harness_types::id::ModelId;

fn ledger() -> (Arc<FixedClock>, Ledger) {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_millis(1_700_000_000_000));
    let ledger = Ledger::fresh(Arc::clone(&clock) as Arc<dyn Clock>);
    (clock, ledger)
}

fn generation(tag: &str) -> GenerationId {
    GenerationId::parse(&format!("gen_{tag:0>26}")).expect("a well-formed generation id")
}

fn origin() -> GatewayOrigin {
    GatewayOrigin::new("https://gateway.example").expect("a printable origin")
}

fn record(id: &str, model: &str, cost: f64, prompt: u64, completion: u64) -> GenerationRecord {
    GenerationRecord {
        id: generation(id),
        created_at: GatewayTimestamp::parse("2024-05-01T00:00:00.000Z").expect("an instant"),
        model: ModelId::new(model).expect("a well-formed model id"),
        cost: GenerationCost::new(cost).expect("a cost"),
        tokens: GenerationTokens::new(prompt, completion, 0, 0, Some(0)).expect("in range"),
        billable_web_search_calls: 0,
    }
}

fn observe(ledger: &mut Ledger, id: &str) -> Sequence {
    let sequence = ledger.reserve_invocation().expect("a free invocation number");
    ledger
        .finish_observed_invocation(
            sequence,
            Duration::from_millis(10),
            DeliveryOutcome::ObservedGeneration,
            &generation(id),
            &origin(),
            None,
        )
        .expect("a generation nothing else claims");
    sequence
}

#[test]
fn a_request_still_in_flight_leaves_the_ledger_unable_to_vouch_for_itself() {
    let (_clock, mut ledger) = ledger();
    let _sequence = ledger.reserve_invocation().expect("a free invocation number");

    let taken = ledger.snapshot();

    assert_eq!(taken.billing, Completeness::Incomplete);
    assert!(!taken.api_duration_complete);
    assert_eq!(
        ledger.billing(),
        Completeness::Complete,
        "the ledger itself has not lost anything yet: only a snapshot taken now is unusable"
    );
}

#[test]
fn a_request_proven_not_to_bill_leaves_the_account_whole() {
    let (_clock, mut ledger) = ledger();
    let sequence = ledger.reserve_invocation().expect("a free invocation number");

    ledger.finish_invocation(sequence, Duration::from_millis(40), DeliveryOutcome::Unbilled);

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Complete);
    assert!(taken.api_duration_complete);
    assert_eq!(taken.api_duration, Duration::from_millis(40));
    assert_eq!(taken.settled_through_sequence, sequence.get());
}

#[test]
fn a_delivery_nobody_can_prove_either_way_is_written_down_as_an_incident() {
    let (_clock, mut ledger) = ledger();
    let sequence = ledger.reserve_invocation().expect("a free invocation number");

    ledger.finish_invocation(sequence, Duration::from_millis(5), DeliveryOutcome::AmbiguousDelivery);

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Incomplete);
    assert_eq!(taken.incidents.len(), 1);
    assert_eq!(taken.incidents[0].kind, IncidentKind::Incomplete);
}

#[test]
fn a_number_the_ledger_never_handed_out_means_it_has_already_lost_track() {
    let (_clock, mut ledger) = ledger();
    let never_reserved = Sequence::new(9).expect("a sequence");

    ledger.finish_invocation(never_reserved, Duration::from_millis(5), DeliveryOutcome::Unbilled);

    assert_eq!(ledger.billing(), Completeness::Incomplete);
    assert!(!ledger.snapshot().api_duration_complete);
}

#[test]
fn the_ledger_keeps_its_first_account_of_an_invocation_it_already_settled() {
    let (_clock, mut ledger) = ledger();
    let sequence = observe(&mut ledger, "1");
    let settled = ledger.snapshot().api_duration;

    ledger
        .finish_observed_invocation(
            sequence,
            Duration::from_millis(500),
            DeliveryOutcome::ObservedGeneration,
            &generation("2"),
            &origin(),
            None,
        )
        .expect("a second account of a finished invocation is not an error");

    let taken = ledger.snapshot();
    assert_eq!(taken.pending.len(), 1);
    assert_eq!(taken.pending[0].id, generation("1"));
    assert_eq!(
        taken.api_duration, settled,
        "a retried hand-back must not bill the same request's time twice"
    );
    assert_eq!(taken.billing, Completeness::Pending);
}

#[test]
fn one_generation_reported_against_two_invocations_is_refused_as_well() {
    let (_clock, mut ledger) = ledger();
    observe(&mut ledger, "1");
    let second = ledger.reserve_invocation().expect("a free invocation number");

    let conflict = ledger.finish_observed_invocation(
        second,
        Duration::from_millis(1),
        DeliveryOutcome::ObservedGeneration,
        &generation("1"),
        &origin(),
        None,
    );

    assert_eq!(conflict, Err(LedgerError::ConflictingIdentity));
}

#[test]
fn a_generation_settles_into_the_model_row_it_named_and_stops_being_waited_on() {
    let (_clock, mut ledger) = ledger();
    observe(&mut ledger, "1");

    ledger
        .apply_generation(&record("1", "anthropic/claude", 0.25, 100, 20))
        .expect("a reportable record");

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Complete);
    assert!(taken.pending.is_empty());
    assert_eq!(taken.models.len(), 1);
    assert_eq!(taken.models[0].model.as_str(), "anthropic/claude");
    assert_eq!(taken.models[0].request_count, Some(1));
    assert_eq!(taken.cost.amount(), 0.25);
    assert_eq!(taken.tokens.input(), 100);
    assert_eq!(taken.tokens.output(), 20);
    assert_eq!(taken.request_count, Some(1));
}

#[test]
fn an_account_for_a_generation_nobody_is_waiting_on_changes_nothing() {
    let (_clock, mut ledger) = ledger();

    ledger
        .apply_generation(&record("77", "anthropic/claude", 5.0, 10, 10))
        .expect("a reportable record");

    let taken = ledger.snapshot();
    assert!(taken.models.is_empty());
    assert_eq!(taken.cost, GenerationCost::FREE);
}

#[test]
fn a_record_a_report_could_not_print_is_refused() {
    let (_clock, mut ledger) = ledger();
    observe(&mut ledger, "1");
    let mut malformed = record("1", "anthropic/claude", 1.0, 1, 1);
    malformed.model = ModelId::new("has a space").expect("a non-empty model id");

    assert_eq!(ledger.apply_generation(&malformed), Err(LedgerError::InvalidRecord));
    assert_eq!(ledger.pending().len(), 1);
}

#[test]
fn model_rows_are_ordered_by_the_invocation_each_one_first_served() {
    let (_clock, mut ledger) = ledger();
    observe(&mut ledger, "1");
    observe(&mut ledger, "2");
    observe(&mut ledger, "3");

    ledger
        .apply_generation(&record("2", "zeta", 1.0, 1, 1))
        .expect("a reportable record");
    ledger
        .apply_generation(&record("3", "alpha", 1.0, 1, 1))
        .expect("a reportable record");
    ledger
        .apply_generation(&record("1", "zeta", 1.0, 1, 1))
        .expect("a reportable record");

    let taken = ledger.snapshot();
    let ordered: Vec<&str> = taken.models.iter().map(|model| model.model.as_str()).collect();
    assert_eq!(
        ordered,
        ["zeta", "alpha"],
        "zeta first served invocation one, so it sorts ahead of alpha even though \
             alpha's account arrived first"
    );
    assert_eq!(taken.models[0].request_count, Some(2));
    assert!(validate(&taken).is_ok());
}

#[test]
fn the_ledger_can_only_watch_so_many_invocations_at_once() {
    let (_clock, mut ledger) = ledger();
    for _ in 0..MAX_ACTIVE_INVOCATIONS {
        ledger.reserve_invocation().expect("a free invocation number");
    }

    assert_eq!(ledger.reserve_invocation(), Err(LedgerError::CapacityExceeded));
}

#[test]
fn more_generations_than_the_ledger_can_wait_on_leave_it_unable_to_vouch() {
    let (_clock, mut ledger) = ledger();
    for index in 0..MAX_PENDING_GENERATIONS {
        observe(&mut ledger, &index.to_string());
    }
    let overflow = ledger.reserve_invocation().expect("a free invocation number");

    let refused = ledger.finish_observed_invocation(
        overflow,
        Duration::from_millis(1),
        DeliveryOutcome::ObservedGeneration,
        &generation("99"),
        &origin(),
        None,
    );

    assert_eq!(refused, Err(LedgerError::CapacityExceeded));
    assert_eq!(ledger.billing(), Completeness::Incomplete);
}

#[test]
fn an_incident_list_that_fills_up_collapses_to_the_latest_moment() {
    let (clock, mut ledger) = ledger();
    for _ in 0..=MAX_USAGE_INCIDENTS {
        clock.advance(Duration::from_millis(1_000));
        ledger.mark_billing_incomplete();
    }

    let taken = ledger.snapshot();
    assert_eq!(taken.incidents.len(), 1);
    assert_eq!(
        taken.incidents[0].occurred_at,
        UnixMillis::new(1_700_000_000_000 + 1_000 * (MAX_USAGE_INCIDENTS as i64 + 1)),
        "the survivor covers every window the incidents it replaced fell in"
    );
}

#[test]
fn two_reports_of_the_same_lost_moment_are_one_incident() {
    let (_clock, mut ledger) = ledger();

    ledger.mark_billing_incomplete();
    ledger.mark_billing_incomplete();

    assert_eq!(ledger.snapshot().incidents.len(), 1);
}

#[test]
fn a_generation_given_up_on_is_marked_at_the_moment_it_was_first_seen() {
    let (clock, mut ledger) = ledger();
    let observed_at = UnixMillis::new(1_700_000_000_000);
    observe(&mut ledger, "1");
    clock.advance(Duration::from_secs(600));

    ledger.reject_pending_generation(&generation("1"));

    let taken = ledger.snapshot();
    assert!(taken.pending.is_empty());
    assert_eq!(taken.billing, Completeness::Incomplete);
    assert_eq!(taken.incidents[0].occurred_at, observed_at);
}

#[test]
fn lines_a_session_committed_are_counted_until_they_stop_fitting() {
    let (_clock, mut ledger) = ledger();

    ledger.record_committed_lines(12, 3).expect("counts that fit");
    assert_eq!(ledger.record_committed_lines(u64::MAX, 0), Err(LedgerError::Overflow));

    let taken = ledger.snapshot();
    assert_eq!(taken.lines_added, 12);
    assert_eq!(taken.lines_removed, 3);
    assert!(!taken.code_complete);
}

#[test]
fn a_restored_ledger_does_not_count_the_same_stretch_of_time_twice() {
    let (clock, mut ledger) = ledger();
    let _anchor = ledger.snapshot();
    clock.advance(Duration::from_secs(300));
    let written = ledger.snapshot();
    assert_eq!(written.wall_duration, Duration::from_secs(300));

    let started_at = UnixMillis::new(1_700_000_000_000);
    let mut reopened = Ledger::fresh(Arc::clone(&clock) as Arc<dyn Clock>);
    reopened
        .restore(&written, Some(started_at))
        .expect("a ledger that adds up");
    clock.advance(Duration::from_secs(60));

    let taken = reopened.snapshot();
    assert_eq!(
        taken.wall_duration,
        Duration::from_secs(360),
        "wall time is recounted from when the session was created, not added to what was stored"
    );
    assert!(taken.wall_duration_complete);
}

#[test]
fn a_session_whose_creation_time_makes_no_sense_gives_up_on_the_wall_clock() {
    let (clock, mut ledger) = ledger();
    let written = ledger.snapshot();
    let mut reopened = Ledger::fresh(Arc::clone(&clock) as Arc<dyn Clock>);

    reopened
        .restore(&written, Some(UnixMillis::new(1_900_000_000_000)))
        .expect("a ledger that adds up");

    assert!(!reopened.snapshot().wall_duration_complete);
}

#[test]
fn a_snapshot_that_is_not_a_ledger_is_refused_rather_than_restored() {
    let (clock, mut ledger) = ledger();
    observe(&mut ledger, "1");
    let mut broken = ledger.snapshot();
    broken.billing = Completeness::Complete;

    let mut reopened = Ledger::fresh(Arc::clone(&clock) as Arc<dyn Clock>);
    assert_eq!(reopened.restore(&broken, None), Err(SnapshotError::Malformed));
    assert_eq!(reopened.billing(), Completeness::Complete);
    assert!(reopened.snapshot().models.is_empty());
}

#[test]
fn a_ledger_is_clean_only_against_the_record_that_was_actually_written() {
    let (_clock, mut ledger) = ledger();
    ledger.record_committed_lines(4, 0).expect("counts that fit");
    let written = ledger.snapshot();
    assert!(ledger.is_dirty());

    ledger.record_committed_lines(1, 0).expect("counts that fit");
    ledger.mark_clean(&written);
    assert!(
        ledger.is_dirty(),
        "something happened while the checkpoint was being written"
    );

    let written_again = ledger.snapshot();
    ledger.mark_clean(&written_again);
    assert!(!ledger.is_dirty());
}

#[test]
fn a_ledger_with_a_request_in_flight_is_never_clean() {
    let (_clock, mut ledger) = ledger();
    let written = ledger.snapshot();
    ledger.reserve_invocation().expect("a free invocation number");

    ledger.mark_clean(&written);

    assert!(ledger.is_dirty());
}

#[test]
fn the_wall_clock_moving_on_its_own_does_not_make_a_ledger_dirty() {
    let (clock, mut ledger) = ledger();
    let written = ledger.snapshot();
    clock.advance(Duration::from_secs(90));

    ledger.mark_clean(&written);

    assert!(!ledger.is_dirty());
}

#[test]
fn a_legacy_ledger_reports_a_total_it_never_claims_to_have_counted() {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_millis(1_700_000_000_000));
    let mut ledger = Ledger::legacy(Arc::clone(&clock) as Arc<dyn Clock>);

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Legacy);
    assert_eq!(taken.request_count, None);
    assert_eq!(taken.tokens.reasoning(), None);

    let report = ledger.report_snapshot().expect("a printable report");
    assert_eq!(report.completeness, Completeness::Legacy);
}

#[test]
fn a_legacy_session_can_be_told_when_it_started_after_the_fact() {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_millis(1_700_000_000_000));
    let mut legacy = Ledger::legacy(Arc::clone(&clock) as Arc<dyn Clock>);
    assert!(!legacy.snapshot().wall_duration_complete);

    legacy.restore_legacy_wall_duration(UnixMillis::new(1_700_000_000_000 - 5_000));
    legacy.restore_legacy_wall_duration(UnixMillis::new(1_900_000_000_000));

    let taken = legacy.snapshot();
    assert!(taken.wall_duration_complete);
    assert_eq!(
        taken.wall_duration,
        Duration::from_secs(5),
        "the moment in the future was left alone"
    );
}

#[test]
fn the_report_a_person_reads_names_the_models_the_ledger_holds() {
    let (clock, mut ledger) = ledger();
    observe(&mut ledger, "1");
    ledger
        .apply_generation(&record("1", "anthropic/claude", 1.5, 300, 40))
        .expect("a reportable record");
    clock.advance(Duration::from_secs(120));

    let report = ledger.report_snapshot().expect("a printable report");

    assert_eq!(report.completeness, Completeness::Complete);
    assert_eq!(report.models.len(), 1);
    assert_eq!(report.models[0].model.as_str(), "anthropic/claude");
    assert_eq!(report.totals.expect("a report with totals").cost.amount(), 1.5);
}

#[test]
fn a_ledger_that_is_emptied_forgets_what_it_was_waiting_on() {
    let (_clock, mut ledger) = ledger();
    observe(&mut ledger, "1");
    ledger.record_committed_lines(9, 9).expect("counts that fit");

    ledger.reset_fresh();

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Complete);
    assert_eq!(taken.next_sequence, Sequence::FIRST);
    assert!(taken.pending.is_empty());
    assert_eq!(taken.lines_added, 0);
    assert!(!ledger.is_dirty());
}

#[test]
fn an_emptied_legacy_ledger_still_declines_to_claim_a_total() {
    let (_clock, mut ledger) = ledger();

    ledger.reset_legacy();

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Legacy);
    assert_eq!(taken.request_count, None);
    assert!(!taken.code_complete);
}

fn completion(generation_id: Option<&str>) -> ProviderCompletion {
    ProviderCompletion {
        generation_id: generation_id.map(generation),
        ..ProviderCompletion::default()
    }
}

fn billing(cost: f64, input: u64, cache_read: u64) -> Billing {
    Billing {
        created_at: GatewayTimestamp::parse("2024-05-01T00:00:00.000Z").expect("an instant"),
        model: ModelId::new("anthropic/claude").expect("a well-formed model id"),
        total_cost: cost,
        input_tokens: input,
        output_tokens: 40,
        cache_read_tokens: cache_read,
        cache_write_tokens: 0,
        reasoning_tokens: Some(0),
        billable_web_search_calls: 0,
    }
}

#[test]
fn a_request_that_came_back_named_is_the_one_the_ledger_can_follow_up_on() {
    let (clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");
    clock.advance(Duration::from_millis(250));

    observation
        .complete(
            &mut ledger,
            HttpStatus::new(200),
            &completion(Some("1")),
            &origin(),
            None,
        )
        .expect("a generation nothing else claims");

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Pending);
    assert_eq!(taken.pending.len(), 1);
    assert_eq!(taken.api_duration, Duration::from_millis(250));
}

#[test]
fn a_request_that_succeeded_without_saying_what_it_was_leaves_a_hole() {
    let (_clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");

    observation
        .complete(&mut ledger, HttpStatus::new(200), &completion(None), &origin(), None)
        .expect("an invocation that can still be handed back");

    assert_eq!(
        ledger.billing(),
        Completeness::Incomplete,
        "something was almost certainly billed that the ledger cannot name"
    );
    assert!(ledger.pending().is_empty());
}

#[test]
fn a_request_the_gateway_refused_billed_nothing() {
    let (_clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");

    observation
        .complete(&mut ledger, HttpStatus::new(429), &completion(None), &origin(), None)
        .expect("an invocation that can still be handed back");

    assert_eq!(ledger.billing(), Completeness::Complete);
}

#[test]
fn a_delivery_the_transport_cannot_vouch_for_outranks_the_status_it_carried() {
    let (_clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");
    let mut answered = completion(Some("1"));
    answered.delivery_ambiguous = true;

    observation
        .complete(&mut ledger, HttpStatus::new(200), &answered, &origin(), None)
        .expect("a generation nothing else claims");

    let taken = ledger.snapshot();
    assert_eq!(
        taken.billing,
        Completeness::Incomplete,
        "an earlier delivery may have billed under an identity trogonai will never see"
    );
    assert_eq!(
        taken.pending.len(),
        1,
        "the identity that did come back is still worth reconciling"
    );
}

#[test]
fn an_identity_the_gateway_contradicted_itself_about_is_not_followed_up_on() {
    let (_clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");
    let mut answered = completion(Some("1"));
    answered.generation_metadata_invalid = true;

    observation
        .complete(&mut ledger, HttpStatus::new(200), &answered, &origin(), None)
        .expect("an invocation that can still be handed back");

    assert_eq!(ledger.billing(), Completeness::Incomplete);
    assert!(ledger.pending().is_empty());
}

#[test]
fn a_price_that_arrived_on_the_stream_settles_the_turn_without_a_second_request() {
    let (_clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");
    let mut answered = completion(Some("1"));
    answered.billing = Some(billing(0.75, 300, 100));

    observation
        .complete(&mut ledger, HttpStatus::new(200), &answered, &origin(), None)
        .expect("a generation nothing else claims");

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Complete);
    assert!(taken.pending.is_empty());
    assert_eq!(taken.cost.amount(), 0.75);
    assert_eq!(taken.tokens.input(), 300);
    assert_eq!(taken.tokens.cache_read(), 100);
}

#[test]
fn a_price_whose_counts_contradict_each_other_is_left_for_reconciliation() {
    let (_clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");
    let mut answered = completion(Some("1"));
    answered.billing = Some(billing(0.75, 10, 40));

    observation
        .complete(&mut ledger, HttpStatus::new(200), &answered, &origin(), None)
        .expect("the turn is not failed by a price the ledger could not take");

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Pending);
    assert_eq!(
        taken.pending.len(),
        1,
        "the generation stays on the list so reconciliation fetches the real price"
    );
    assert_eq!(taken.cost, GenerationCost::FREE);
}

#[test]
fn a_request_that_never_reached_the_gateway_billed_nothing() {
    let (clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");
    clock.advance(Duration::from_millis(90));

    observation.fail(&mut ledger, DeliveryOutcome::Unbilled);

    let taken = ledger.snapshot();
    assert_eq!(taken.billing, Completeness::Complete);
    assert_eq!(taken.api_duration, Duration::from_millis(90));
    assert!(taken.api_duration_complete);
}

#[test]
fn a_request_that_may_have_reached_the_gateway_before_it_broke_leaves_a_hole() {
    let (_clock, mut ledger) = ledger();
    let observation = GatewayObservation::begin(&mut ledger).expect("a free invocation number");

    observation.fail(&mut ledger, DeliveryOutcome::AmbiguousDelivery);

    assert_eq!(ledger.billing(), Completeness::Incomplete);
    assert_eq!(ledger.snapshot().incidents.len(), 1);
}

#[test]
fn an_edit_whose_line_counts_were_never_seen_is_said_so_rather_than_ignored() {
    let (_clock, mut ledger) = ledger();

    ledger.mark_code_incomplete();

    assert!(!ledger.snapshot().code_complete);
    assert!(ledger.is_dirty());
}
