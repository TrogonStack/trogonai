use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;
use crate::child_store::Mode;

const CONTENT: &[u8] = br#"[{"role":"user","content":"edited"}]"#;

fn replies(count: u64) -> NonZeroU64 {
    NonZeroU64::new(count).unwrap()
}

fn record(content: &[u8], count: u64) -> AdoptedTranscriptRecord {
    AdoptedTranscriptRecord::new(
        "transcript-0123abcd.txt",
        content.len() as u64,
        ContentHash::of(content),
        replies(count),
    )
    .unwrap()
}

#[test]
fn a_record_reads_back_from_the_json_it_writes() {
    let record = record(CONTENT, 2);
    assert_eq!(AdoptedTranscriptRecord::parse(&record.json()), Some(record));
}

#[test]
fn a_record_pins_exactly_the_content_it_was_made_from() {
    let record = record(CONTENT, 1);
    assert!(record.pins(CONTENT));
    let mut altered = CONTENT.to_vec();
    altered[3] ^= 1;
    assert!(!record.pins(&altered), "one changed byte no longer matches the digest");
    let mut longer = CONTENT.to_vec();
    longer.push(b' ');
    assert!(!record.pins(&longer), "a different length no longer matches");
}

#[test]
fn a_record_with_a_handle_that_could_leave_the_store_is_refused() {
    for handle in ["", "../escape", "a/b", "with space", &"x".repeat(161)] {
        assert_eq!(
            AdoptedTranscriptRecord::new(handle, 1, ContentHash::of(b"a"), replies(1)),
            Err(InvalidAdoptedTranscriptHandleError),
            "{handle:?} is not a stored name"
        );
    }
}

#[test]
fn a_record_that_says_more_or_less_than_it_should_is_refused() {
    let written = record(CONTENT, 1).json();

    let mut extra = written.clone();
    extra["note"] = Value::from("x");
    assert_eq!(AdoptedTranscriptRecord::parse(&extra), None);

    let mut missing = written.clone();
    missing.as_object_mut().unwrap().remove("bytes");
    assert_eq!(AdoptedTranscriptRecord::parse(&missing), None);

    let mut no_reply = written.clone();
    no_reply["replies"] = Value::from(0);
    assert_eq!(AdoptedTranscriptRecord::parse(&no_reply), None);

    let mut bad_digest = written;
    bad_digest["sha256"] = Value::from("not-a-digest");
    assert_eq!(AdoptedTranscriptRecord::parse(&bad_digest), None);
}

#[test]
fn the_latest_adoption_wins_and_a_repeat_changes_nothing() {
    let mut state = AdoptedTranscriptState::default();
    assert!(state.is_empty());
    assert!(state.record(record(CONTENT, 1)));
    assert!(!state.record(record(CONTENT, 1)));
    assert!(state.record(record(b"later", 3)));
    assert_eq!(state.current(), Some(&record(b"later", 3)));
}

#[test]
fn a_replacement_may_not_forget_or_swap_the_adoption() {
    let mut held = AdoptedTranscriptState::default();
    held.record(record(CONTENT, 1));

    assert!(held.retains(&AdoptedTranscriptState::default()));
    assert!(held.clone().retains(&held));
    assert!(!AdoptedTranscriptState::default().retains(&held));

    let mut swapped = AdoptedTranscriptState::default();
    swapped.record(record(b"other", 1));
    assert!(!swapped.retains(&held));
}

#[test]
fn the_state_reads_back_from_the_json_it_writes() {
    let mut state = AdoptedTranscriptState::default();
    state.record(record(CONTENT, 4));
    assert_eq!(AdoptedTranscriptState::parse(&state.json()), Some(state));
}

fn writable_store() -> SessionChildCapability {
    block_on(SessionChildCapability::init(
        MemoryPrivateDir::new() as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .unwrap()
}

#[test]
fn stored_content_is_named_after_its_digest_and_reads_back_pinned() {
    let mut store = writable_store();
    let record = block_on(store_adopted_transcript(&mut store, CONTENT, replies(3))).unwrap();
    assert_eq!(record.handle(), format!("transcript-{}.json", ContentHash::of(CONTENT)));
    assert_eq!(record.bytes(), CONTENT.len() as u64);
    assert_eq!(record.replies(), replies(3));
    assert!(record.pins(CONTENT));
    assert_eq!(block_on(load_adopted_transcript(&mut store, &record)).unwrap(), CONTENT);
}

#[test]
fn content_that_is_not_what_the_record_pins_is_refused() {
    let mut store = writable_store();
    let stored = block_on(store_adopted_transcript(&mut store, CONTENT, replies(1))).unwrap();
    let mut other = CONTENT.to_vec();
    other[3] ^= 1;
    let claimed =
        AdoptedTranscriptRecord::new(stored.handle(), stored.bytes(), ContentHash::of(&other), replies(1)).unwrap();
    assert_eq!(
        block_on(load_adopted_transcript(&mut store, &claimed)),
        Err(AdoptedTranscriptContentError::Unpinned)
    );
    let missing = record(CONTENT, 1);
    assert!(matches!(
        block_on(load_adopted_transcript(&mut store, &missing)),
        Err(AdoptedTranscriptContentError::Store(_))
    ));
}

#[test]
fn content_larger_than_a_stored_transcript_may_be_is_not_stored() {
    let mut store = writable_store();
    let oversized = vec![b' '; MAX_RESULT_FRAME_BYTES + 1];
    assert_eq!(
        block_on(store_adopted_transcript(&mut store, &oversized, replies(1))),
        Err(AdoptedTranscriptContentError::TooLarge(MAX_RESULT_FRAME_BYTES + 1))
    );
}
