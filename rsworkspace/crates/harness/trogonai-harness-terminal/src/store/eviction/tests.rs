use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};

use trogonai_harness_types::SessionId;

use super::*;
use crate::attention::AttentionState;
use crate::authority::AuthorityGeneration;
use crate::checkpoint::{CheckpointChecksum, CheckpointEnvelope, ScreenUnavailableReason};
use crate::cursor::{RawCursor, RawRange};
use crate::render::Dimensions;
use crate::shell::Backend;
use crate::store::JournalFile;

fn id(raw: &str) -> SessionId {
    SessionId::new(raw).expect("well-formed session id")
}

fn envelope(applied_cursor: RawCursor) -> CheckpointEnvelope {
    CheckpointEnvelope::new(
        NonZeroU16::new(3).expect("nonzero"),
        applied_cursor,
        NonZeroU32::new(1).expect("nonzero"),
        CheckpointChecksum::of(&[]),
    )
    .expect("well-formed envelope")
}

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("nonzero"), offset)
}

fn candidate(session_id: &str, lifecycle: Lifecycle, created_at_ms: i64) -> PayloadCandidate {
    PayloadCandidate {
        owner_session_id: id(session_id),
        session_id: id(session_id),
        lifecycle,
        created_at_ms,
        journal_bytes: 0,
        checkpoint_bytes: 0,
        covered_live_bytes: 0,
    }
}

#[test]
fn a_completed_sessions_journal_is_evicted_before_anything_else() {
    let items = [
        PayloadCandidate {
            journal_bytes: 10,
            checkpoint_bytes: 10,
            ..candidate("a", Lifecycle::Exited, 1)
        },
        PayloadCandidate {
            journal_bytes: 10,
            ..candidate("b", Lifecycle::Lost, 2)
        },
    ];
    let selection = choose_eviction(&items, &id("active")).expect("a candidate");
    assert_eq!(0, selection.index);
    assert_eq!(EvictionClass::CompletedOutput, selection.class);
}

#[test]
fn the_oldest_eligible_candidate_in_a_class_is_chosen() {
    let items = [
        PayloadCandidate {
            journal_bytes: 10,
            ..candidate("newer", Lifecycle::Exited, 20)
        },
        PayloadCandidate {
            journal_bytes: 10,
            ..candidate("older", Lifecycle::Exited, 10)
        },
    ];
    let selection = choose_eviction(&items, &id("active")).expect("a candidate");
    assert_eq!(1, selection.index);
}

#[test]
fn the_active_session_is_never_chosen() {
    let items = [PayloadCandidate {
        journal_bytes: 10,
        ..candidate("active", Lifecycle::Exited, 1)
    }];
    assert_eq!(None, choose_eviction(&items, &id("active")));
}

#[test]
fn a_completed_checkpoint_is_only_chosen_once_no_journal_is_eligible() {
    let items = [PayloadCandidate {
        checkpoint_bytes: 10,
        ..candidate("a", Lifecycle::Closed, 1)
    }];
    let selection = choose_eviction(&items, &id("active")).expect("a candidate");
    assert_eq!(EvictionClass::CompletedCheckpoint, selection.class);
}

#[test]
fn a_live_sessions_covered_journal_is_only_chosen_once_no_completed_session_is_eligible() {
    let items = [PayloadCandidate {
        covered_live_bytes: 10,
        ..candidate("a", Lifecycle::Running, 1)
    }];
    let selection = choose_eviction(&items, &id("active")).expect("a candidate");
    assert_eq!(EvictionClass::LiveCoveredJournal, selection.class);
}

#[test]
fn a_zero_byte_candidate_is_not_eligible_in_any_class() {
    let items = [
        candidate("a", Lifecycle::Exited, 1),
        candidate("b", Lifecycle::Running, 2),
    ];
    assert_eq!(None, choose_eviction(&items, &id("active")));
}

#[test]
fn a_candidate_lists_total_bytes_is_independent_of_its_item_count() {
    let list = CandidateList {
        items: vec![candidate("a", Lifecycle::Exited, 1)],
        total_bytes: 10,
    };
    assert_eq!(1, list.items.len());
    assert_eq!(10, list.total_bytes);
    assert_eq!(CandidateList::default(), CandidateList::default());
}

#[test]
fn an_empty_candidate_list_has_nothing_to_evict() {
    assert_eq!(None, choose_eviction(&[], &id("active")));
}

#[test]
fn lifecycle_completeness_and_liveness_partition_every_variant() {
    for lifecycle in [
        Lifecycle::Starting,
        Lifecycle::Running,
        Lifecycle::Exited,
        Lifecycle::Lost,
        Lifecycle::Closed,
    ] {
        assert_ne!(is_completed(lifecycle), is_live(lifecycle));
    }
}

fn journal_file(start: (u64, u64), end: (u64, u64)) -> JournalFile {
    JournalFile {
        file_id: 1,
        range: RawRange::new(cursor(start.0, start.1), cursor(end.0, end.1)).expect("well-formed range"),
        payload_bytes: end.1 - start.1,
        checksum: CheckpointChecksum::of(&[]),
    }
}

fn record_with(lifecycle: Lifecycle, screen_recovery: ScreenRecovery) -> Record {
    Record {
        session_id: id("r-session"),
        owner_session_id: id("r-session"),
        host_identity: "host".to_owned(),
        backend_identity: "backend".to_owned(),
        shell: "/bin/zsh".to_owned(),
        cwd: "/workspace".to_owned(),
        command: None,
        timeout_ms: None,
        timeout_at_ms: None,
        timed_out: false,
        backend: Backend::Native,
        lifecycle,
        attention: AttentionState::idle(),
        dimensions: Dimensions::new(24, 80).expect("a size within bound"),
        pid: None,
        process_token: None,
        takeover_owner_pid: None,
        takeover_owner_process_token: None,
        output_cursor: cursor(1, 0),
        available_from: cursor(1, 0),
        raw_gap: None,
        raw_replay_exact: true,
        screen_recovery,
        checkpoint_payload_bytes: 0,
        journal_payload_bytes: 0,
        journal_files: Vec::new(),
        journal_cleanup_through: 0,
        checkpoint_generation: 0,
        checkpoint_cleanup_generation: None,
        next_event_id: 1,
        acknowledged_event_id: 0,
        event_gap_through: 0,
        event_cleanup_through: 0,
        monitor_count: 0,
        authority_generation: AuthorityGeneration::first(),
        authority_revoked: false,
        termination: None,
        created_at_ms: 0,
        updated_at_ms: 0,
    }
}

#[test]
fn a_finished_sessions_journal_covers_no_live_bytes() {
    let mut record = record_with(
        Lifecycle::Exited,
        ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
    );
    record.journal_files = vec![journal_file((1, 0), (1, 10))];
    assert_eq!(Ok(0), covered_live_bytes(&record));
}

#[test]
fn a_live_session_with_no_saved_screen_covers_no_bytes() {
    let mut record = record_with(
        Lifecycle::Running,
        ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
    );
    record.journal_files = vec![journal_file((1, 0), (1, 10))];
    assert_eq!(Ok(0), covered_live_bytes(&record));
}

#[test]
fn a_live_sessions_covered_journal_files_are_summed_up_to_the_checkpoint() {
    let envelope = envelope(cursor(1, 20));
    let mut record = record_with(Lifecycle::Running, ScreenRecovery::Available(envelope));
    record.journal_files = vec![
        journal_file((1, 0), (1, 10)),
        journal_file((1, 10), (1, 20)),
        journal_file((1, 20), (1, 30)),
    ];
    assert_eq!(Ok(20), covered_live_bytes(&record));
}

#[test]
fn an_overflowing_live_journal_total_is_reported_rather_than_wrapped() {
    let envelope = envelope(cursor(1, u64::MAX));
    let mut record = record_with(Lifecycle::Running, ScreenRecovery::Available(envelope));
    record.journal_files = vec![
        JournalFile {
            file_id: 1,
            range: RawRange::new(cursor(1, 0), cursor(1, 10)).expect("well-formed range"),
            payload_bytes: u64::MAX,
            checksum: CheckpointChecksum::of(&[]),
        },
        JournalFile {
            file_id: 2,
            range: RawRange::new(cursor(1, 10), cursor(1, 20)).expect("well-formed range"),
            payload_bytes: 10,
            checksum: CheckpointChecksum::of(&[]),
        },
    ];
    assert_eq!(Err(CapacityExceededError), covered_live_bytes(&record));
}
