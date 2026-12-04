use super::*;
use trogonai_harness_types::gateway::{GatewayTimestamp, GenerationId};
use trogonai_harness_types::generation::GenerationTokens;

const MS_PER_DAY: i64 = 86_400_000;

fn generation(id: &str, model: &str, created_at_ms: i64, input: u64, output: u64, cost: f64) -> GenerationRecord {
    GenerationRecord {
        id: GenerationId::parse(id).expect("a well-formed generation id"),
        created_at: GatewayTimestamp::from_millis(created_at_ms),
        model: ModelId::new(model).expect("a non-empty model"),
        cost: GenerationCost::new(cost).expect("a cost"),
        tokens: GenerationTokens::new(input, output, 0, 0, Some(0)).expect("counts that fit"),
        billable_web_search_calls: 0,
    }
}

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

#[test]
fn a_window_is_closed_at_its_start_and_open_at_its_end() {
    let now = MS_PER_DAY * 40;
    let facts = [
        generation(
            "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "z/model",
            now - MS_PER_DAY * 30,
            3,
            2,
            1.0,
        ),
        generation("gen_01ARZ3NDEKTSV4RRFFQ69G5FAW", "b/model", now - 1, 5, 5, 2.0),
        generation("gen_01ARZ3NDEKTSV4RRFFQ69G5FAX", "a/model", now - 2, 5, 5, 2.0),
        generation("gen_01ARZ3NDEKTSV4RRFFQ69G5FAY", "excluded/model", now, 100, 100, 100.0),
    ];

    let snapshot = build_rolling_snapshot(Scope::Days30, at(now), Some(at(0)), &facts, &[]).expect("a report");

    assert_eq!(snapshot.coverage, Coverage::Full);
    assert_eq!(
        snapshot.totals.expect("totals").tokens.total(),
        25,
        "the generation exactly at the window start counts and the one at the end does not"
    );
    let names: Vec<&str> = snapshot.models.iter().map(|model| model.model.as_str()).collect();
    assert_eq!(names, ["a/model", "b/model", "z/model"]);
}

#[test]
fn the_same_generation_reported_twice_is_billed_once() {
    let now = MS_PER_DAY * 40;
    let original = generation(
        "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "rust/provider-model",
        now - 1,
        4,
        2,
        0.5,
    );
    let duplicate = original.clone();

    let snapshot =
        build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[original, duplicate], &[]).expect("a report");

    let totals = snapshot.totals.expect("totals");
    assert_eq!(totals.tokens.total(), 6);
    assert_eq!(totals.requests, Some(1));
    assert_eq!(snapshot.completeness, Completeness::Complete);
}

#[test]
fn one_identity_with_two_different_accounts_fails_closed() {
    let now = MS_PER_DAY * 40;
    let original = generation(
        "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "rust/provider-model",
        now - 1,
        4,
        2,
        0.5,
    );
    let mut conflict = original.clone();
    conflict.tokens = GenerationTokens::new(4, 3, 0, 0, Some(0)).expect("counts that fit");

    let snapshot =
        build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[original, conflict], &[]).expect("a report");

    assert_eq!(snapshot.completeness, Completeness::Incomplete);
    assert_eq!(
        snapshot.totals.expect("totals").tokens.total(),
        6,
        "the first account stands; the second only costs the report its confidence"
    );
}

#[test]
fn an_unreconciled_generation_leaves_the_window_pending() {
    let now = MS_PER_DAY * 40;
    let fact = generation(
        "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "rust/provider-model",
        now - 1,
        4,
        2,
        0.5,
    );
    let incidents = [Incident {
        occurred_at: at(now - 1),
        kind: IncidentKind::Pending,
    }];

    let snapshot = build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[fact], &incidents).expect("a report");

    assert_eq!(snapshot.completeness, Completeness::Pending);
    assert_eq!(snapshot.totals.expect("totals").tokens.total(), 6);
}

#[test]
fn a_lost_record_outweighs_an_unreconciled_one_whatever_the_order() {
    let now = MS_PER_DAY * 40;
    let pending = Incident {
        occurred_at: at(now - 2),
        kind: IncidentKind::Pending,
    };
    let lost = Incident {
        occurred_at: at(now - 1),
        kind: IncidentKind::Incomplete,
    };

    for incidents in [[pending, lost], [lost, pending]] {
        let snapshot = build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[], &incidents).expect("a report");
        assert_eq!(snapshot.completeness, Completeness::Incomplete);
    }
}

#[test]
fn an_incident_outside_the_window_says_nothing_about_it() {
    let now = MS_PER_DAY * 40;
    let incidents = [
        Incident {
            occurred_at: at(now - MS_PER_DAY - 1),
            kind: IncidentKind::Incomplete,
        },
        Incident {
            occurred_at: at(now),
            kind: IncidentKind::Incomplete,
        },
    ];

    let snapshot = build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[], &incidents).expect("a report");

    assert_eq!(snapshot.completeness, Completeness::Complete);
}

#[test]
fn never_having_watched_is_not_the_same_as_having_watched_nothing() {
    let now = MS_PER_DAY * 40;

    let unstarted = build_rolling_snapshot(Scope::Days7, at(now), None, &[], &[]).expect("a report");
    assert_eq!(unstarted.coverage, Coverage::NotStarted);
    assert_eq!(unstarted.completeness, Completeness::Complete);
    assert!(unstarted.totals.is_none());

    let measured =
        build_rolling_snapshot(Scope::Days7, at(now), Some(at(now - MS_PER_DAY)), &[], &[]).expect("a report");
    assert_eq!(measured.coverage, Coverage::Partial);
    assert_eq!(measured.totals.expect("totals").tokens.total(), 0);
}

#[test]
fn watching_that_starts_after_the_report_has_not_started() {
    let now = MS_PER_DAY * 40;

    let snapshot = build_rolling_snapshot(Scope::Days7, at(now), Some(at(now + 1)), &[], &[]).expect("a report");

    assert_eq!(snapshot.coverage, Coverage::NotStarted);
    assert!(snapshot.coverage_started_at.is_none());
    assert!(snapshot.totals.is_none());
}

#[test]
fn a_window_nobody_watched_still_reports_what_went_wrong_in_it() {
    let now = MS_PER_DAY * 40;
    let incidents = [Incident {
        occurred_at: at(now - 1),
        kind: IncidentKind::Incomplete,
    }];

    let snapshot = build_rolling_snapshot(Scope::Days7, at(now), None, &[], &incidents).expect("a report");

    assert_eq!(snapshot.coverage, Coverage::NotStarted);
    assert_eq!(snapshot.completeness, Completeness::Incomplete);
    assert!(snapshot.totals.is_none());
}

#[test]
fn one_generation_that_said_nothing_about_reasoning_unsettles_the_whole_total() {
    let now = MS_PER_DAY * 40;
    let mut silent = generation("gen_01ARZ3NDEKTSV4RRFFQ69G5FAV", "a/model", now - 2, 1, 10, 0.0);
    silent.tokens = GenerationTokens::new(1, 10, 0, 0, None).expect("counts that fit");
    let reported = {
        let mut fact = generation("gen_01ARZ3NDEKTSV4RRFFQ69G5FAW", "a/model", now - 1, 1, 0, 0.0);
        fact.tokens = GenerationTokens::new(1, 20, 0, 0, Some(5)).expect("counts that fit");
        fact
    };

    let snapshot =
        build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[silent, reported], &[]).expect("a report");

    let totals = snapshot.totals.expect("totals");
    assert_eq!(totals.tokens.reasoning(), None);
    assert_eq!(
        totals.tokens.output(),
        35,
        "the tokens are still counted even when the reasoning share of them is not"
    );
}

#[test]
fn a_generation_whose_model_would_not_print_is_refused() {
    let now = MS_PER_DAY * 40;
    let mut fact = generation(
        "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "rust/provider-model",
        now - 1,
        1,
        1,
        0.0,
    );
    fact.model = ModelId::new("rust/provider-model with a space").expect("a non-empty model");

    assert_eq!(
        build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[fact], &[]),
        Err(BuildError::InvalidGenerationFact)
    );
}

#[test]
fn a_generation_from_before_the_epoch_is_refused_even_outside_the_window() {
    let now = MS_PER_DAY * 40;
    let mut fact = generation(
        "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "rust/provider-model",
        now - 1,
        1,
        1,
        0.0,
    );
    fact.created_at = GatewayTimestamp::from_millis(-1);

    assert_eq!(
        build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &[fact], &[]),
        Err(BuildError::InvalidGenerationFact)
    );
}

#[test]
fn a_report_breaks_down_only_so_many_models() {
    let now = MS_PER_DAY * 40;
    let mut facts = Vec::new();
    for index in 0..=MAX_MODELS {
        let mut fact = generation(
            "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "rust/provider-model",
            now - 1,
            1,
            1,
            0.0,
        );
        fact.id = GenerationId::parse(&format!("gen_{index:0>26}")).expect("a well-formed id");
        fact.model = ModelId::new(format!("provider/model-{index}")).expect("a model");
        facts.push(fact);
    }

    assert_eq!(
        build_rolling_snapshot(Scope::Hours24, at(now), Some(at(0)), &facts, &[]),
        Err(BuildError::UsageCapacityExceeded)
    );
}

#[test]
fn the_session_scope_is_not_a_window_a_rolling_report_can_open() {
    assert_eq!(
        build_rolling_snapshot(Scope::Session, at(0), None, &[], &[]),
        Err(BuildError::InvalidSnapshotTime)
    );
}

fn activity() -> SessionActivity {
    SessionActivity {
        api_duration_complete: true,
        wall_duration_complete: false,
        code_complete: true,
        api_duration: Duration::from_millis(1_200),
        wall_duration: Duration::from_millis(3_400),
        lines_added: 5,
        lines_removed: 2,
    }
}

fn session_source(completeness: Completeness) -> SessionSource<'static> {
    SessionSource {
        snapshot_time: at(200),
        session_started_at: at(100),
        completeness,
        tokens: UsageTokens::ZERO,
        requests: None,
        cost: GenerationCost::FREE,
        models: &[],
        activity: activity(),
    }
}

#[test]
fn a_session_that_cannot_account_for_itself_still_reports_what_it_knows() {
    for completeness in [Completeness::Pending, Completeness::Incomplete] {
        let snapshot = build_session_snapshot(&session_source(completeness)).expect("a report");
        assert_eq!(snapshot.totals.expect("totals").tokens.total(), 0);
        assert_eq!(snapshot.session_activity, Some(activity()));
        assert_eq!(snapshot.completeness, completeness);
    }
}

#[test]
fn a_session_from_before_usage_accounting_reports_activity_and_no_totals() {
    let snapshot = build_session_snapshot(&session_source(Completeness::Legacy)).expect("a report");

    assert!(snapshot.totals.is_none());
    assert_eq!(snapshot.session_activity, Some(activity()));
    assert_eq!(snapshot.coverage, Coverage::Full);
}

#[test]
fn a_session_that_started_after_it_ended_is_not_a_session() {
    let mut source = session_source(Completeness::Complete);
    source.session_started_at = at(300);

    assert_eq!(build_session_snapshot(&source), Err(BuildError::InvalidSnapshotTime));
}

#[test]
fn a_session_report_keeps_the_ledgers_arithmetic_rather_than_redoing_it() {
    let models = [SessionModelSource {
        model: ModelId::new("rust/provider-model").expect("a model"),
        tokens: UsageTokens::new(3, 4, 0, 0, None).expect("counts that fit"),
        requests: Some(1),
        cost: GenerationCost::new(0.25).expect("a cost"),
    }];
    let mut source = session_source(Completeness::Complete);
    source.models = &models;
    source.tokens = UsageTokens::new(30, 40, 0, 0, None).expect("counts that fit");
    source.cost = GenerationCost::new(2.5).expect("a cost");

    let snapshot = build_session_snapshot(&source).expect("a report");

    let totals = snapshot.totals.expect("totals");
    assert_eq!(
        totals.tokens.total(),
        70,
        "the ledger's own total stands even though the model rows do not add up to it"
    );
    assert_eq!(totals.cost.amount(), 2.5);
    assert_eq!(snapshot.models.len(), 1);
}

#[test]
fn a_session_model_that_would_not_print_is_refused() {
    let models = [SessionModelSource {
        model: ModelId::new("rust/provider-model\u{7f}").expect("a model"),
        tokens: UsageTokens::ZERO,
        requests: None,
        cost: GenerationCost::FREE,
    }];
    let mut source = session_source(Completeness::Complete);
    source.models = &models;

    assert_eq!(build_session_snapshot(&source), Err(BuildError::InvalidGenerationFact));
}

#[test]
fn cache_counts_have_to_fit_inside_the_input_total_together() {
    assert!(UsageTokens::new(5, 0, 4, 1, None).is_some());
    assert!(
        UsageTokens::new(5, 0, 4, 4, None).is_none(),
        "each item fits within its individual bound"
    );
}

#[test]
fn reasoning_cannot_outweigh_the_output_it_is_part_of() {
    assert!(UsageTokens::new(0, 5, 0, 0, Some(5)).is_some());
    assert!(UsageTokens::new(0, 5, 0, 0, Some(6)).is_none());
}

#[test]
fn the_scopes_step_through_each_other_and_stop_at_the_ends() {
    assert_eq!(Scope::Session.previous(), Scope::Session);
    assert_eq!(Scope::Session.next(), Scope::Hours24);
    assert_eq!(Scope::Hours24.next(), Scope::Days7);
    assert_eq!(Scope::Days7.next(), Scope::Days30);
    assert_eq!(Scope::Days30.next(), Scope::Days30);
    assert_eq!(Scope::Days30.previous(), Scope::Days7);
    assert_eq!(Scope::Days7.previous(), Scope::Hours24);
    assert_eq!(Scope::Hours24.previous(), Scope::Session);
}

#[test]
fn the_session_scope_is_the_default_and_so_has_nothing_to_type() {
    assert_eq!(Scope::Session.cli_value(), None);
    assert_eq!(Scope::Hours24.cli_value(), Some("24h"));
    assert_eq!(Scope::Days7.cli_value(), Some("7d"));
    assert_eq!(Scope::Days30.cli_value(), Some("30d"));
    assert_eq!(Scope::Session.label(), "Session");
    assert_eq!(Scope::Days30.to_string(), "30 days");
}

#[test]
fn a_moment_is_named_by_its_utc_date() {
    assert_eq!(utc_date_label(at(0)).as_deref(), Some("Jan 1, 1970"));
    assert_eq!(utc_date_label(at(1_700_000_000_000)).as_deref(), Some("Nov 14, 2023"));
    assert_eq!(
        utc_date_label(at(MS_PER_DAY - 1)).as_deref(),
        Some("Jan 1, 1970"),
        "a moment late in a day is still that day"
    );
}

#[test]
fn a_moment_before_the_epoch_has_no_date_worth_printing() {
    assert_eq!(utc_date_label(at(-1)), None);
    assert_eq!(UNKNOWN_DATE, "Unknown");
}

#[test]
fn a_marker_and_an_incident_are_refused_before_the_epoch() {
    let id = GenerationId::parse("gen_01ARZ3NDEKTSV4RRFFQ69G5FAV").expect("an id");
    assert!(
        PendingMarker {
            id: id.clone(),
            observed_at: at(0),
        }
        .is_valid()
    );
    assert!(
        !PendingMarker {
            id,
            observed_at: at(-1),
        }
        .is_valid()
    );
    assert!(
        Incident {
            occurred_at: at(0),
            kind: IncidentKind::Pending,
        }
        .is_valid()
    );
    assert!(
        !Incident {
            occurred_at: at(-1),
            kind: IncidentKind::Incomplete,
        }
        .is_valid()
    );
}
