use std::num::NonZeroU64;

use super::*;
use crate::attention::WriteLease;
use crate::checkpoint::ScreenUnavailableReason;

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("a segment that is not zero"), offset)
}

fn a_record() -> Record {
    Record {
        session_id: SessionId::new("r-session").expect("a session id"),
        owner_session_id: SessionId::new("r-session").expect("a session id"),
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
fn a_freshly_started_record_validates() {
    assert_eq!(a_record().validate(), Ok(()));
}

#[test]
fn an_empty_host_identity_is_refused() {
    let mut record = a_record();
    record.host_identity.clear();
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_relative_cwd_is_refused() {
    let mut record = a_record();
    record.cwd = "workspace".to_owned();
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn available_from_after_output_cursor_is_refused() {
    let mut record = a_record();
    record.available_from = cursor(1, 5);
    record.output_cursor = cursor(1, 0);
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_prefix_gap_ending_where_output_resumes_validates() {
    let mut record = a_record();
    record.available_from = cursor(1, 10);
    record.output_cursor = cursor(1, 10);
    record.raw_gap = Some(RawGap::new(cursor(1, 0), cursor(1, 10)).expect("a gap"));
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_gap_whose_resumption_is_ahead_of_the_output_cursor_is_refused() {
    let mut record = a_record();
    record.available_from = cursor(1, 10);
    record.output_cursor = cursor(1, 10);
    record.raw_gap = Some(RawGap::new(cursor(1, 0), cursor(1, 20)).expect("a gap"));
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_checkpoint_generation_of_zero_with_a_saved_screen_is_refused() {
    let mut record = a_record();
    record.screen_recovery = ScreenRecovery::Available(
        crate::checkpoint::CheckpointEnvelope::new(
            std::num::NonZeroU16::new(1).expect("nonzero"),
            cursor(1, 0),
            std::num::NonZeroU32::new(4).expect("nonzero"),
            crate::checkpoint::CheckpointChecksum::of(b"data"),
        )
        .expect("a small envelope"),
    );
    record.checkpoint_payload_bytes = 4;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_saved_screen_with_the_right_generation_and_length_validates() {
    let mut record = a_record();
    record.screen_recovery = ScreenRecovery::Available(
        crate::checkpoint::CheckpointEnvelope::new(
            std::num::NonZeroU16::new(1).expect("nonzero"),
            cursor(1, 0),
            std::num::NonZeroU32::new(4).expect("nonzero"),
            crate::checkpoint::CheckpointChecksum::of(b"data"),
        )
        .expect("a small envelope"),
    );
    record.checkpoint_generation = 1;
    record.checkpoint_payload_bytes = 4;
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_saved_screen_whose_length_disagrees_with_the_record_is_refused() {
    let mut record = a_record();
    record.screen_recovery = ScreenRecovery::Available(
        crate::checkpoint::CheckpointEnvelope::new(
            std::num::NonZeroU16::new(1).expect("nonzero"),
            cursor(1, 0),
            std::num::NonZeroU32::new(4).expect("nonzero"),
            crate::checkpoint::CheckpointChecksum::of(b"data"),
        )
        .expect("a small envelope"),
    );
    record.checkpoint_generation = 1;
    record.checkpoint_payload_bytes = 5;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_saved_screen_taken_after_the_output_cursor_is_refused() {
    let mut record = a_record();
    record.output_cursor = cursor(1, 0);
    record.available_from = cursor(1, 0);
    record.screen_recovery = ScreenRecovery::Available(
        crate::checkpoint::CheckpointEnvelope::new(
            std::num::NonZeroU16::new(1).expect("nonzero"),
            cursor(1, 10),
            std::num::NonZeroU32::new(4).expect("nonzero"),
            crate::checkpoint::CheckpointChecksum::of(b"data"),
        )
        .expect("a small envelope"),
    );
    record.checkpoint_generation = 1;
    record.checkpoint_payload_bytes = 4;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_nonzero_checkpoint_generation_with_no_saved_screen_is_refused() {
    let mut record = a_record();
    record.checkpoint_generation = 1;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn an_acknowledged_event_id_at_or_past_next_event_id_is_refused() {
    let mut record = a_record();
    record.next_event_id = 5;
    record.acknowledged_event_id = 5;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn an_event_cleanup_through_past_the_acknowledged_and_gap_marks_is_refused() {
    let mut record = a_record();
    record.next_event_id = 10;
    record.acknowledged_event_id = 3;
    record.event_gap_through = 2;
    record.event_cleanup_through = 4;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

fn journal_file(file_id: u64, start: u64, end: u64, payload_bytes: u64) -> JournalFile {
    JournalFile {
        file_id,
        range: crate::cursor::RawRange::new(cursor(1, start), cursor(1, end)).expect("a range that runs forward"),
        payload_bytes,
        checksum: crate::checkpoint::CheckpointChecksum::of(b"payload"),
    }
}

#[test]
fn a_single_journal_file_spanning_available_from_to_output_cursor_validates() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 10);
    record.journal_files = vec![journal_file(1, 0, 10, 10)];
    record.journal_payload_bytes = 10;
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_journal_file_not_starting_at_available_from_is_refused() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 10);
    record.journal_files = vec![journal_file(1, 5, 10, 5)];
    record.journal_payload_bytes = 5;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn journal_files_out_of_id_order_are_refused() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 20);
    record.journal_files = vec![journal_file(2, 0, 10, 10), journal_file(1, 10, 20, 10)];
    record.journal_payload_bytes = 20;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn adjoining_journal_files_with_no_gap_validate() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 20);
    record.journal_files = vec![journal_file(1, 0, 10, 10), journal_file(2, 10, 20, 10)];
    record.journal_payload_bytes = 20;
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_journal_gap_matching_raw_gap_validates() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 30);
    record.journal_files = vec![journal_file(1, 0, 10, 10), journal_file(2, 20, 30, 10)];
    record.journal_payload_bytes = 20;
    record.raw_gap = Some(RawGap::new(cursor(1, 10), cursor(1, 20)).expect("a gap"));
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_journal_gap_with_no_raw_gap_named_is_refused() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 30);
    record.journal_files = vec![journal_file(1, 0, 10, 10), journal_file(2, 20, 30, 10)];
    record.journal_payload_bytes = 20;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn journal_payload_bytes_disagreeing_with_the_files_is_refused() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 10);
    record.journal_files = vec![journal_file(1, 0, 10, 10)];
    record.journal_payload_bytes = 9;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn no_journal_files_with_a_nonzero_journal_payload_is_refused() {
    let mut record = a_record();
    record.journal_payload_bytes = 1;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn the_last_journal_file_not_reaching_the_output_cursor_is_refused() {
    let mut record = a_record();
    record.available_from = cursor(1, 0);
    record.output_cursor = cursor(1, 20);
    record.journal_files = vec![journal_file(1, 0, 10, 10)];
    record.journal_payload_bytes = 10;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn an_out_of_range_termination_is_refused() {
    let mut record = a_record();
    record.termination = Some(PersistedTermination::Exited(999));
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_process_token_that_does_not_parse_is_refused() {
    let mut record = a_record();
    record.process_token = Some(String::new());
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_process_token_that_parses_validates() {
    let mut record = a_record();
    record.process_token = Some("linux:00112233445566778899aabbccddeeff:12345".to_owned());
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_takeover_pid_without_a_takeover_token_is_refused() {
    let mut record = a_record();
    record.attention = AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a valid pair");
    record.takeover_owner_pid = Some("123".to_owned());
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_takeover_without_a_named_owner_is_refused() {
    let mut record = a_record();
    record.attention = AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a valid pair");
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_named_owner_without_a_takeover_is_refused() {
    let mut record = a_record();
    record.takeover_owner_pid = Some("123".to_owned());
    record.takeover_owner_process_token = Some("abc".to_owned());
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_takeover_with_a_well_formed_owner_validates() {
    let mut record = a_record();
    record.attention = AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a valid pair");
    record.takeover_owner_pid = Some("123".to_owned());
    record.takeover_owner_process_token = Some("linux:00112233445566778899aabbccddeeff:12345".to_owned());
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_takeover_owner_pid_that_does_not_parse_is_refused() {
    let mut record = a_record();
    record.attention = AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a valid pair");
    record.takeover_owner_pid = Some("not-a-pid".to_owned());
    record.takeover_owner_process_token = Some("linux:00112233445566778899aabbccddeeff:12345".to_owned());
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn a_timeout_that_does_not_hang_together_is_refused() {
    let armed = SessionTimeout::new(1_000).expect("a second is a length");

    let mut record = a_record();
    record.timeout_at_ms = Some(record.created_at_ms + 1_000);
    assert_eq!(
        record.validate(),
        Err(InvalidRecordError),
        "a deadline needs the timeout it was counted from"
    );

    let mut record = a_record();
    record.timeout_ms = Some(armed);
    record.timed_out = true;
    assert_eq!(
        record.validate(),
        Err(InvalidRecordError),
        "nothing runs past a deadline it never had"
    );

    let mut record = a_record();
    record.timeout_ms = Some(armed);
    record.timeout_at_ms = Some(record.created_at_ms - 1);
    assert_eq!(
        record.validate(),
        Err(InvalidRecordError),
        "a deadline never falls due before the session existed"
    );

    let mut record = a_record();
    record.timeout_ms = Some(armed);
    record.timeout_at_ms = Some(record.created_at_ms + 1_000);
    record.timed_out = true;
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn a_payload_total_over_the_per_session_limit_is_refused() {
    let mut record = a_record();
    record.checkpoint_payload_bytes = PER_SESSION_PAYLOAD_LIMIT;
    record.journal_payload_bytes = 1;
    assert_eq!(record.validate(), Err(InvalidRecordError));
}

#[test]
fn an_exit_code_of_zero_validates() {
    assert_eq!(PersistedTermination::Exited(0).validate(), Ok(()));
}

#[test]
fn an_exit_code_of_255_validates() {
    assert_eq!(PersistedTermination::Exited(255).validate(), Ok(()));
}

#[test]
fn an_exit_code_of_256_is_refused() {
    assert_eq!(
        PersistedTermination::Exited(256).validate(),
        Err(InvalidPersistedTerminationError)
    );
}

#[test]
fn a_negative_exit_code_is_refused() {
    assert_eq!(
        PersistedTermination::Exited(-1).validate(),
        Err(InvalidPersistedTerminationError)
    );
}

#[test]
fn a_signal_of_zero_is_refused() {
    assert_eq!(
        PersistedTermination::Signal(0).validate(),
        Err(InvalidPersistedTerminationError)
    );
}

#[test]
fn a_signal_of_255_validates() {
    assert_eq!(PersistedTermination::Signal(255).validate(), Ok(()));
}

#[test]
fn a_signal_of_256_is_refused() {
    assert_eq!(
        PersistedTermination::Signal(256).validate(),
        Err(InvalidPersistedTerminationError)
    );
}

#[test]
fn a_record_wire_writes_down_with_its_schema_version_and_every_field() {
    let record = a_record();
    let wire = RecordWire {
        schema_version: RECORD_SCHEMA_VERSION,
        session_id: record.session_id.clone(),
        owner_session_id: record.owner_session_id.clone(),
        host_identity: record.host_identity.clone(),
        backend_identity: record.backend_identity.clone(),
        shell: record.shell.clone(),
        cwd: record.cwd.clone(),
        command: record.command.clone(),
        timeout_ms: record.timeout_ms,
        timeout_at_ms: record.timeout_at_ms,
        timed_out: record.timed_out,
        backend: record.backend,
        lifecycle: record.lifecycle,
        attention: record.attention,
        dimensions: record.dimensions,
        pid: record.pid.clone(),
        process_token: record.process_token.clone(),
        takeover_owner_pid: record.takeover_owner_pid.clone(),
        takeover_owner_process_token: record.takeover_owner_process_token.clone(),
        output_cursor: record.output_cursor,
        available_from: record.available_from,
        raw_gap: record.raw_gap,
        raw_replay_exact: record.raw_replay_exact,
        screen_recovery: record.screen_recovery,
        checkpoint_payload_bytes: record.checkpoint_payload_bytes,
        journal_payload_bytes: record.journal_payload_bytes,
        journal_files: record.journal_files.clone(),
        journal_cleanup_through: record.journal_cleanup_through,
        checkpoint_generation: record.checkpoint_generation,
        checkpoint_cleanup_generation: record.checkpoint_cleanup_generation,
        next_event_id: record.next_event_id,
        acknowledged_event_id: record.acknowledged_event_id,
        event_gap_through: record.event_gap_through,
        event_cleanup_through: record.event_cleanup_through,
        monitor_count: record.monitor_count,
        authority_generation: record.authority_generation,
        authority_revoked: record.authority_revoked,
        termination: record.termination,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    };
    let written = serde_json::to_value(&wire).expect("a record wire writes down");
    assert_eq!(written["schema_version"], serde_json::json!(2));
    assert_eq!(written["session_id"], serde_json::json!("r-session"));
    assert_eq!(written["cwd"], serde_json::json!("/workspace"));
    assert_eq!(written["raw_replay_exact"], serde_json::json!(true));
    assert_eq!(written["takeover_owner_pid"], serde_json::json!(null));
}

#[test]
fn a_record_wire_defaults_its_optional_fields_when_absent() {
    let read: RecordWire = serde_json::from_value(serde_json::json!({
        "session_id": "r-session",
        "owner_session_id": "r-session",
        "host_identity": "host",
        "backend_identity": "backend",
        "shell": "/bin/zsh",
        "cwd": "/workspace",
        "command": null,
        "backend": "native",
        "lifecycle": "running",
        "attention": {"attention": "background", "write_lease": "none"},
        "dimensions": {"rows": 24, "columns": 80},
        "pid": null,
        "process_token": null,
        "output_cursor": {"segment": 1, "offset": 0},
        "available_from": {"segment": 1, "offset": 0},
        "raw_gap": null,
        "screen_recovery": {"unavailable": "missing"},
        "checkpoint_payload_bytes": 0,
        "journal_payload_bytes": 0,
        "journal_files": [],
        "journal_cleanup_through": 0,
        "checkpoint_generation": 0,
        "checkpoint_cleanup_generation": null,
        "next_event_id": 1,
        "acknowledged_event_id": 0,
        "event_gap_through": 0,
        "event_cleanup_through": 0,
        "monitor_count": 0,
        "authority_generation": {"value": 1},
        "authority_revoked": false,
        "termination": null,
        "created_at_ms": 0,
        "updated_at_ms": 0,
    }))
    .expect("optional fields default when absent");
    assert_eq!(read.schema_version, RECORD_SCHEMA_VERSION);
    assert_eq!(read.takeover_owner_pid, None);
    assert_eq!(read.takeover_owner_process_token, None);
    assert!(!read.raw_replay_exact);
}

#[test]
fn parse_record_round_trips_what_record_wire_writes_down() {
    let record = a_record();
    let bytes = serde_json::to_vec(&record_wire(&record)).expect("a record wire writes down");
    assert_eq!(Ok(record), parse_record(&bytes));
}

#[test]
fn parse_record_rejects_malformed_json() {
    assert_eq!(Err(ParseRecordError::Invalid), parse_record(b"not json"));
}

#[test]
fn parse_record_rejects_an_unsupported_schema_version() {
    let mut written = serde_json::to_value(record_wire(&a_record())).expect("a record wire writes down");
    written["schema_version"] = serde_json::json!(RECORD_SCHEMA_VERSION + 1);
    let bytes = serde_json::to_vec(&written).expect("a record wire writes down");
    assert_eq!(Err(ParseRecordError::UnsupportedSchema), parse_record(&bytes));
}

#[test]
fn parse_record_rejects_a_record_that_does_not_hang_together() {
    let mut record = a_record();
    record.host_identity = String::new();
    let bytes = serde_json::to_vec(&record_wire(&record)).expect("a record wire writes down");
    assert_eq!(Err(ParseRecordError::Record(InvalidRecordError)), parse_record(&bytes));
}
