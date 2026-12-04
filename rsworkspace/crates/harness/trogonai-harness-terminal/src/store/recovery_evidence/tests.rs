use trogonai_harness_host::background_process::BackgroundProcessError;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::process_token::ProcessInstanceToken;

use crate::attention::AttentionState;
use crate::authority::AuthorityGeneration;
use crate::checkpoint::{CheckpointChecksum, CheckpointEnvelope, ScreenRecovery, ScreenUnavailableReason};
use crate::cursor::RawCursor;
use crate::lifecycle::Lifecycle;
use crate::render::Dimensions;
use crate::shell::Backend;

use super::super::record::Record;
use super::*;

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well-formed token")
}

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(segment.try_into().expect("nonzero"), offset)
}

fn a_record() -> Record {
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
        lifecycle: Lifecycle::Running,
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
        screen_recovery: ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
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
fn a_record_with_no_takeover_owner_never_matches() {
    let record = a_record();
    let owner = ProcessOwner::new(7, "token").expect("a well-formed owner");

    assert!(!takeover_owner_matches(&record, &owner));
}

#[test]
fn a_takeover_owner_with_the_same_pid_and_token_matches() {
    let mut record = a_record();
    record.takeover_owner_pid = Some("7".to_owned());
    record.takeover_owner_process_token = Some("token".to_owned());
    let owner = ProcessOwner::new(7, "token").expect("a well-formed owner");

    assert!(takeover_owner_matches(&record, &owner));
}

#[test]
fn a_takeover_owner_with_a_different_pid_does_not_match() {
    let mut record = a_record();
    record.takeover_owner_pid = Some("7".to_owned());
    record.takeover_owner_process_token = Some("token".to_owned());
    let owner = ProcessOwner::new(8, "token").expect("a well-formed owner");

    assert!(!takeover_owner_matches(&record, &owner));
}

#[test]
fn a_takeover_owner_with_a_different_token_does_not_match() {
    let mut record = a_record();
    record.takeover_owner_pid = Some("7".to_owned());
    record.takeover_owner_process_token = Some("token".to_owned());
    let owner = ProcessOwner::new(7, "other").expect("a well-formed owner");

    assert!(!takeover_owner_matches(&record, &owner));
}

#[test]
fn a_padded_pid_string_does_not_match_its_unpadded_formatting() {
    let mut record = a_record();
    record.takeover_owner_pid = Some("007".to_owned());
    record.takeover_owner_process_token = Some("token".to_owned());
    let owner = ProcessOwner::new(7, "token").expect("a well-formed owner");

    assert!(!takeover_owner_matches(&record, &owner));
}

#[test]
fn a_valid_checkpoint_is_valid_contiguous_evidence() {
    let mut record = a_record();
    record.screen_recovery = ScreenRecovery::Available(
        CheckpointEnvelope::new(
            1.try_into().expect("nonzero"),
            cursor(1, 0),
            1.try_into().expect("nonzero"),
            CheckpointChecksum::of(b""),
        )
        .expect("a payload length within bound"),
    );

    assert_eq!(checkpoint_evidence_for(&record), CheckpointEvidence::ValidContiguous);
}

#[test]
fn each_unavailable_reason_maps_to_its_own_evidence() {
    let cases = [
        (ScreenUnavailableReason::Missing, CheckpointEvidence::Missing),
        (ScreenUnavailableReason::Corrupt, CheckpointEvidence::Corrupt),
        (
            ScreenUnavailableReason::UnsupportedSchema,
            CheckpointEvidence::Unsupported,
        ),
        (
            ScreenUnavailableReason::RetentionEvicted,
            CheckpointEvidence::RetentionEvicted,
        ),
        (ScreenUnavailableReason::RawGap, CheckpointEvidence::Disconnected),
        (
            ScreenUnavailableReason::ResizeUncheckpointed,
            CheckpointEvidence::ResizeUncheckpointed,
        ),
    ];

    for (reason, expected) in cases {
        let mut record = a_record();
        record.screen_recovery = ScreenRecovery::Unavailable(reason);

        assert_eq!(checkpoint_evidence_for(&record), expected, "{reason:?}");
    }
}

#[test]
fn a_record_with_no_pid_or_token_has_no_process_evidence_to_report() {
    let record = a_record();
    let processes = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));

    assert_eq!(process_evidence_for(&record, &processes), ProcessEvidence::Missing);
}

#[test]
fn a_process_token_that_does_not_parse_is_a_mismatch_without_asking_the_host() {
    let mut record = a_record();
    record.pid = Some("7".to_owned());
    record.process_token = Some(String::new());
    let processes = Capturing(Err(BackgroundProcessError::Unsupported));

    assert_eq!(process_evidence_for(&record, &processes), ProcessEvidence::Mismatched);
}

#[test]
fn process_evidence_carries_the_hosts_token_match_straight_through() {
    let expected = token("linux:0123456789abcdef0123456789abcdef:7");
    let mut record = a_record();
    record.pid = Some("7".to_owned());
    record.process_token = Some(expected.as_str().to_owned());

    let matched = Capturing(Ok(expected.clone()));
    assert_eq!(process_evidence_for(&record, &matched), ProcessEvidence::Matched);

    let mismatched = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:9")));
    assert_eq!(process_evidence_for(&record, &mismatched), ProcessEvidence::Mismatched);

    let missing = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    assert_eq!(process_evidence_for(&record, &missing), ProcessEvidence::Missing);

    let unavailable = Capturing(Err(BackgroundProcessError::Unsupported));
    assert_eq!(
        process_evidence_for(&record, &unavailable),
        ProcessEvidence::Unavailable
    );
}

#[test]
fn a_record_with_no_takeover_owner_pid_or_token_is_a_mismatch_without_asking_the_host() {
    let record = a_record();
    let processes = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));

    assert_eq!(takeover_owner_evidence(&record, &processes), TokenMatch::Mismatched);
}

#[test]
fn a_takeover_owner_token_that_does_not_parse_is_a_mismatch_without_asking_the_host() {
    let mut record = a_record();
    record.takeover_owner_pid = Some("7".to_owned());
    record.takeover_owner_process_token = Some(String::new());
    let processes = Capturing(Err(BackgroundProcessError::Unsupported));

    assert_eq!(takeover_owner_evidence(&record, &processes), TokenMatch::Mismatched);
}

#[test]
fn takeover_owner_evidence_carries_the_hosts_token_match_straight_through() {
    let expected = token("linux:0123456789abcdef0123456789abcdef:7");
    let mut record = a_record();
    record.takeover_owner_pid = Some("7".to_owned());
    record.takeover_owner_process_token = Some(expected.as_str().to_owned());

    let matched = Capturing(Ok(expected.clone()));
    assert_eq!(takeover_owner_evidence(&record, &matched), TokenMatch::Matched);

    let mismatched = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:9")));
    assert_eq!(takeover_owner_evidence(&record, &mismatched), TokenMatch::Mismatched);
}
