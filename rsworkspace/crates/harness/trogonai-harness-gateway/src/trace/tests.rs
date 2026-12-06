use super::*;

fn call(millis: u64) -> TracedNetworkCall {
    TracedNetworkCall::new(
        NetworkCallKind::Gateway,
        SystemTime::UNIX_EPOCH,
        Duration::from_millis(millis),
    )
}

#[test]
fn the_ring_keeps_the_most_recent_calls_in_the_order_they_happened() {
    let mut trace = NetworkTrace::new();
    for index in 0..TRACE_CAPACITY as u64 + 5 {
        trace.record(call(index).asking("anthropic/claude-opus-5"));
    }

    assert_eq!(trace.len(), TRACE_CAPACITY);
    assert_eq!(trace.calls()[0].duration(), Duration::from_millis(5));
    assert_eq!(
        trace.calls()[TRACE_CAPACITY - 1].duration(),
        Duration::from_millis(TRACE_CAPACITY as u64 + 4)
    );
}

#[test]
fn lifetime_totals_and_turn_rollups_survive_call_eviction() {
    let mut trace = NetworkTrace::new();
    for index in 0..TRACE_CAPACITY as u64 + 5 {
        let turn = NonZeroU64::new(if index < 2 { 1 } else { 2 });
        let mut recorded = TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            SystemTime::UNIX_EPOCH + Duration::from_secs(index + 1),
            Duration::from_millis(10),
        )
        .from(CallOrigin {
            turn,
            step: None,
            subagent: NonZeroU64::new(u64::from(index == 1)),
        });
        if index == 0 {
            recorded = recorded.answered(HttpStatus::new(500), 0);
        }
        trace.record(recorded);
    }

    let stats = trace.lifetime_stats();
    assert_eq!(stats.total_calls, TRACE_CAPACITY as u64 + 5);
    assert_eq!(stats.ok_calls, TRACE_CAPACITY as u64 + 4);
    assert_eq!(stats.error_calls, 1);
    assert_eq!(
        stats.total_duration,
        Duration::from_millis((TRACE_CAPACITY as u64 + 5) * 10)
    );
    assert_eq!(trace.calls().len(), TRACE_CAPACITY);

    let rollups = trace.turn_rollups();
    assert_eq!(rollups[0].turn, NonZeroU64::new(1).unwrap());
    assert_eq!(rollups[0].calls, 2);
    assert_eq!(rollups[0].error_calls, 1);
    assert_eq!(rollups[0].subagent_calls, 1);
    assert_eq!(rollups[1].calls, TRACE_CAPACITY as u64 + 3);
}

#[test]
fn turn_rollups_evict_oldest_and_return_the_recent_tail_sorted() {
    let mut trace = NetworkTrace::new();
    for turn in 1..=TURN_ROLLUP_CAPACITY as u64 + 2 {
        trace.record(call(turn).from(CallOrigin {
            turn: NonZeroU64::new(turn),
            step: None,
            subagent: None,
        }));
    }

    let rollups = trace.turn_rollups();
    assert_eq!(rollups.len(), TURN_ROLLUP_CAPACITY);
    assert_eq!(rollups[0].turn.get(), 3);
    assert_eq!(rollups.last().unwrap().turn.get(), 18);
    assert!(rollups.windows(2).all(|pair| pair[0].turn < pair[1].turn));
    assert_eq!(trace.lifetime_stats().evicted_turns, 2);

    trace.clear();
    assert_eq!(trace.lifetime_stats(), NetworkLifetimeStats::default());
    assert!(trace.turn_rollups().is_empty());
}

fn in_turn(turn: u64) -> CallOrigin {
    CallOrigin {
        turn: NonZeroU64::new(turn),
        step: NonZeroU64::new(1),
        subagent: None,
    }
}

#[test]
fn a_retried_model_call_counts_once_as_a_call_and_twice_as_a_request() {
    let mut trace = NetworkTrace::new();
    trace.record(
        call(1)
            .from(in_turn(1))
            .serving(ModelPurpose::Agent)
            .answered(HttpStatus::new(429), 0),
    );
    trace.record(
        call(1)
            .from(in_turn(1))
            .serving(ModelPurpose::Agent)
            .nth_attempt(NonZeroU32::MIN.saturating_add(1)),
    );

    let rollup = trace.turn_rollups()[0];
    assert_eq!(rollup.model_calls.get(ModelPurpose::Agent), 1);
    assert_eq!(rollup.model_calls.total(), 1);
    assert_eq!(rollup.model_calls.requests(), 2);
    assert_eq!(rollup.error_calls, 1);
    assert_eq!(trace.lifetime_stats().model_calls.requests(), 2);
}

#[test]
fn model_calls_are_counted_by_what_they_were_made_for() {
    let mut trace = NetworkTrace::new();
    for purpose in [ModelPurpose::Agent, ModelPurpose::Agent, ModelPurpose::PermissionReview] {
        trace.record(call(1).from(in_turn(1)).serving(purpose));
    }
    // Compaction between turns belongs to the session, not to a turn.
    trace.record(call(1).serving(ModelPurpose::Compaction));

    let rollup = trace.turn_rollups()[0];
    assert_eq!(rollup.model_calls.get(ModelPurpose::Agent), 2);
    assert_eq!(rollup.model_calls.get(ModelPurpose::PermissionReview), 1);
    assert_eq!(rollup.model_calls.get(ModelPurpose::Compaction), 0);
    let lifetime = trace.lifetime_stats();
    assert_eq!(lifetime.model_calls.get(ModelPurpose::Compaction), 1);
    assert_eq!(lifetime.model_calls.total(), 4);
}

#[test]
fn a_call_that_names_no_purpose_is_not_counted_as_a_model_call() {
    let mut trace = NetworkTrace::new();
    trace.record(
        TracedNetworkCall::new(
            NetworkCallKind::WebFetchTarget,
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(1),
        )
        .from(in_turn(1)),
    );

    let rollup = trace.turn_rollups()[0];
    assert_eq!(rollup.calls, 1);
    assert_eq!(rollup.model_calls.requests(), 0);
    assert_eq!(rollup.model_calls.total(), 0);
}

#[test]
fn asking_for_fewer_calls_than_were_made_answers_with_the_recent_ones() {
    let mut trace = NetworkTrace::new();
    for index in 0..10 {
        trace.record(call(index));
    }

    let latest = trace.latest(4);
    assert_eq!(latest.len(), 4);
    assert_eq!(latest[0].duration(), Duration::from_millis(6));
    assert_eq!(latest[3].duration(), Duration::from_millis(9));
}

#[test]
fn a_call_nobody_diagnosed_says_so_rather_than_holding_two_empty_strings() {
    let recorded = call(1);
    assert!(recorded.diagnostics().is_none());
    assert!(recorded.failure().is_none());
    assert!(recorded.stop_reason().is_none());
    assert!(recorded.status().is_none(), "no answer is not status zero");
}

#[test]
fn a_refusal_about_no_field_still_records_the_shape_that_was_refused() {
    let mut trace = NetworkTrace::new();
    trace.record(
        call(1)
            .answered(HttpStatus::new(402), 64)
            .diagnosed(None, "bytes=2 prompt=missing"),
    );

    let diagnostics = trace.calls()[0].diagnostics().expect("a diagnosed call");
    assert_eq!(diagnostics.schema, None);
    assert_eq!(diagnostics.request_shape.text(), "bytes=2 prompt=missing");
}

#[test]
fn a_long_diagnostic_is_clipped_and_its_real_size_kept() {
    let schema = "s".repeat(MAX_SCHEMA_DIAGNOSTIC_BYTES + 8);
    let shape = "r".repeat(MAX_REQUEST_SHAPE_BYTES + 8);
    let mut trace = NetworkTrace::new();
    trace.record(
        call(1)
            .answered(HttpStatus::new(400), 512)
            .diagnosed(Some(&schema), &shape),
    );

    let recorded = &trace.calls()[0];
    let diagnostics = recorded.diagnostics().expect("a diagnosed call");
    let complaint = diagnostics.schema.as_ref().expect("a named field");
    assert_eq!(complaint.text().len(), MAX_SCHEMA_DIAGNOSTIC_BYTES);
    assert_eq!(complaint.total_bytes(), schema.len());
    assert_eq!(diagnostics.request_shape.text().len(), MAX_REQUEST_SHAPE_BYTES);
    assert!(diagnostics.request_shape.text().starts_with('r'));
    assert_eq!(recorded.status(), Some(HttpStatus::new(400)));
}

#[test]
fn a_call_that_searched_nothing_is_told_apart_from_one_that_never_searched() {
    assert_eq!(call(1).web_search_requests(), None);
    assert_eq!(call(1).searching(0).web_search_requests(), Some(0));
    assert_eq!(call(1).searching(3).web_search_requests(), Some(3));
}

#[test]
fn an_unattributed_call_carries_no_zeroed_identifiers() {
    let origin = call(1).origin();
    assert_eq!(origin.turn, None);
    assert_eq!(origin.step, None);
    assert_eq!(origin.subagent, None);
}
