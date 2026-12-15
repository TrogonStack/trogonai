//! The transcript a session last adopted survives every way a session is
//! written, closed, reopened or rewritten, and a journal that never adopted one
//! reads and writes exactly as before.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::num::NonZeroU64;

use futures_executor::block_on;
use trogonai_harness_session::adopted_transcript::AdoptedTranscriptRecord;
use trogonai_harness_session::durable_state::DecodeLimits;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::event_log::{
    Envelope, Event, EventIdentifier, IdentifierSequence, ReplacementReason, ReplacementWriteOptions, SessionStarted,
    decode_frame, encode_frame, reduce_jsonl, write_state_replacement,
};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::{
    SessionUpdate, create_conversation_session, open_conversation_writable_session,
};
use trogonai_harness_types::{ContentHash, ModelId, SessionId, UnixMillis};

fn id(value: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([value; 16])
}

fn envelope(seq: u64, event: Event) -> Envelope {
    Envelope {
        log_generation: id(1),
        seq: NonZeroU64::new(seq).unwrap(),
        event_id: id(seq as u8 + 1),
        timestamp: UnixMillis::new(seq as i64),
        event,
    }
}

fn frame(seq: u64, event: Event) -> String {
    encode_frame(&envelope(seq, event)).unwrap()
}

fn adopted(content: &[u8], replies: u64) -> AdoptedTranscriptRecord {
    AdoptedTranscriptRecord::new(
        "transcript-0123abcd.json",
        content.len() as u64,
        ContentHash::of(content),
        NonZeroU64::new(replies).unwrap(),
    )
    .unwrap()
}

fn adoption(record: AdoptedTranscriptRecord) -> SessionUpdate {
    SessionUpdate::TranscriptAdopted(Box::new(record))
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

fn encoded(state: &DurableSessionState) -> String {
    let mut out = String::new();
    encode_state(&mut out, state).unwrap();
    out
}

#[test]
fn an_adoption_frame_reads_back_as_the_event_it_was_written_from() {
    let written = envelope(2, Event::TranscriptAdopted(Box::new(adopted(b"edited", 3))));
    let line = encode_frame(&written).unwrap();
    assert!(line.contains("\"kind\":\"transcript_adopted\""));
    assert!(
        line.starts_with("{\"schema_version\":2,"),
        "the event needs the extended frame schema"
    );
    assert_eq!(decode_frame(&line).unwrap(), written);
}

#[test]
fn an_adoption_frame_that_claims_the_base_schema_is_refused() {
    let line = frame(2, Event::TranscriptAdopted(Box::new(adopted(b"edited", 1)))).replacen(
        "\"schema_version\":2",
        "\"schema_version\":1",
        1,
    );
    assert!(
        decode_frame(&line).is_err(),
        "an older reader's schema cannot carry this event"
    );
}

#[test]
fn the_latest_adoption_is_what_the_event_log_replays() {
    let mut log = started("adopted-log");
    log.push_str(&frame(2, Event::TranscriptAdopted(Box::new(adopted(b"first", 1)))));
    log.push_str(&frame(3, Event::TranscriptAdopted(Box::new(adopted(b"second", 2)))));
    let state = reduce_jsonl(&log, None).unwrap().state;
    let held = state.adopted_transcript.current().expect("the adoption replays");
    assert!(held.pins(b"second"));
    assert_eq!(held.replies().get(), 2);

    let decoded = decode_state(&encoded(&state), DecodeLimits::default()).unwrap();
    assert_eq!(decoded.adopted_transcript, state.adopted_transcript);
}

#[test]
fn a_journal_that_never_adopted_a_transcript_loads_and_encodes_as_before() {
    let log = started("adopted-none");
    let state = reduce_jsonl(&log, None).unwrap().state;
    assert!(state.adopted_transcript.is_empty());
    let text = encoded(&state);
    assert!(
        !text.contains("adopted_transcript"),
        "a session with no adoption writes no new key"
    );
    let decoded = decode_state(&text, DecodeLimits::default()).unwrap();
    assert!(decoded.adopted_transcript.is_empty());
}

#[test]
fn a_journal_replacement_cannot_forget_the_adoption() {
    let mut log = started("adopted-journal");
    log.push_str(&frame(2, Event::TranscriptAdopted(Box::new(adopted(b"edited", 1)))));
    let mut candidate = reduce_jsonl(&log, None).unwrap().state;
    candidate.adopted_transcript = Default::default();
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
        "replay must refuse a replacement that drops the adoption"
    );
}

#[test]
fn an_adoption_survives_writer_drop_reopen_and_archive_replacement() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir);
    let name = SessionId::new("adopted-conversation").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    block_on(session.append_event(adoption(adopted(b"first", 1)), 1, &tracer)).unwrap();
    block_on(session.append_event(adoption(adopted(b"second", 2)), 2, &tracer)).unwrap();
    drop(session);

    let mut reopened = block_on(open_conversation_writable_session(
        locked(&store, &name),
        3,
        &entropy,
        &tracer,
    ))
    .unwrap();
    assert_eq!(
        reopened.state().adopted_transcript.current(),
        Some(&adopted(b"second", 2))
    );

    let mut forgotten = reopened.state().clone();
    forgotten.adopted_transcript = Default::default();
    assert!(
        block_on(reopened.commit_durable_state_replacement(forgotten, 4)).is_err(),
        "an archive rewrite may not drop the adoption"
    );

    let state = reopened.state().clone();
    block_on(reopened.commit_durable_state_replacement(state, 5)).unwrap();
    drop(reopened);

    let restored = block_on(open_conversation_writable_session(
        locked(&store, &name),
        6,
        &entropy,
        &tracer,
    ))
    .unwrap();
    assert_eq!(
        restored.state().adopted_transcript.current(),
        Some(&adopted(b"second", 2)),
        "an archive rewrite carries the adoption forward"
    );
}
