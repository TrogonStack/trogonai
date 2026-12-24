use std::num::NonZeroU64;

use trogonai_harness_types::SessionId;

use super::*;
use crate::checkpoint::CheckpointChecksum;
use crate::cursor::RawRange;

fn session_id() -> SessionId {
    SessionId::new("sess-1").expect("well-formed session id")
}

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("nonzero"), offset)
}

#[test]
fn each_name_carries_its_own_prefix_and_suffix() {
    let id = session_id();
    assert_eq!("record-sess-1.json", record_name(&id));
    assert_eq!("authority-sess-1.json", authority_name(&id));
    assert_eq!("proof-sess-1.bin", proof_name(&id));
    assert_eq!("checkpoint-sess-1-3.bin", checkpoint_name(&id, 3));
    assert_eq!("monitors-sess-1.json", monitors_name(&id));
    assert_eq!("monitor-transaction-sess-1.json", monitor_transaction_name(&id));
    assert_eq!("close-transaction-sess-1.json", close_transaction_name(&id));
    assert_eq!("journal-sess-1-7.bin", journal_name(&id, 7));
    assert_eq!("event-sess-1-42.json", event_name(&id, 42));
}

fn journal_file(start: (u64, u64), end: (u64, u64)) -> JournalFile {
    JournalFile {
        file_id: 1,
        range: RawRange::new(cursor(start.0, start.1), cursor(end.0, end.1)).expect("well-formed range"),
        payload_bytes: end.1 - start.1,
        checksum: CheckpointChecksum::of(&[]),
    }
}

#[test]
fn a_cursor_before_every_file_is_not_found() {
    let files = [journal_file((1, 10), (1, 20))];
    assert_eq!(None, find_journal_file(&files, cursor(1, 5)));
}

#[test]
fn a_cursor_inside_a_file_names_that_file() {
    let files = [journal_file((1, 0), (1, 10)), journal_file((1, 10), (1, 20))];
    assert_eq!(Some(0), find_journal_file(&files, cursor(1, 5)));
    assert_eq!(Some(1), find_journal_file(&files, cursor(1, 15)));
}

#[test]
fn a_cursor_on_the_boundary_between_two_files_names_the_later_one() {
    let files = [journal_file((1, 0), (1, 10)), journal_file((1, 10), (1, 20))];
    assert_eq!(Some(1), find_journal_file(&files, cursor(1, 10)));
}

#[test]
fn a_cursor_at_the_end_of_the_last_file_names_no_file() {
    let files = [journal_file((1, 0), (1, 10))];
    assert_eq!(None, find_journal_file(&files, cursor(1, 10)));
}

#[test]
fn a_cursor_in_a_different_segment_names_no_file() {
    let files = [journal_file((1, 0), (1, 10))];
    assert_eq!(None, find_journal_file(&files, cursor(2, 5)));
}

#[test]
fn a_record_name_resolves_back_to_its_session_id() {
    let id = session_id();
    assert_eq!(Some(id.clone()), terminal_id_from_record_name(&record_name(&id)));
}

#[test]
fn a_name_missing_the_record_prefix_or_suffix_is_not_a_record_name() {
    assert_eq!(None, terminal_id_from_record_name("authority-sess-1.json"));
    assert_eq!(None, terminal_id_from_record_name("record-sess-1.txt"));
    assert_eq!(None, terminal_id_from_record_name("record-.json"));
}

#[test]
fn every_fixed_shape_artifact_name_resolves_back_to_its_session_id() {
    let id = session_id();
    for name in [
        record_name(&id),
        authority_name(&id),
        monitors_name(&id),
        monitor_transaction_name(&id),
        close_transaction_name(&id),
        proof_name(&id),
    ] {
        assert_eq!(Some(id.clone()), terminal_id_from_artifact_name(&name), "{name}");
    }
}

#[test]
fn every_indexed_shape_artifact_name_resolves_back_to_its_session_id() {
    let id = session_id();
    for name in [checkpoint_name(&id, 3), journal_name(&id, 7), event_name(&id, 42)] {
        assert_eq!(Some(id.clone()), terminal_id_from_artifact_name(&name), "{name}");
    }
}

#[test]
fn an_indexed_name_with_a_session_id_that_itself_contains_a_dash_still_resolves() {
    let id = SessionId::new("sess-with-dashes").expect("well-formed session id");
    assert_eq!(Some(id.clone()), terminal_id_from_artifact_name(&journal_name(&id, 7)));
}

#[test]
fn an_indexed_name_with_a_non_numeric_or_missing_index_is_not_an_artifact_name() {
    assert_eq!(None, terminal_id_from_artifact_name("journal-sess-1-abc.bin"));
    assert_eq!(None, terminal_id_from_artifact_name("journal-sess.bin"));
    assert_eq!(None, terminal_id_from_artifact_name("checkpoint--3.bin"));
}

#[test]
fn an_unrecognized_name_shape_is_not_an_artifact_name() {
    assert_eq!(None, terminal_id_from_artifact_name("not-a-known-shape.json"));
}

#[test]
fn only_journal_and_checkpoint_names_are_payload_artifact_names() {
    let id = session_id();
    assert!(is_payload_artifact_name(&journal_name(&id, 7)));
    assert!(is_payload_artifact_name(&checkpoint_name(&id, 3)));
    assert!(!is_payload_artifact_name(&record_name(&id)));
    assert!(!is_payload_artifact_name(&event_name(&id, 1)));
    assert!(!is_payload_artifact_name(&proof_name(&id)));
}

#[test]
fn indexed_artifact_id_reads_back_the_index_it_was_built_from() {
    let id = session_id();
    assert_eq!(
        Some(7),
        indexed_artifact_id(&journal_name(&id, 7), "journal", &id, ".bin")
    );
    assert_eq!(
        Some(3),
        indexed_artifact_id(&checkpoint_name(&id, 3), "checkpoint", &id, ".bin")
    );
    assert_eq!(
        Some(42),
        indexed_artifact_id(&event_name(&id, 42), "event", &id, ".json")
    );
}

#[test]
fn indexed_artifact_id_rejects_a_mismatched_kind_session_or_suffix() {
    let id = session_id();
    let other = SessionId::new("sess-2").expect("well-formed session id");
    let name = journal_name(&id, 7);
    assert_eq!(None, indexed_artifact_id(&name, "checkpoint", &id, ".bin"));
    assert_eq!(None, indexed_artifact_id(&name, "journal", &other, ".bin"));
    assert_eq!(None, indexed_artifact_id(&name, "journal", &id, ".json"));
    assert_eq!(None, indexed_artifact_id("journal-sess-1-.bin", "journal", &id, ".bin"));
}
