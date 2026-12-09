//! A session's task contract, its baseline and the claims spent survive every
//! way a session is closed, reopened or rewritten.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::num::NonZeroU64;

use futures_executor::block_on;
use trogonai_harness_session::durable_state::DecodeLimits;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::event_log::{
    Envelope, Event, EventIdentifier, IdentifierSequence, ReplacementReason, ReplacementWriteOptions, SessionStarted,
    encode_frame, reduce_jsonl, write_state_replacement,
};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::{
    SessionUpdate, create_conversation_session, open_conversation_writable_session,
};
use trogonai_harness_session::task_contract::TaskContractRecord;
use trogonai_harness_types::contract::{Baseline, TaskContract};
use trogonai_harness_types::{ContentHash, ModelId, SessionId, UnixMillis};

fn id(value: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([value; 16])
}

fn frame(seq: u64, event: Event) -> String {
    encode_frame(&Envelope {
        log_generation: id(1),
        seq: NonZeroU64::new(seq).unwrap(),
        event_id: id(seq as u8 + 1),
        timestamp: UnixMillis::new(seq as i64),
        event,
    })
    .unwrap()
}

fn contract(name: &str) -> TaskContract {
    TaskContract::from_json(&format!(
        r#"{{"id": "{name}", "goal": "the parser passes", "max_attempts": 3,
            "checks": [{{"id": "tests", "run": ["cargo", "test"]}}],
            "protect": ["tests/**"]}}"#
    ))
    .unwrap()
}

fn record(name: &str, protected: &[u8], claims: u8) -> TaskContractRecord {
    TaskContractRecord::new(
        contract(name),
        Baseline::new([("tests/parser.rs".to_owned(), ContentHash::of(protected))]),
        claims,
    )
}

fn snapshot(record: TaskContractRecord) -> SessionUpdate {
    SessionUpdate::TaskContractRecorded(Box::new(record))
}

fn started(name: &str) -> String {
    let root = WorkspaceRoot::new("/workspace").unwrap();
    frame(
        1,
        Event::SessionStarted(SessionStarted {
            id: SessionId::new(name).unwrap(),
            created_at: UnixMillis::new(1),
            origin_workspace_root: root.clone(),
            workspace_root: root,
            conversation_language: Default::default(),
            preferences: DurableSessionPreferences::new(ModelId::new("rust/fixture-model").unwrap()),
            subagent_child: false,
        }),
    )
}

fn locked(
    store: &trogonai_harness_host::PrivateStore,
    name: &SessionId,
) -> trogonai_harness_session::log::WritableSessionDir {
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
    let lock = block_on(store.lock(
        &trogonai_harness_host::LeafName::new("writer.lock").unwrap(),
        std::time::Duration::ZERO,
        &clock,
        &timer,
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    trogonai_harness_session::log::WritableSessionDir::new(store.clone(), name.clone(), Some(lock))
}

fn initial(name: &SessionId) -> DurableSessionState {
    DurableSessionState::new(
        name.clone(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/fixture-model").unwrap()),
    )
}

#[test]
fn claims_spent_in_one_turn_are_still_spent_when_the_event_log_replays() {
    let mut log = started("contract-log");
    log.push_str(&frame(2, Event::TaskContractRecorded(Box::new(record("fix", b"a", 0)))));
    log.push_str(&frame(3, Event::TaskContractRecorded(Box::new(record("fix", b"a", 2)))));
    let state = reduce_jsonl(&log, None).unwrap().state;
    let held = state.task_contract.current().expect("the contract replays");
    assert_eq!(held.claims_used(), 2);
    assert_eq!(held.contract().id().as_str(), "fix");
}

#[test]
fn an_event_log_that_hands_a_claim_back_does_not_replay() {
    let mut log = started("contract-refund");
    log.push_str(&frame(2, Event::TaskContractRecorded(Box::new(record("fix", b"a", 2)))));
    log.push_str(&frame(3, Event::TaskContractRecorded(Box::new(record("fix", b"a", 1)))));
    assert!(reduce_jsonl(&log, None).is_err());
}

#[test]
fn a_contract_survives_writer_drop_reopen_and_archive_replacement() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir);
    let name = SessionId::new("contract-conversation").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    block_on(session.append_event(snapshot(record("fix", b"a", 0)), 1, &tracer)).unwrap();
    block_on(session.append_event(snapshot(record("fix", b"a", 1)), 2, &tracer)).unwrap();
    drop(session);

    let mut reopened = block_on(open_conversation_writable_session(
        locked(&store, &name),
        3,
        &entropy,
        &tracer,
    ))
    .unwrap();
    assert_eq!(reopened.state().task_contract.current(), Some(&record("fix", b"a", 1)));
    let state = reopened.state().clone();
    block_on(reopened.commit_durable_state_replacement(state, 4)).unwrap();
    drop(reopened);

    let restored = block_on(open_conversation_writable_session(
        locked(&store, &name),
        5,
        &entropy,
        &tracer,
    ))
    .unwrap();
    assert_eq!(
        restored.state().task_contract.current(),
        Some(&record("fix", b"a", 1)),
        "an archive rewrite carries the contract, its baseline and its claims"
    );
}

#[test]
fn an_archive_replacement_cannot_reset_contract_claims() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir);
    let name = SessionId::new("contract-replacement").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    block_on(session.append_event(snapshot(record("fix", b"a", 2)), 1, &tracer)).unwrap();

    let mut forgotten = session.state().clone();
    forgotten.task_contract = Default::default();
    assert!(block_on(session.commit_durable_state_replacement(forgotten, 2)).is_err());

    let mut refunded = session.state().clone();
    refunded.task_contract = Default::default();
    refunded.task_contract.record(record("fix", b"a", 0)).unwrap();
    assert!(block_on(session.commit_durable_state_replacement(refunded, 3)).is_err());

    assert_eq!(session.state().task_contract.current().unwrap().claims_used(), 2);
}

#[test]
fn a_journal_replacement_cannot_forget_the_contract() {
    let mut log = started("contract-journal");
    log.push_str(&frame(2, Event::TaskContractRecorded(Box::new(record("fix", b"a", 1)))));
    let mut candidate = reduce_jsonl(&log, None).unwrap().state;
    candidate.task_contract = Default::default();
    write_state_replacement(
        &mut log,
        &candidate,
        ReplacementWriteOptions {
            log_generation: id(1),
            first_seq: NonZeroU64::new(3).unwrap(),
            replacement_id: id(92),
            event_ids: &mut IdentifierSequence::from_seed(100),
            timestamp: UnixMillis::new(2),
            reason: ReplacementReason::LogCompaction,
        },
    )
    .unwrap();
    assert!(
        reduce_jsonl(&log, None).is_err(),
        "replay must refuse a replacement that drops the contract"
    );
}

#[test]
fn a_conflicting_snapshot_for_the_same_contract_is_refused() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir);
    let name = SessionId::new("contract-conflict").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    block_on(session.append_event(snapshot(record("fix", b"a", 1)), 1, &tracer)).unwrap();

    assert!(
        block_on(session.append_event(snapshot(record("fix", b"edited", 1)), 2, &tracer)).is_err(),
        "a retaken baseline must not be recorded"
    );
    assert_eq!(session.state().task_contract.current(), Some(&record("fix", b"a", 1)));
}

#[test]
fn a_new_contract_replaces_the_one_a_session_was_held_to() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir);
    let name = SessionId::new("contract-swap").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    block_on(session.append_event(snapshot(record("fix", b"a", 3)), 1, &tracer)).unwrap();
    block_on(session.append_event(snapshot(record("next", b"b", 0)), 2, &tracer)).unwrap();
    drop(session);

    let reopened = block_on(open_conversation_writable_session(
        locked(&store, &name),
        3,
        &entropy,
        &tracer,
    ))
    .unwrap();
    assert_eq!(reopened.state().task_contract.current(), Some(&record("next", b"b", 0)));
}

#[test]
fn the_durable_state_codec_round_trips_a_contract_and_omits_none() {
    let name = SessionId::new("contract-codec").unwrap();
    let empty = initial(&name);
    let mut bytes = String::new();
    encode_state(&mut bytes, &empty).unwrap();
    assert!(!bytes.contains("task_contract"));

    let mut held = initial(&name);
    held.task_contract.record(record("fix", b"a", 2)).unwrap();
    let mut bytes = String::new();
    encode_state(&mut bytes, &held).unwrap();
    let decoded = decode_state(&bytes, DecodeLimits::default()).unwrap();
    assert_eq!(decoded.task_contract, held.task_contract);
}
