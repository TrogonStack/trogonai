use trogonai_harness_host::CancelToken;
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, SessionId};

use super::*;
use crate::durable_state::DurableSessionPreferences;
use crate::event_log::{Envelope, Event, PreferencesChanged, SessionStarted, encode_frame};
use crate::layout::WorkspaceRoot;

fn named(byte: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([byte; EventIdentifier::BYTES])
}

fn at(number: u64) -> NonZeroU64 {
    NonZeroU64::new(number).expect("a number a log counts with")
}

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("an absolute root")
}

fn started(name: &str) -> Event {
    Event::SessionStarted(SessionStarted {
        id: SessionId::new(name).expect("a session name"),
        created_at: UnixMillis::new(10),
        origin_workspace_root: root("/tmp/origin"),
        workspace_root: root("/tmp/current"),
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        preferences: DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        },
        subagent_child: false,
    })
}

fn frame(generation: EventIdentifier, seq: u64, id: EventIdentifier, event: Event) -> String {
    encode_frame(&Envelope {
        log_generation: generation,
        seq: at(seq),
        event_id: id,
        timestamp: UnixMillis::new(10 * i64::try_from(seq).expect("a small number")),
        event,
    })
    .expect("a frame this wrote")
}

struct Log {
    text: String,
    first: CommitPosition,
    complete: CommitPosition,
}

fn log() -> Log {
    let generation = named(0x10);
    let first_id = named(0x20);
    let second_id = named(0x30);
    let first = frame(generation, 1, first_id, started("replay-boundary"));
    let second = frame(
        generation,
        2,
        second_id,
        Event::PreferencesChanged(PreferencesChanged {
            fast_mode: Some(true),
            ..PreferencesChanged::default()
        }),
    );
    let first_bytes = at(first.len() as u64);
    let complete_bytes = at((first.len() + second.len()) as u64);
    Log {
        text: first + &second,
        first: CommitPosition {
            log_generation: generation,
            through_seq: at(1),
            through_event_id: first_id,
            through_event_log_bytes: first_bytes,
        },
        complete: CommitPosition {
            log_generation: generation,
            through_seq: at(2),
            through_event_id: second_id,
            through_event_log_bytes: complete_bytes,
        },
    }
}

#[test]
fn a_log_read_to_a_boundary_stops_at_the_session_that_boundary_held() {
    let log = log();
    assert_eq!(
        scan_commit_position(&log.text, log.first).expect("a boundary this log ends"),
        log.first.boundary()
    );

    let state = replay_boundary(&log.text, log.first).expect("a session this log holds");
    assert_eq!(state.id.as_str(), "replay-boundary");
    assert!(!state.preferences.fast_mode);

    let whole = replay_boundary(&log.text, log.complete).expect("a session this log holds");
    assert!(whole.preferences.fast_mode);
}

#[test]
fn a_session_carried_on_from_a_checkpoint_ends_where_a_whole_read_would() {
    let log = log();
    let checkpoint = replay_boundary(&log.text, log.first).expect("a session this log holds");
    let resumed = replay_from_checkpoint(&log.text, log.first, checkpoint, log.complete).expect("the rest of the log");
    assert!(resumed.preferences.fast_mode);
    assert_eq!(
        resumed,
        replay_boundary(&log.text, log.complete).expect("a session this log holds")
    );
}

#[test]
fn a_checkpoint_already_at_the_boundary_asked_for_is_handed_straight_back() {
    let log = log();
    let checkpoint = replay_boundary(&log.text, log.first).expect("a session this log holds");
    let same =
        replay_from_checkpoint(&log.text, log.first, checkpoint.clone(), log.first).expect("the session it was given");
    assert_eq!(same, checkpoint);
    assert!(!same.preferences.fast_mode);
}

#[test]
fn a_checkpoint_that_names_the_boundary_differently_is_not_that_boundary() {
    let log = log();
    let checkpoint = replay_boundary(&log.text, log.first).expect("a session this log holds");

    let mut renamed = log.first;
    renamed.through_event_id = named(0xff);
    assert_eq!(
        replay_from_checkpoint(&log.text, log.first, checkpoint.clone(), renamed),
        Err(ReplayError::InvalidSessionFormat)
    );

    let mut elsewhere = log.complete;
    elsewhere.through_event_id = named(0xff);
    assert_eq!(
        replay_from_checkpoint(&log.text, log.first, checkpoint, elsewhere),
        Err(ReplayError::InvalidSessionFormat)
    );
}

#[test]
fn a_checkpoint_from_another_run_or_from_after_the_boundary_is_refused() {
    let log = log();
    let state = replay_boundary(&log.text, log.first).expect("a session this log holds");

    let mut another_run = log.first;
    another_run.log_generation = named(0x99);
    assert_eq!(
        replay_from_checkpoint(&log.text, another_run, state.clone(), log.complete),
        Err(ReplayError::InvalidSessionFormat)
    );

    assert_eq!(
        replay_from_checkpoint(&log.text, log.complete, state.clone(), log.first),
        Err(ReplayError::InvalidSessionFormat)
    );

    let mut past_the_end = log.first;
    past_the_end.through_event_log_bytes = log.complete.through_event_log_bytes;
    assert_eq!(
        replay_from_checkpoint(&log.text, past_the_end, state, log.complete),
        Err(ReplayError::InvalidSessionFormat)
    );
}

#[test]
fn a_boundary_past_what_the_log_holds_is_not_a_boundary_the_log_ends() {
    let log = log();
    let mut past_the_end = log.complete;
    past_the_end.through_event_log_bytes = at(log.text.len() as u64 + 1);
    assert_eq!(
        replay_boundary(&log.text, past_the_end),
        Err(ReplayError::InvalidSessionFormat)
    );

    let mut mid_frame = log.complete;
    mid_frame.through_event_log_bytes = at(log.first.through_event_log_bytes.get() + 1);
    assert_eq!(
        replay_boundary(&log.text, mid_frame),
        Err(ReplayError::InvalidSessionFormat)
    );
}

#[test]
fn a_whole_log_reads_back_only_as_the_boundary_it_was_copied_at() {
    let log = log();
    let replayed = replay_exact_position(
        &log.text,
        log.complete.log_generation,
        log.complete.through_seq,
        log.complete.through_event_log_bytes,
    )
    .expect("the session the whole log holds");
    assert_eq!(replayed.position, log.complete);
    assert!(replayed.state.preferences.fast_mode);
    assert_eq!(
        replay_exact_position(
            &log.text,
            log.complete.log_generation,
            log.complete.through_seq,
            log.complete.through_event_log_bytes,
        )
        .expect("the session the whole log holds")
        .state,
        replayed.state
    );

    assert_eq!(
        replay_exact_position(
            &log.text,
            log.complete.log_generation,
            log.first.through_seq,
            log.complete.through_event_log_bytes,
        )
        .map(|replay| replay.state),
        Err(ReplayError::InvalidSessionFormat),
        "a log longer than the boundary is not that boundary"
    );
    assert_eq!(
        replay_exact_position(
            &log.text,
            named(0x99),
            log.complete.through_seq,
            log.complete.through_event_log_bytes,
        )
        .map(|replay| replay.state),
        Err(ReplayError::InvalidSessionFormat)
    );
    assert_eq!(
        replay_exact_position(
            &log.text,
            log.complete.log_generation,
            log.complete.through_seq,
            log.first.through_event_log_bytes,
        )
        .map(|replay| replay.state),
        Err(ReplayError::InvalidSessionFormat),
        "the log has to be exactly as long as it was copied"
    );
}

#[test]
fn a_log_opens_with_the_frame_that_starts_the_session_it_belongs_to() {
    let log = log();
    assert_eq!(
        read_first_generation(&log.text).expect("the run this log is"),
        log.first.log_generation
    );

    let second_first = frame(
        named(0x10),
        2,
        named(0x30),
        Event::PreferencesChanged(PreferencesChanged {
            fast_mode: Some(true),
            ..PreferencesChanged::default()
        }),
    );
    assert_eq!(
        read_first_generation(&second_first),
        Err(ReplayError::InvalidSessionFormat)
    );
    assert_eq!(read_first_generation(""), Err(ReplayError::InvalidSessionFormat));
}

#[test]
fn a_position_written_down_for_recovery_says_whether_it_still_holds() {
    let log = log();
    assert_eq!(
        validate_commit_position_for_recovery(&log.text, log.first).expect("a log this trogonai reads"),
        RecoveryValidation::Valid
    );

    let mut renamed = log.first;
    renamed.through_event_id = named(0xff);
    assert_eq!(
        validate_commit_position_for_recovery(&log.text, renamed).expect("a log this trogonai reads"),
        RecoveryValidation::Invalid
    );

    let ahead = log.text.replace("\"schema_version\":1", "\"schema_version\":7");
    assert_eq!(
        validate_commit_position_for_recovery(&ahead, log.first),
        Err(ReplayError::UnsupportedSessionSchema),
        "a log this trogonai cannot read is not a log this trogonai calls invalid"
    );
}

#[test]
fn a_frame_is_read_from_where_it_starts_to_the_newline_that_closes_it() {
    let log = log();
    let first = read_line_at(&log.text, 0, log.text.len() as u64)
        .expect("a log this reads")
        .expect("a frame at the start");
    assert!(first.bytes.ends_with('\n'));
    assert_eq!(first.next_offset, log.first.through_event_log_bytes.get());

    let second = read_line_at(&log.text, first.next_offset, log.text.len() as u64)
        .expect("a log this reads")
        .expect("a frame after the first");
    assert_eq!(second.next_offset, log.text.len() as u64);

    assert_eq!(
        read_line_at(&log.text, log.text.len() as u64, log.text.len() as u64).expect("a log this reads"),
        None
    );
    assert_eq!(read_line_at(&log.text, 0, 0).expect("a log this reads"), None);
}

#[test]
fn where_the_log_stands_is_where_a_screen_painted_for_it_was_taken() {
    let position = CommitPosition {
        log_generation: named(0x40),
        through_seq: at(7),
        through_event_id: named(0x50),
        through_event_log_bytes: at(920),
    };

    assert_eq!(
        position.resume_view_boundary(),
        ResumeViewBoundary {
            log_generation: named(0x40),
            seq: 7,
            event_log_bytes: 920,
        }
    );
}

#[test]
fn a_frame_the_bytes_run_out_before_the_end_of_is_a_truncated_frame() {
    let malformed = "{not-json}\n";
    let position = CommitPosition {
        log_generation: named(0x40),
        through_seq: at(1),
        through_event_id: named(0x50),
        through_event_log_bytes: at(malformed.len() as u64),
    };
    assert_eq!(
        replay_boundary(malformed, position),
        Err(ReplayError::InvalidSessionFormat)
    );
    assert_eq!(
        scan_commit_position(malformed, position),
        Err(ReplayError::InvalidSessionFormat)
    );
    assert_eq!(
        read_line_at(malformed, 0, malformed.len() as u64 - 1),
        Err(ReplayError::TruncatedEventFrame)
    );
}

#[test]
fn a_committed_prefix_replays_while_bytes_after_it_are_ignored() {
    let log = log();
    let imported = replay_committed_prefix(
        &log.text,
        log.first.log_generation,
        log.first.through_seq,
        log.first.through_event_log_bytes,
    )
    .expect("the prefix the log committed to");
    assert_eq!(imported.position, log.first);
    assert!(!imported.state.preferences.fast_mode);

    assert_eq!(
        replay_exact_position(
            &log.text,
            log.first.log_generation,
            log.first.through_seq,
            log.first.through_event_log_bytes,
        ),
        Err(ReplayError::InvalidSessionFormat),
        "a whole log longer than the boundary is not that boundary"
    );
}

#[test]
fn a_log_opens_with_whether_it_is_a_subagent_child() {
    let log = log();
    assert!(!read_subagent_child_identity(&log.text).expect("a log this reads"));

    let child = frame(
        named(0x10),
        1,
        named(0x20),
        Event::SessionStarted(SessionStarted {
            id: SessionId::new("child").expect("a session name"),
            created_at: UnixMillis::new(10),
            origin_workspace_root: root("/tmp/origin"),
            workspace_root: root("/tmp/current"),
            conversation_language: ConversationLanguage::new("en").expect("a language"),
            preferences: DurableSessionPreferences {
                provider: None,
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("r-model").expect("a model name"),
                effort: ReasoningEffort::Auto,
                fast_mode: false,
            },
            subagent_child: true,
        }),
    );
    assert!(read_subagent_child_identity(&child).expect("a log this reads"));
}

#[test]
fn a_cancelled_line_read_is_not_a_line() {
    let log = log();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        read_line_at_cancellable(&log.text, 0, log.text.len() as u64, &cancel),
        Err(ReplayError::Cancelled)
    );
}

#[test]
fn a_frame_holding_more_than_one_frame_may_is_refused_before_it_is_read() {
    let mut oversized = "x".repeat(EVENT_FRAME_MAX_BYTES);
    oversized.push('\n');
    assert_eq!(
        read_line_at(&oversized, 0, oversized.len() as u64),
        Err(ReplayError::EventFrameTooLarge)
    );
    assert_eq!(
        read_line_at(&oversized, 0, oversized.len() as u64 - 1),
        Err(ReplayError::TruncatedEventFrame),
        "the bytes a frame may hold, with nothing closing them, is a frame still being written"
    );

    let unterminated = "x".repeat(EVENT_FRAME_MAX_BYTES + 1);
    assert_eq!(
        read_line_at(&unterminated, 0, unterminated.len() as u64),
        Err(ReplayError::EventFrameTooLarge),
        "past that, no newline can arrive that would make it a frame"
    );
}
