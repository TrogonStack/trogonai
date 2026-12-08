use super::*;
use trogonai_harness_types::{GatewayTimestamp, GenerationTokens};

fn model_id(raw: &str) -> ModelId {
    ModelId::new(raw).expect("a non-empty model")
}

fn tokens(input: u64, output: u64, reasoning: Option<u64>) -> UsageTokens {
    UsageTokens::new(input, output, 2, 1, reasoning).expect("counts that fit")
}

fn cost(amount: f64) -> GenerationCost {
    GenerationCost::new(amount).expect("a cost")
}

fn sequence(number: u64) -> Sequence {
    Sequence::new(number).expect("a sequence that starts at one")
}

fn generation_id(raw: &str) -> GenerationId {
    GenerationId::parse(raw).expect("a well-formed generation id")
}

fn incident(millis: i64) -> Incident {
    Incident {
        occurred_at: UnixMillis::new(millis),
        kind: IncidentKind::Pending,
    }
}

#[test]
fn a_moment_before_the_epoch_is_not_a_moment_anything_happened() {
    let mut incidents = Vec::new();

    let refused = append_incident(&mut incidents, incident(-1));

    assert_eq!(refused, Err(SnapshotError::Malformed));
    assert!(incidents.is_empty());
}

#[test]
fn the_same_incident_written_down_twice_is_one_incident() {
    let mut incidents = Vec::new();

    append_incident(&mut incidents, incident(10)).expect("room for it");
    append_incident(&mut incidents, incident(10)).expect("the same moment");

    assert_eq!(incidents, [incident(10)]);
}

#[test]
fn one_moment_at_a_time_is_kept_until_there_is_no_more_room_for_moments() {
    let mut incidents = Vec::new();
    for step in 0..MAX_USAGE_INCIDENTS {
        append_incident(&mut incidents, incident(10 + step as i64)).expect("room for it");
    }

    append_incident(&mut incidents, incident(5)).expect("a full list still takes it");

    assert_eq!(
        incidents,
        [Incident {
            occurred_at: UnixMillis::new(10 + MAX_USAGE_INCIDENTS as i64 - 1),
            kind: IncidentKind::Incomplete,
        }],
        "a list with no room left keeps the latest moment anything went wrong, which covers \
             every window the ones it replaced fell in"
    );
}

const FIRST_ID: &str = "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV";
const SECOND_ID: &str = "gen_01ARZ3NDEKTSV4RRFFQ69G5FAW";

fn snapshot() -> Snapshot {
    Snapshot {
        billing: Completeness::Complete,
        api_duration_complete: true,
        wall_duration_complete: true,
        code_complete: true,
        next_sequence: sequence(3),
        settled_through_sequence: 2,
        api_duration: Duration::from_millis(1500),
        wall_duration: Duration::from_millis(2500),
        cost: cost(0.25),
        tokens: tokens(8, 3, Some(1)),
        request_count: Some(1),
        billable_web_search_calls: 4,
        lines_added: 10,
        lines_removed: 2,
        models: vec![ModelAggregate {
            model: model_id("rust/provider-model"),
            first_sequence: Sequence::FIRST,
            cost: cost(0.25),
            tokens: tokens(8, 3, Some(1)),
            request_count: Some(1),
            billable_web_search_calls: 4,
        }],
        pending: Vec::new(),
        publication_backlog: Vec::new(),
        incidents: Vec::new(),
    }
}

fn pending(id: &str, sequence_number: u64) -> PendingGeneration {
    PendingGeneration {
        id: generation_id(id),
        sequence: sequence(sequence_number),
        origin: GatewayOrigin::new("https://gateway.example").expect("an origin"),
        team: Some(TeamName::new("a-team").expect("a team")),
        observed_at: Some(UnixMillis::new(1_700_000_000_000)),
    }
}

fn waiting() -> Snapshot {
    let mut waiting = snapshot();
    waiting.billing = Completeness::Pending;
    waiting.pending = vec![pending(FIRST_ID, 2)];
    waiting
}

fn record(id: &str) -> GenerationRecord {
    GenerationRecord {
        id: generation_id(id),
        created_at: GatewayTimestamp::from_millis(42),
        model: model_id("rust/provider-model"),
        cost: cost(0.125),
        tokens: GenerationTokens::new(5, 3, 2, 1, Some(0)).expect("counts that fit"),
        billable_web_search_calls: 1,
    }
}

fn rich(snapshot: &Snapshot) -> String {
    let mut out = String::new();
    write_snapshot(&mut out, snapshot, Shape::Rich).expect("a snapshot that adds up");
    out
}

fn rollback(snapshot: &Snapshot) -> String {
    let mut out = String::new();
    write_snapshot(&mut out, snapshot, Shape::Rollback).expect("a snapshot that adds up");
    out
}

fn read(text: &str) -> Result<Snapshot, SnapshotError> {
    parse_snapshot_value(&serde_json::from_str(text).expect("well-formed JSON"))
}

#[test]
fn a_ledger_survives_being_written_down_and_read_back() {
    let mut original = waiting();
    original.publication_backlog = vec![record(SECOND_ID)];
    original.incidents = vec![Incident {
        occurred_at: UnixMillis::new(1_700_000_000_001),
        kind: IncidentKind::Incomplete,
    }];
    let encoded = rich(&original);
    let restored = read(&encoded).expect("a ledger trogonai just wrote");
    assert_eq!(restored, original);
    assert_eq!(rich(&restored), encoded);
}

#[test]
fn the_rollback_shape_forgets_what_it_cannot_carry() {
    let original = waiting();
    let restored = read(&rollback(&original)).expect("a ledger trogonai just wrote");

    assert!(
        rollback_projection_eql(&original, &restored),
        "a session restored from the older shape has to bill the same",
    );
    assert!(
        original != restored,
        "and it has to admit it no longer counts reasoning or requests",
    );
    assert_eq!(restored.tokens.reasoning(), None);
    assert_eq!(restored.request_count, None);
    assert_eq!(restored.pending[0].observed_at, None);
}

#[test]
fn each_shape_is_recognised_by_its_field_count_alone() {
    let encoded = rollback(&snapshot());
    assert_eq!(
        encoded.matches("\":").count(),
        ROLLBACK_FIELDS + 8,
        "eighteen snapshot fields and eight on the single model row",
    );
    assert_eq!(read(&encoded).map(|read| read.billing), Ok(snapshot().billing));

    let dropped = encoded.replace(",\"lines_removed\":2", "");
    assert_eq!(read(&dropped), Err(SnapshotError::Malformed));
    let added = encoded.replace("{\"billing\"", "{\"unknown\":1,\"billing\"");
    assert_eq!(read(&added), Err(SnapshotError::Malformed));
}

#[test]
fn a_rich_snapshot_has_to_say_which_schema_it_is() {
    let encoded = rich(&snapshot());
    assert!(encoded.starts_with("{\"schema_version\":2,"));
    assert_eq!(
        read(&encoded.replace("\"schema_version\":2", "\"schema_version\":3")),
        Err(SnapshotError::Malformed),
    );
}

#[test]
fn a_settled_sequence_at_or_past_the_next_one_is_not_a_ledger() {
    let mut impossible = snapshot();
    impossible.settled_through_sequence = 3;
    assert_eq!(validate(&impossible), Err(SnapshotError::Malformed));
}

#[test]
fn a_sequence_counts_from_one() {
    assert_eq!(Sequence::new(0), None);
    assert_eq!(Sequence::new(1), Some(Sequence::FIRST));
}

#[test]
fn a_ledger_saying_it_is_complete_cannot_still_be_waiting_on_something() {
    let mut contradictory = waiting();
    contradictory.billing = Completeness::Complete;
    assert_eq!(validate(&contradictory), Err(SnapshotError::Malformed));
}

#[test]
fn a_ledger_saying_it_is_waiting_has_to_be_waiting_on_something() {
    let mut contradictory = snapshot();
    contradictory.billing = Completeness::Pending;
    assert_eq!(validate(&contradictory), Err(SnapshotError::Malformed));
}

#[test]
fn only_the_two_answers_that_name_the_wait_are_held_to_it() {
    for billing in [Completeness::Incomplete, Completeness::Legacy] {
        let mut settled = snapshot();
        settled.billing = billing;
        assert_eq!(validate(&settled), Ok(()), "nothing outstanding is allowed");

        let mut outstanding = waiting();
        outstanding.billing = billing;
        assert_eq!(
            validate(&outstanding),
            Ok(()),
            "so is something outstanding: neither answer claims either way"
        );
    }
}

#[test]
fn a_ledger_whose_rows_do_not_add_up_to_its_totals_is_refused() {
    for tamper in [
        |snapshot: &mut Snapshot| snapshot.tokens = tokens(9, 3, Some(1)),
        |snapshot: &mut Snapshot| snapshot.tokens = tokens(8, 4, Some(1)),
        |snapshot: &mut Snapshot| snapshot.billable_web_search_calls = 5,
        |snapshot: &mut Snapshot| snapshot.request_count = Some(2),
        |snapshot: &mut Snapshot| snapshot.cost = cost(0.5),
    ] {
        let mut tampered = snapshot();
        tamper(&mut tampered);
        assert_eq!(validate(&tampered), Err(SnapshotError::Malformed));
    }
}

#[test]
fn a_cost_total_may_drift_by_a_rounding_error_and_no_further() {
    let mut rounded = snapshot();
    rounded.cost = cost(0.25 + 1e-15);
    assert_eq!(validate(&rounded), Ok(()));
    rounded.cost = cost(0.25 + 1e-9);
    assert_eq!(validate(&rounded), Err(SnapshotError::Malformed));
}

#[test]
fn a_ledger_that_never_counted_reasoning_lets_its_rows_say_nothing_either() {
    let mut silent = snapshot();
    silent.tokens = tokens(8, 3, None);
    silent.request_count = None;
    silent.models[0].tokens = tokens(8, 3, None);
    silent.models[0].request_count = None;
    assert_eq!(validate(&silent), Ok(()));
}

#[test]
fn a_ledger_that_counts_reasoning_is_unsettled_by_a_row_that_does_not() {
    let mut mixed = snapshot();
    mixed.models[0].tokens = tokens(8, 3, None);
    assert_eq!(
        validate(&mixed),
        Err(SnapshotError::Malformed),
        "one row that never reported it makes the total an unknown, not a smaller number",
    );
}

#[test]
fn a_ledger_that_never_counted_reasoning_is_not_contradicted_by_a_row_that_did() {
    let mut mixed = snapshot();
    mixed.tokens = tokens(8, 3, None);
    mixed.request_count = None;
    mixed.models[0].request_count = None;
    assert_eq!(
        validate(&mixed),
        Ok(()),
        "folded usage must be checked against the ledger totals",
    );
}

#[test]
fn two_rows_for_the_same_model_are_refused() {
    let mut doubled = snapshot();
    doubled.tokens = tokens(16, 6, Some(2));
    doubled.cost = cost(0.5);
    doubled.request_count = Some(2);
    doubled.billable_web_search_calls = 8;
    let mut second = doubled.models[0].clone();
    second.first_sequence = sequence(2);
    doubled.models.push(second);
    assert_eq!(validate(&doubled), Err(SnapshotError::Malformed));
}

#[test]
fn rows_out_of_order_are_refused() {
    let mut unordered = snapshot();
    unordered.tokens = tokens(16, 6, Some(2));
    unordered.cost = cost(0.5);
    unordered.request_count = Some(2);
    unordered.billable_web_search_calls = 8;
    unordered.models[0].first_sequence = sequence(2);
    let mut second = unordered.models[0].clone();
    second.model = model_id("provider/other");
    second.first_sequence = sequence(2);
    unordered.models.push(second);
    assert_eq!(
        validate(&unordered),
        Err(SnapshotError::Malformed),
        "the rows order by first invocation, and two rows cannot share one",
    );
}

#[test]
fn a_row_naming_an_invocation_the_session_never_made_is_refused() {
    let mut impossible = snapshot();
    impossible.models[0].first_sequence = sequence(3);
    assert_eq!(validate(&impossible), Err(SnapshotError::Malformed));
}

#[test]
fn two_pending_generations_cannot_share_an_identity_or_an_invocation() {
    let mut duplicated = waiting();
    duplicated.pending.push(pending(FIRST_ID, 1));
    assert_eq!(validate(&duplicated), Err(SnapshotError::Malformed));

    let mut collided = waiting();
    collided.pending.push(pending(SECOND_ID, 2));
    assert_eq!(validate(&collided), Err(SnapshotError::Malformed));
}

#[test]
fn a_backlog_holding_the_same_generation_twice_is_refused() {
    let mut doubled = snapshot();
    doubled.publication_backlog = vec![record(SECOND_ID), record(SECOND_ID)];
    assert_eq!(validate(&doubled), Err(SnapshotError::Malformed));
}

#[test]
fn an_incident_from_before_the_epoch_is_refused() {
    let mut impossible = snapshot();
    impossible.incidents = vec![Incident {
        occurred_at: UnixMillis::new(-1),
        kind: IncidentKind::Pending,
    }];
    assert_eq!(validate(&impossible), Err(SnapshotError::Malformed));
}

#[test]
fn more_rows_than_a_ledger_holds_is_a_capacity_failure_and_not_a_malformed_one() {
    let mut crowded = snapshot();
    crowded.models = (0..=MAX_MODELS)
        .map(|index| ModelAggregate {
            model: model_id(&format!("provider/model-{index}")),
            first_sequence: Sequence::FIRST,
            cost: GenerationCost::FREE,
            tokens: UsageTokens::ZERO,
            request_count: None,
            billable_web_search_calls: 0,
        })
        .collect();
    assert_eq!(validate(&crowded), Err(SnapshotError::CapacityExceeded));
}

#[test]
fn identifiers_past_the_byte_budget_are_a_capacity_failure() {
    let mut crowded = snapshot();
    crowded.cost = GenerationCost::FREE;
    crowded.tokens = UsageTokens::ZERO;
    crowded.request_count = None;
    crowded.billable_web_search_calls = 0;
    crowded.next_sequence = sequence(20);
    crowded.settled_through_sequence = 19;
    crowded.models = (0..9u64)
        .map(|index| ModelAggregate {
            model: model_id(&format!("{}{index:03}", "m".repeat(997))),
            first_sequence: sequence(index + 1),
            cost: GenerationCost::FREE,
            tokens: UsageTokens::ZERO,
            request_count: None,
            billable_web_search_calls: 0,
        })
        .collect();

    assert!(
        crowded.models.iter().all(|model| is_reportable_model(&model.model)),
        "each name on its own is one a report would print"
    );
    assert_eq!(validate(&crowded), Err(SnapshotError::CapacityExceeded));
}

#[test]
fn a_model_a_report_would_not_print_is_refused() {
    let mut unprintable = snapshot();
    unprintable.models[0].model = model_id("rust/provider-model with a space");
    assert_eq!(validate(&unprintable), Err(SnapshotError::Malformed));
}

#[test]
fn an_origin_or_a_team_that_would_not_print_is_not_one() {
    assert_eq!(GatewayOrigin::new(""), None);
    assert_eq!(GatewayOrigin::new("https://gateway example"), None);
    assert_eq!(GatewayOrigin::new("h".repeat(MAX_ORIGIN_BYTES + 1)), None);
    assert_eq!(TeamName::new(""), None);
    assert_eq!(TeamName::new("a team"), None);
    assert_eq!(TeamName::new("t".repeat(MAX_TEAM_BYTES + 1)), None);
}

#[test]
fn a_ledger_with_nothing_outstanding_needs_no_recovery() {
    assert!(!needs_profile_recovery(&snapshot()));
    assert!(needs_profile_recovery(&waiting()));

    let mut unsettled = snapshot();
    unsettled.settled_through_sequence = 1;
    assert!(needs_profile_recovery(&unsettled));

    let mut owed = snapshot();
    owed.publication_backlog = vec![record(SECOND_ID)];
    assert!(needs_profile_recovery(&owed));

    let mut wounded = snapshot();
    wounded.incidents = vec![Incident {
        occurred_at: UnixMillis::new(1),
        kind: IncidentKind::Pending,
    }];
    assert!(needs_profile_recovery(&wounded));
}

#[test]
fn the_billing_projection_ignores_what_a_rollback_cannot_see() {
    let original = snapshot();
    let mut forgetful = original.clone();
    forgetful.tokens = tokens(8, 3, None);
    forgetful.request_count = None;
    forgetful.models[0].tokens = tokens(8, 3, None);
    forgetful.models[0].request_count = None;

    assert!(billing_projection_eql(&original, &forgetful));
    assert!(original != forgetful);
}

#[test]
fn the_rollback_projection_notices_work_the_billing_projection_does_not() {
    let original = snapshot();
    let mut busier = original.clone();
    busier.lines_added = 11;
    assert!(billing_projection_eql(&original, &busier));
    assert!(!rollback_projection_eql(&original, &busier));
}

#[test]
fn a_ledger_that_contradicts_itself_is_never_written_down() {
    let mut contradictory = snapshot();
    contradictory.settled_through_sequence = 9;
    let mut out = String::new();
    assert_eq!(
        write_snapshot(&mut out, &contradictory, Shape::Rollback),
        Err(SnapshotError::Malformed),
    );
    assert!(out.is_empty());
}

#[test]
fn a_stored_count_that_is_not_a_count_is_refused() {
    let encoded = rich(&snapshot());
    for refused in [
        ("\"lines_added\":10", "\"lines_added\":-1"),
        ("\"lines_added\":10", "\"lines_added\":1.5"),
        ("\"total_cost\":0.25", "\"total_cost\":-0.25"),
        ("\"api_duration_complete\":true", "\"api_duration_complete\":1"),
        ("\"billing\":\"complete\"", "\"billing\":\"settled\""),
    ] {
        assert_eq!(
            read(&encoded.replace(refused.0, refused.1)),
            Err(SnapshotError::Malformed),
            "{}",
            refused.1,
        );
    }
}

#[test]
fn a_rich_row_that_left_out_a_count_it_never_reported_is_refused() {
    let encoded = rich(&snapshot());
    assert_eq!(
        read(&encoded.replace(
            ",\"request_count\":1,\"billable_web_search_calls\":4,\"lines_added\"",
            ",\"lines_added\""
        )),
        Err(SnapshotError::Malformed),
        "the field has to be there holding null, because its absence is a different shape",
    );
}

#[test]
fn what_is_not_an_object_is_not_a_ledger() {
    for refused in ["[]", "7", "\"text\"", "null", "true"] {
        assert_eq!(read(refused), Err(SnapshotError::Malformed), "{refused}");
    }
}

#[test]
fn a_team_nobody_owns_is_written_down_as_nobody() {
    let mut unowned = waiting();
    unowned.pending[0].team = None;
    let encoded = rich(&unowned);
    assert!(encoded.contains("\"team\":null"));
    assert_eq!(read(&encoded).expect("a ledger trogonai just wrote"), unowned);
}

fn legacy_usage_json() -> Value {
    serde_json::from_str(
            r#"{"billing":"complete","api_duration_complete":true,"wall_duration_complete":true,"code_complete":true,"next_sequence":2,"settled_through_sequence":1,
"api_duration_ms":10,"wall_duration_ms":20,"total_cost":1,"input_tokens":10,"output_tokens":3,"cache_read_tokens":2,"cache_write_tokens":0,"billable_web_search_calls":0,"lines_added":0,"lines_removed":0,
"models":[{"model":"rust/test1","first_sequence":1,"total_cost":1,"input_tokens":10,"output_tokens":3,"cache_read_tokens":2,"cache_write_tokens":0,"billable_web_search_calls":0}],"pending":[]}"#,
        )
        .expect("well-formed JSON")
}

#[test]
fn legacy_usage_preserves_valid_snapshots_and_refuses_strict_cache_mismatch() {
    let value = legacy_usage_json();
    let strict = parse_snapshot_value(&value).expect("valid rollback ledger");
    let compatible = parse_legacy_snapshot(&value).expect("same ledger through legacy path");
    assert_eq!(strict, compatible);

    for field in ["cache_read_tokens", "cache_write_tokens"] {
        let mut tampered = value.clone();
        let object = tampered.as_object_mut().expect("an object");
        object.insert(field.to_owned(), Value::from(11));
        object
            .get_mut("models")
            .and_then(Value::as_array_mut)
            .and_then(|rows| rows.first_mut())
            .and_then(Value::as_object_mut)
            .expect("one model row")
            .insert(field.to_owned(), Value::from(11));

        let unavailable = parse_legacy_snapshot(&tampered).expect("legacy path");
        validate(&unavailable).expect("the empty legacy ledger still validates");
        assert_eq!(unavailable.billing, Completeness::Legacy);
        assert!(unavailable.models.is_empty());
        assert!(unavailable.pending.is_empty());
        assert_eq!(parse_snapshot_value(&tampered), Err(SnapshotError::Malformed),);
    }
}

#[test]
fn legacy_usage_rejects_rich_snapshots_with_invalid_cache_totals() {
    let strict = read(&rich(&snapshot())).expect("a rich ledger");
    let compatible = parse_legacy_snapshot(&serde_json::from_str(&rich(&strict)).expect("well-formed JSON"))
        .expect("rich ledger through legacy path");
    assert_eq!(strict, compatible);

    let mut rich = serde_json::from_str::<Value>(&rich(&strict)).expect("well-formed JSON");
    let object = rich.as_object_mut().expect("an object");
    object.insert("cache_read_tokens".to_owned(), Value::from(11));
    object
        .get_mut("models")
        .and_then(Value::as_array_mut)
        .and_then(|rows| rows.first_mut())
        .and_then(Value::as_object_mut)
        .expect("one model row")
        .insert("cache_read_tokens".to_owned(), Value::from(11));
    assert_eq!(parse_legacy_snapshot(&rich), Err(SnapshotError::Malformed),);
}

#[test]
fn legacy_usage_does_not_hide_malformed_accounting() {
    let mut value = legacy_usage_json();
    let object = value.as_object_mut().expect("an object");
    object.insert("cache_read_tokens".to_owned(), Value::from(11));
    object
        .get_mut("models")
        .and_then(Value::as_array_mut)
        .and_then(|rows| rows.first_mut())
        .and_then(Value::as_object_mut)
        .expect("one model row")
        .insert("cache_read_tokens".to_owned(), Value::from(11));

    for (field, replacement) in [
        ("total_cost", Value::from(-1.0)),
        ("input_tokens", Value::from(9)),
        ("next_sequence", Value::from(0)),
    ] {
        let mut tampered = value.clone();
        tampered
            .as_object_mut()
            .expect("an object")
            .insert(field.to_owned(), replacement);
        assert_eq!(parse_legacy_snapshot(&tampered), Err(SnapshotError::Malformed),);
        assert_eq!(parse_snapshot_value(&tampered), Err(SnapshotError::Malformed));
    }

    let mut zero_first = value.clone();
    zero_first
        .as_object_mut()
        .expect("an object")
        .get_mut("models")
        .and_then(Value::as_array_mut)
        .and_then(|rows| rows.first_mut())
        .and_then(Value::as_object_mut)
        .expect("one model row")
        .insert("first_sequence".to_owned(), Value::from(0));
    assert_eq!(parse_legacy_snapshot(&zero_first), Err(SnapshotError::Malformed),);
}
