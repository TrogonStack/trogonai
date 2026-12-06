use super::*;
use crate::checkpoint::{CheckpointChecksum, CheckpointEnvelope, ScreenUnavailableReason};
use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("a segment past zero"), offset)
}

fn nowhere() -> ScreenRecovery {
    ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing)
}

fn facts(output: OutputPosition) -> SessionFacts {
    SessionFacts {
        session_id: SessionId::new("r-session").expect("a session name"),
        lifecycle: Lifecycle::Running,
        attention: AttentionState::idle(),
        backend: Backend::Native,
        persistence: PersistenceLevel::Durable,
        model_managed: true,
        timed_out: false,
        output,
        next_actions: AllowedControls::READ
            .with(AllowedControls::SCREEN)
            .with(AllowedControls::INSPECT)
            .with(AllowedControls::LIST),
    }
}

#[test]
fn output_is_written_as_text_when_it_is_text_and_as_bytes_when_it_is_not() {
    let position =
        OutputPosition::new(cursor(1, 0), None, None, nowhere()).expect("a session that has written nothing");
    let text = ReadResult::new(facts(position), b"hi".to_vec(), None).expect("a read that brings back text");
    let written = serde_json::to_string(&text).expect("a read writes down");
    assert!(written.contains(r#""output":"hi""#), "{written}");
    assert_eq!(
        serde_json::from_str::<ReadResult>(&written).expect("and reads back"),
        text
    );

    let raw = ReadResult::new(facts(position), vec![104, 0xff], None).expect("a read that brings back bytes");
    let written = serde_json::to_string(&raw).expect("a read writes down");
    assert!(written.contains(r#""output":[104,255]"#), "{written}");
    assert_eq!(
        serde_json::from_str::<ReadResult>(&written).expect("and reads back"),
        raw
    );
}

#[test]
fn an_outcome_that_carries_nothing_is_still_written_as_an_object() {
    assert_eq!(
        serde_json::to_string(&ReturnOutcome::Started).expect("an outcome writes down"),
        r#"{"started":{}}"#
    );
    assert_eq!(
        serde_json::to_string(&ReturnOutcome::Exited(3)).expect("an outcome writes down"),
        r#"{"exited":3}"#
    );
    let signal = ReturnOutcome::Signal(NonZeroU8::new(9).expect("a signal a child is killed by"));
    assert_eq!(
        serde_json::to_string(&signal).expect("an outcome writes down"),
        r#"{"signal":9}"#
    );
    assert_eq!(
        serde_json::from_str::<ReturnOutcome>(r#"{"signal":9}"#).expect("and reads back"),
        signal
    );
}

#[test]
fn a_status_or_a_signal_no_child_ends_with_is_refused_on_the_way_in() {
    assert!(serde_json::from_str::<ReturnOutcome>(r#"{"exited":300}"#).is_err());
    assert!(serde_json::from_str::<ReturnOutcome>(r#"{"exited":-1}"#).is_err());
    assert!(serde_json::from_str::<ReturnOutcome>(r#"{"signal":0}"#).is_err());
    assert!(serde_json::from_str::<ReturnOutcome>(r#"{"signal":300}"#).is_err());
}

#[test]
fn a_session_is_written_with_its_position_spread_out_the_way_the_contract_writes_it() {
    let position =
        OutputPosition::new(cursor(1, 8), None, None, nowhere()).expect("a session that has written something");
    let session = facts(position);
    let written = serde_json::to_string(&session).expect("a session writes down");
    assert!(written.contains(r#""output_cursor":"#), "{written}");
    assert!(written.contains(r#""unread_range":null"#), "{written}");
    assert!(written.contains(r#""raw_gap":null"#), "{written}");
    assert!(written.contains(r#""screen_recovery":"#), "{written}");
    assert!(!written.contains(r#""output":"#), "{written}");
    assert_eq!(
        serde_json::from_str::<SessionFacts>(&written).expect("and reads back"),
        session
    );
}

#[test]
fn output_a_session_has_not_written_is_refused_on_the_way_in() {
    let position =
        OutputPosition::new(cursor(1, 8), None, None, nowhere()).expect("a session that has written something");
    let written = serde_json::to_string(&facts(position)).expect("a session writes down");
    let ahead = written.replace(
        r#""unread_range":null"#,
        r#""unread_range":{"start":{"segment":1,"offset":8},"end":{"segment":1,"offset":9}}"#,
    );
    assert!(serde_json::from_str::<SessionFacts>(&ahead).is_err(), "{ahead}");
}

#[test]
fn the_sessions_are_written_under_the_name_the_contract_gives_them() {
    let position =
        OutputPosition::new(cursor(1, 0), None, None, nowhere()).expect("a session that has written nothing");
    let listed = ListResult::new(vec![facts(position)]).expect("one session");
    let written = serde_json::to_string(&listed).expect("a listing writes down");
    assert!(written.starts_with(r#"{"sessions":[{"#), "{written}");
    assert_eq!(
        serde_json::from_str::<ListResult>(&written).expect("and reads back"),
        listed
    );
}

#[test]
fn a_session_inspect_is_written_with_shell_cwd_and_command_only() {
    let position =
        OutputPosition::new(cursor(1, 0), None, None, nowhere()).expect("a session that has written nothing");
    let read = InspectResult {
        session: facts(position),
        shell: ShellPath::new("/bin/sh").expect("a shell that lives somewhere"),
        cwd: AuthorityText::new("/tmp").expect("somewhere to run"),
        command: None,
    };
    let written = serde_json::to_string(&read).expect("a session read writes down");
    assert!(!written.contains(r#""monitors""#), "{written}");
    assert!(!written.contains(r#""events""#), "{written}");
    assert_eq!(
        serde_json::from_str::<InspectResult>(&written).expect("and reads back"),
        read
    );
}

#[test]
fn nothing_is_offered_from_past_where_the_output_was_written() {
    let ahead = RawRange::new(cursor(1, 8), cursor(1, 40)).expect("a range that runs forward");
    assert_eq!(
        OutputPosition::new(cursor(1, 16), Some(ahead), None, nowhere()),
        Err(InvalidOutputPositionError::UnreadRangeAhead),
    );
}

#[test]
fn a_gap_cannot_end_past_where_the_output_was_written() {
    let gap = RawGap::new(cursor(1, 8), cursor(1, 40)).expect("a gap that runs forward");
    assert_eq!(
        OutputPosition::new(cursor(1, 16), None, Some(gap), nowhere()),
        Err(InvalidOutputPositionError::GapAhead),
    );
}

#[test]
fn a_saved_screen_cannot_be_taken_from_past_where_the_output_was_written() {
    let saved = CheckpointEnvelope::new(
        NonZeroU16::new(1).expect("a revision past zero"),
        cursor(1, 40),
        NonZeroU32::new(4).expect("a payload past zero"),
        CheckpointChecksum::of(b"beep"),
    )
    .expect("a payload within the bound");
    assert_eq!(
        OutputPosition::new(cursor(1, 16), None, None, ScreenRecovery::Available(saved)),
        Err(InvalidOutputPositionError::CheckpointAhead),
    );
}

#[test]
fn a_position_that_offers_what_was_written_is_a_position() {
    let read = RawRange::new(cursor(1, 8), cursor(1, 16)).expect("a range that runs forward");
    let position =
        OutputPosition::new(cursor(1, 16), Some(read), None, nowhere()).expect("a position that offers written output");
    assert_eq!(position.cursor(), cursor(1, 16));
    assert_eq!(position.unread_range(), Some(read));
    assert_eq!(position.raw_gap(), None);
    assert_eq!(position.screen_recovery(), nowhere());
}

#[test]
fn a_read_brings_back_no_more_than_a_frame_carries() {
    let position = OutputPosition::new(cursor(1, 0), None, None, nowhere()).expect("a fresh position");
    assert_eq!(
        ReadResult::new(facts(position), vec![0; MAX_HOST_FRAME_BYTES + 1], None),
        Err(InvalidReadResultError::TooMuchOutput),
    );
}

#[test]
fn a_read_brings_back_output_that_was_written() {
    let position = OutputPosition::new(cursor(1, 16), None, None, nowhere()).expect("a position");
    let ahead = RawRange::new(cursor(1, 16), cursor(1, 40)).expect("a range that runs forward");
    assert_eq!(
        ReadResult::new(facts(position), Vec::new(), Some(ahead)),
        Err(InvalidReadResultError::RangeAhead),
    );
}

#[test]
fn no_more_is_accepted_than_a_write_carries() {
    let position = OutputPosition::new(cursor(1, 0), None, None, nowhere()).expect("a fresh position");
    assert_eq!(
        WriteResult::new(facts(position), MAX_WRITE_BYTES as u32 + 1),
        Err(TooManyAcceptedBytesError),
    );
    assert!(WriteResult::new(facts(position), MAX_WRITE_BYTES as u32).is_ok());
}

#[test]
fn a_listing_names_no_more_sessions_than_a_listing_names() {
    let position = OutputPosition::new(cursor(1, 0), None, None, nowhere()).expect("a fresh position");
    let sessions = (0..=MAX_LIST_RESULTS).map(|_| facts(position)).collect();
    assert_eq!(ListResult::new(sessions), Err(TooManySessionsError));
}

#[test]
fn an_outcome_says_which_action_it_answers() {
    let refusal = ActionOutcome::Failure(StructuredError {
        action: Action::Read,
        code: StructuredErrorCode::CursorGap,
        session_id: None,
        retryable: false,
    });
    assert_eq!(refusal.action(), Action::Read);
    assert_eq!(
        StructuredErrorCode::PathOutsideWorkspace.code(),
        "path_outside_workspace"
    );
}
