use super::{
    Captured, LoadCapturedError, LoadConversationError, MAX_SIDECAR_BYTES, PrivateStore, RecoverableCorruptionError,
    RestoreOutcome, SIDECAR_FILE, SidecarError, Unreadable, WriteError, capture, check_encoded, decode, encode,
    has_recoverable_corruption, load_captured, load_conversation, restore_captured, restore_if_matching, write,
    write_encoded,
};
use crate::report::{Completeness, Incident, IncidentKind, UsageTokens};
use crate::session::usage::{ModelAggregate, PendingGeneration, Sequence, Snapshot};
use futures_executor::block_on;
use std::sync::Arc;
use std::time::Duration;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{GenerationCost, GenerationId, ModelId};

const SESSION: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn tokens(reasoning: Option<u64>) -> UsageTokens {
    UsageTokens::new(8, 3, 2, 1, reasoning).expect("counts that fit")
}

fn snapshot() -> Snapshot {
    Snapshot {
        billing: Completeness::Pending,
        api_duration_complete: true,
        wall_duration_complete: true,
        code_complete: true,
        next_sequence: Sequence::new(3).expect("a sequence"),
        settled_through_sequence: 2,
        api_duration: Duration::from_millis(1500),
        wall_duration: Duration::from_millis(2500),
        cost: GenerationCost::new(0.25).expect("a cost"),
        tokens: tokens(None),
        request_count: None,
        billable_web_search_calls: 4,
        lines_added: 10,
        lines_removed: 2,
        models: vec![ModelAggregate {
            model: ModelId::new("rust/provider-model").expect("a model"),
            first_sequence: Sequence::FIRST,
            cost: GenerationCost::new(0.25).expect("a cost"),
            tokens: tokens(None),
            request_count: None,
            billable_web_search_calls: 4,
        }],
        pending: vec![PendingGeneration {
            id: GenerationId::parse("gen_01ARZ3NDEKTSV4RRFFQ69G5FAV").expect("an id"),
            sequence: Sequence::new(2).expect("a sequence"),
            origin: crate::session::usage::GatewayOrigin::new("https://gateway.example").expect("an origin"),
            team: None,
            observed_at: None,
        }],
        publication_backlog: Vec::new(),
        incidents: Vec::new(),
    }
}

fn rich() -> Snapshot {
    let mut rich = snapshot();
    rich.tokens = tokens(Some(1));
    rich.request_count = Some(7);
    rich.models[0].tokens = tokens(Some(1));
    rich.models[0].request_count = Some(7);
    rich.pending[0].observed_at = Some(UnixMillis::new(1_700_000_000_000));
    rich
}

fn captured_from(session_id: &str, snapshot: &Snapshot) -> Captured {
    Captured::Encoded(
        encode(session_id, snapshot)
            .expect("a snapshot that encodes")
            .into_bytes(),
    )
}

fn restore(captured: &Captured, durable: &mut Snapshot) -> RestoreOutcome {
    restore_captured(&Tracer::disabled(), captured, SESSION, 1_700_000_000_000, durable).expect("room to record a gap")
}

#[test]
fn what_is_written_is_what_is_read_back() {
    let encoded = encode(SESSION, &rich()).expect("a snapshot that encodes");

    assert!(encoded.starts_with("{\"schema_version\":1,\"session_id\":\"01ARZ"));
    assert_eq!(check_encoded(&encoded), Ok(()));
    assert_eq!(decode(encoded.as_bytes()).expect("a sidecar").snapshot, rich());
    assert_eq!(SIDECAR_FILE, "usage-v2.json");
}

#[test]
fn the_frozen_ledger_takes_only_what_it_could_not_carry() {
    let mut durable = snapshot();

    let outcome = restore(&captured_from(SESSION, &rich()), &mut durable);

    assert_eq!(outcome, RestoreOutcome::Restored);
    assert_eq!(durable.tokens.reasoning(), Some(1));
    assert_eq!(durable.request_count, Some(7));
    assert_eq!(durable.models[0].tokens.reasoning(), Some(1));
    assert_eq!(durable.models[0].request_count, Some(7));
    assert_eq!(durable.pending[0].observed_at, Some(UnixMillis::new(1_700_000_000_000)));
    assert!(durable.incidents.is_empty());
}

#[test]
fn a_ledger_the_sidecar_agrees_with_entirely_is_replaced_by_it() {
    let mut rich_durable = rich();
    rich_durable.incidents = vec![Incident {
        occurred_at: UnixMillis::new(5),
        kind: IncidentKind::Pending,
    }];

    let mut durable = rich();
    let outcome = restore(&captured_from(SESSION, &rich_durable), &mut durable);

    assert_eq!(outcome, RestoreOutcome::Restored);
    assert_eq!(durable, rich_durable);
}

#[test]
fn a_sidecar_that_bills_differently_is_set_aside_and_the_window_marked() {
    let mut billed_more = rich();
    billed_more.billable_web_search_calls = 5;
    billed_more.models[0].billable_web_search_calls = 5;
    let mut durable = snapshot();

    let outcome = restore(&captured_from(SESSION, &billed_more), &mut durable);

    assert_eq!(outcome, RestoreOutcome::Mismatched);
    assert_eq!(durable.tokens.reasoning(), None);
    assert_eq!(durable.request_count, None);
    assert_eq!(
        durable.incidents,
        [Incident {
            occurred_at: UnixMillis::new(1_700_000_000_000),
            kind: IncidentKind::Incomplete,
        }]
    );
}

#[test]
fn rich_state_that_is_not_there_is_a_gap_rather_than_a_silence() {
    for captured in [
        Captured::Missing,
        Captured::Invalid(Unreadable::Oversized),
        Captured::Encoded(b"{".to_vec()),
        captured_from("another-session", &rich()),
    ] {
        let mut durable = snapshot();

        let outcome = restore(&captured, &mut durable);

        assert!(
            matches!(outcome, RestoreOutcome::Missing | RestoreOutcome::Invalid),
            "for {captured:?}"
        );
        assert_eq!(
            durable.incidents,
            [Incident {
                occurred_at: UnixMillis::new(1_700_000_000_000),
                kind: IncidentKind::Incomplete,
            }],
            "for {captured:?}"
        );
    }
}

#[test]
fn a_session_that_has_been_billed_for_nothing_has_no_gap_to_mark() {
    let mut durable = snapshot();
    durable.next_sequence = Sequence::FIRST;
    durable.settled_through_sequence = 0;

    let outcome = restore(&Captured::Missing, &mut durable);

    assert_eq!(outcome, RestoreOutcome::Missing);
    assert!(durable.incidents.is_empty());
}

#[test]
fn a_gap_is_marked_at_the_epoch_rather_than_before_it() {
    let mut durable = snapshot();

    let outcome = restore_captured(&Tracer::disabled(), &Captured::Missing, SESSION, -1, &mut durable)
        .expect("room to record a gap");

    assert_eq!(outcome, RestoreOutcome::Missing);
    assert_eq!(durable.incidents[0].occurred_at, UnixMillis::new(0));
}

#[test]
fn a_sidecar_is_the_shape_it_says_it_is_or_it_is_not_one() {
    for payload in [
        &b""[..],
        b"not json",
        b"[]",
        b"{\"schema_version\":1,\"session_id\":\"a\"}",
        b"{\"schema_version\":2,\"session_id\":\"a\",\"snapshot\":{\"schema_version\":1}}",
        b"{\"schema_version\":1,\"session_id\":\"\",\"snapshot\":{\"schema_version\":1}}",
        b"{\"schema_version\":1,\"session_id\":1,\"snapshot\":{\"schema_version\":1}}",
        b"{\"schema_version\":1,\"session_id\":\"a\",\"snapshot\":{}}",
        b"{\"schema_version\":1,\"session_id\":\"a\",\"snapshot\":1}",
        b"{\"schema_version\":1,\"session_id\":\"a\",\"snapshot\":{\"schema_version\":1},\"extra\":1}",
    ] {
        assert!(
            matches!(decode(payload), Err(SidecarError::Invalid | SidecarError::WrongSize)),
            "for {:?}",
            String::from_utf8_lossy(payload),
        );
    }
}

#[test]
fn a_sidecar_larger_than_one_may_be_is_not_written_or_read() {
    let oversized = vec![b'x'; MAX_SIDECAR_BYTES + 1];

    assert_eq!(decode(&oversized), Err(SidecarError::WrongSize));
    assert_eq!(check_encoded(""), Err(SidecarError::WrongSize));
}

fn session_dir() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::new();
    (Arc::clone(&dir), PrivateStore::new(dir))
}

#[test]
fn what_a_session_spent_is_written_beside_it_and_read_back() {
    let (dir, store) = session_dir();
    let written = snapshot();

    block_on(write(&store, SESSION, &written)).expect("the session directory takes it");

    assert_eq!(dir.mode_of(SIDECAR_FILE), Some(Mode::PRIVATE_FILE));
    let expected = encode(SESSION, &written).expect("a snapshot that encodes");
    assert_eq!(block_on(capture(&store)), Captured::Encoded(expected.into_bytes()));
}

#[test]
fn a_session_that_never_wrote_a_sidecar_is_told_apart_from_one_that_wrote_a_bad_one() {
    let (dir, store) = session_dir();
    assert_eq!(block_on(capture(&store)), Captured::Missing);

    dir.put_file(SIDECAR_FILE, b"not a sidecar".to_vec(), Mode::PRIVATE_FILE);
    assert!(matches!(block_on(capture(&store)), Captured::Encoded(_)));
}

/// The one word a trace line carries for a sidecar that was not believed.
fn reason(captured: &Captured) -> Option<&'static str> {
    match captured {
        Captured::Invalid(unreadable) => Some(unreadable.reason()),
        Captured::Missing | Captured::Encoded(_) => None,
    }
}

#[test]
fn a_sidecar_anybody_could_have_written_is_not_read() {
    let (dir, store) = session_dir();
    dir.put_file(SIDECAR_FILE, b"{}".to_vec(), Mode::new(0o644));

    let captured = block_on(capture(&store));
    assert_eq!(captured, Captured::Invalid(Unreadable::UnsafeInitialShape));
    assert_eq!(reason(&captured), Some("unsafe_initial_shape"));
}

#[test]
fn a_sidecar_answering_to_a_second_name_is_not_read() {
    let (dir, store) = session_dir();
    dir.put_linked_file(SIDECAR_FILE, b"{}".to_vec(), Mode::PRIVATE_FILE, 2);

    let captured = block_on(capture(&store));
    assert_eq!(captured, Captured::Invalid(Unreadable::UnsafeInitialShape));
    assert_eq!(reason(&captured), Some("unsafe_initial_shape"));
}

#[test]
fn a_link_standing_where_the_sidecar_should_be_is_not_followed() {
    let (dir, store) = session_dir();
    dir.put_symlink(SIDECAR_FILE);

    let captured = block_on(capture(&store));
    assert_eq!(captured, Captured::Invalid(Unreadable::UnsafeInitialShape));
    assert_eq!(reason(&captured), Some("unsafe_initial_shape"));
}

#[test]
fn a_sidecar_of_no_bytes_at_all_is_not_read() {
    let (dir, store) = session_dir();
    dir.put_file(SIDECAR_FILE, Vec::new(), Mode::PRIVATE_FILE);

    let captured = block_on(capture(&store));
    assert_eq!(captured, Captured::Invalid(Unreadable::Empty));
    assert_eq!(reason(&captured), Some("empty"));
}

#[test]
fn more_than_a_sidecar_may_hold_is_refused_before_it_is_read() {
    let (dir, store) = session_dir();
    dir.put_file(SIDECAR_FILE, vec![b' '; MAX_SIDECAR_BYTES + 1], Mode::PRIVATE_FILE);

    let captured = block_on(capture(&store));
    assert_eq!(captured, Captured::Invalid(Unreadable::Oversized));
    assert_eq!(reason(&captured), Some("oversized"));
}

#[test]
fn what_is_not_a_sidecar_at_all_is_not_written_down() {
    let (dir, store) = session_dir();

    let refused = block_on(write_encoded(&store, "")).expect_err("nothing is not a sidecar");

    assert!(matches!(refused, WriteError::Sidecar(SidecarError::WrongSize)));
    assert_eq!(dir.read(SIDECAR_FILE), None);
}

#[test]
fn a_sidecar_read_back_for_the_session_that_wrote_it_is_restored() {
    let (_dir, store) = session_dir();
    let tracer = Tracer::disabled();
    let written = snapshot();
    block_on(write(&store, SESSION, &written)).expect("the session directory takes it");

    let mut durable = written.clone();
    durable.tokens = tokens(None);
    let outcome =
        block_on(restore_if_matching(&tracer, &store, SESSION, 5, &mut durable)).expect("a sidecar this session wrote");

    assert_eq!(outcome, RestoreOutcome::Restored);
}

#[test]
fn a_sidecar_left_by_another_session_is_set_aside() {
    let (_dir, store) = session_dir();
    let tracer = Tracer::disabled();
    block_on(write(&store, SESSION, &snapshot())).expect("the session directory takes it");

    let mut durable = snapshot();
    let outcome = block_on(restore_if_matching(
        &tracer,
        &store,
        "01ARZ3NDEKTSV4RRFFQ69G5FAW",
        5,
        &mut durable,
    ))
    .expect("a sidecar naming somebody else");

    assert_eq!(outcome, RestoreOutcome::Invalid);
}

#[test]
fn recovery_classifies_accounting_without_changing_normal_resume() {
    let (dir, store) = session_dir();
    assert!(!block_on(has_recoverable_corruption(&store, SESSION)).expect("no sidecar yet"));

    block_on(write(&store, SESSION, &snapshot())).expect("the session directory takes it");
    assert!(!block_on(has_recoverable_corruption(&store, SESSION)).expect("a valid sidecar"));

    dir.put_file(SIDECAR_FILE, b"{broken".to_vec(), Mode::PRIVATE_FILE);
    assert!(block_on(has_recoverable_corruption(&store, SESSION)).expect("broken sidecar is recoverable"));

    let resumed = block_on(load_conversation(&Tracer::disabled(), &store, SESSION, 10))
        .expect("a conversation stays open with incomplete accounting");
    assert_eq!(resumed.billing, Completeness::Incomplete);
    assert_eq!(block_on(capture(&store)), Captured::Encoded(b"{broken".to_vec()));

    block_on(write(&store, "foreign", &snapshot())).expect("another session's sidecar");
    assert_eq!(
        block_on(has_recoverable_corruption(&store, SESSION)),
        Err(RecoverableCorruptionError::UsageSidecarSessionMismatch)
    );

    let valid = encode(SESSION, &snapshot()).expect("a snapshot that encodes");
    let mut future: serde_json::Value = serde_json::from_str(&valid).expect("well-formed sidecar");
    future
        .as_object_mut()
        .expect("an object")
        .get_mut("snapshot")
        .expect("a snapshot")
        .as_object_mut()
        .expect("an object")
        .insert("schema_version".to_owned(), serde_json::json!(4));
    let future_bytes = serde_json::to_vec(&future).expect("a sidecar that encodes");
    dir.put_file(SIDECAR_FILE, future_bytes, Mode::PRIVATE_FILE);
    assert_eq!(
        block_on(has_recoverable_corruption(&store, SESSION)),
        Err(RecoverableCorruptionError::UnsupportedUsageSidecar)
    );

    dir.put_file(
        SIDECAR_FILE,
        format!(r#"{{"schema_version":2,"session_id":"{SESSION}","snapshot":{{}}}}"#).into_bytes(),
        Mode::PRIVATE_FILE,
    );
    assert_eq!(
        block_on(has_recoverable_corruption(&store, SESSION)),
        Err(RecoverableCorruptionError::UnsupportedUsageSidecar)
    );

    dir.put_file(SIDECAR_FILE, b"{}".to_vec(), Mode::new(0o644));
    assert_eq!(
        block_on(has_recoverable_corruption(&store, SESSION)),
        Err(RecoverableCorruptionError::InvalidUsageSidecar)
    );
}

#[test]
fn conversation_accounting_recovery_refuses_unsafe_storage() {
    let (dir, store) = session_dir();
    dir.put_dir(SIDECAR_FILE, Mode::PRIVATE_DIR);
    assert_eq!(
        block_on(load_conversation(&Tracer::disabled(), &store, SESSION, 10)),
        Err(LoadConversationError::InvalidUsageSidecar)
    );

    dir.put_file(SIDECAR_FILE, b"{corrupt but not private".to_vec(), Mode::new(0o644));
    assert_eq!(
        block_on(load_conversation(&Tracer::disabled(), &store, SESSION, 10)),
        Err(LoadConversationError::InvalidUsageSidecar)
    );
}

#[test]
fn load_captured_reads_a_whole_sidecar_or_names_the_mismatch() {
    let captured = captured_from(SESSION, &rich());
    assert_eq!(
        load_captured(&captured, SESSION)
            .expect("a sidecar for this session")
            .expect("a snapshot"),
        rich()
    );
    assert_eq!(
        load_captured(&captured, "another-session"),
        Err(LoadCapturedError::UsageSidecarSessionMismatch)
    );
    assert_eq!(load_captured(&Captured::Missing, SESSION), Ok(None));
}

#[test]
fn a_sidecar_that_moved_under_the_open_is_traced_by_its_own_word() {
    assert_eq!(Unreadable::UnsafeVerifiedShape.reason(), "unsafe_verified_shape");
    assert_eq!(Unreadable::ChangedDuringOpen.reason(), "changed_during_open");
}
