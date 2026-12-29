use trogonai_harness_host::memory::FixedEntropy;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::service_tier::ServiceTierPreference;

use super::*;

const STARTED_AT: i64 = 1_700_000_000_000;

struct Counter(u8);

impl IdentifierSource for Counter {
    fn next(&mut self) -> EventIdentifier {
        self.0 += 1;
        named(self.0)
    }
}

fn named(byte: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([byte; EventIdentifier::BYTES])
}

fn at(sequence: u64) -> NonZeroU64 {
    NonZeroU64::new(sequence).expect("a frame number")
}

fn model() -> ModelId {
    ModelId::new("anthropic/claude-opus-4").expect("a model name")
}

fn root(raw: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(raw).expect("an absolute root")
}

fn turn(text: &str) -> HistoryTurn {
    HistoryTurn::from(AssistantHistoryTurn::new(UserTurn::new(text), "answered"))
}

fn claimed(text: &str, work_id: &WorkId) -> HistoryTurn {
    HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new(text).for_work(work_id.clone()),
        "answered",
    ))
}

fn work(raw: &str) -> WorkId {
    WorkId::new(raw).expect("a work id")
}

const OLD_USAGE: &str = concat!(
    "{\"billing\":\"complete\",\"api_duration_complete\":true,\"wall_duration_complete\":true,",
    "\"code_complete\":true,\"next_sequence\":2,\"settled_through_sequence\":1,\"api_duration_ms\":10,",
    "\"wall_duration_ms\":20,\"total_cost\":1,\"input_tokens\":1,\"output_tokens\":3,",
    "\"cache_read_tokens\":2,\"cache_write_tokens\":0,\"billable_web_search_calls\":0,",
    "\"lines_added\":0,\"lines_removed\":0,\"models\":[{\"model\":\"rust/test1\",",
    "\"first_sequence\":1,\"total_cost\":1,\"input_tokens\":1,\"output_tokens\":3,",
    "\"cache_read_tokens\":2,\"cache_write_tokens\":0,\"billable_web_search_calls\":0}],",
    "\"pending\":[]}"
);

fn old_usage_frame(sequence: u64, timestamp: i64, payload: &str) -> String {
    encode_frame(&frame(sequence, timestamp, Event::UsageCheckpointed(UsageCheckpointed)))
        .expect("a frame")
        .replace("\"payload\":{\"usage\":null}", &format!("\"payload\":{payload}"))
}

fn checkpoint() -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: crate::durable_state::RecoveryCheckpointDisposition::Continuable,
        turn_id: at(4),
        user: UserTurn::new("keep going"),
        assistant_source: crate::durable::DurableBytes::new("as far as it got"),
        execution: trogonai_harness_types::execution::ExecutionMemory::default(),
        cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
        action: trogonai_harness_types::ModelRecoveryAction::ContinuingResponse,
        tool_state: crate::durable_state::RecoveryToolState::Uncertain,
        authority: crate::turn_authority::TurnAuthority::new(
            trogonai_harness_types::ProviderId::Gateway,
            ModelId::new("anthropic/claude-sonnet-4").expect("a model name"),
        ),
        requested_fast_mode: true,
        fast_mode: false,
        attempts: crate::durable_state::ProviderAttempts::restored(
            std::num::NonZeroUsize::new(3).expect("three"),
            1,
            true,
        )
        .expect("a budget that adds up"),
    }
}

fn session_started() -> Event {
    Event::SessionStarted(SessionStarted {
        id: SessionId::new("01HZ").expect("a session name"),
        created_at: UnixMillis::new(STARTED_AT),
        origin_workspace_root: root("/projects/trogonai"),
        workspace_root: root("/projects/trogonai"),
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        preferences: DurableSessionPreferences::new(model()),
        subagent_child: false,
    })
}

fn frame(sequence: u64, timestamp: i64, event: Event) -> Envelope {
    Envelope {
        log_generation: named(0xAA),
        seq: at(sequence),
        event_id: named(u8::try_from(sequence).expect("a small frame number")),
        timestamp: UnixMillis::new(timestamp),
        event,
    }
}

fn log(frames: &[Envelope]) -> String {
    let mut out = String::new();
    for envelope in frames {
        out.push_str(&encode_frame(envelope).expect("a frame this wrote"));
    }
    out
}

fn started_state() -> DurableSessionState {
    reduce_jsonl(&log(&[frame(1, STARTED_AT, session_started())]), None)
        .expect("a session one frame started")
        .state
}

#[test]
fn every_event_a_log_can_hold_is_spelled_one_way() {
    let kinds = [
        Kind::SessionStarted,
        Kind::PreferencesChanged,
        Kind::WorkspaceRebound,
        Kind::HistoryTurnCommitted,
        Kind::UsageCheckpointed,
        Kind::RecoveryCheckpointSet,
        Kind::RecoveryCheckpointCleared,
        Kind::StateReplacementStarted,
        Kind::StateReplacementChunk,
        Kind::StateReplacementCommitted,
    ];
    for kind in kinds {
        assert_eq!(Kind::parse(kind.label()), Some(kind));
    }
    assert_eq!(Kind::parse("session_ended"), None);

    let reasons = [
        ReplacementReason::Compaction,
        ReplacementReason::Migration,
        ReplacementReason::Recovery,
        ReplacementReason::LogCompaction,
    ];
    for reason in reasons {
        assert_eq!(ReplacementReason::parse(reason.label()), Some(reason));
    }
    assert_eq!(ReplacementReason::parse("because"), None);
}

#[test]
fn an_identifier_has_exactly_one_spelling() {
    let identifier = named(0xAB);
    assert_eq!(identifier.to_string(), "ab".repeat(EventIdentifier::BYTES));
    assert_eq!(EventIdentifier::parse(&identifier.to_string()), Some(identifier));
    assert_eq!(EventIdentifier::parse(&"AB".repeat(EventIdentifier::BYTES)), None);
    assert_eq!(EventIdentifier::parse("ab"), None);
}

#[test]
fn a_frame_reads_back_as_the_frame_that_was_written() {
    let envelope = frame(1, STARTED_AT, session_started());
    let line = encode_frame(&envelope).expect("a frame this wrote");
    assert!(line.ends_with('\n'));
    assert!(line.starts_with("{\"schema_version\":1,\"log_generation\":\""));

    let read = decode_frame(&line).expect("a frame this reads");
    assert_eq!(read, envelope);
    assert_eq!(encode_frame(&read).expect("a frame this wrote"), line);
}

#[test]
fn a_frame_without_its_newline_is_not_a_frame() {
    let line = encode_frame(&frame(1, STARTED_AT, session_started())).expect("a frame");
    assert_eq!(
        decode_frame(line.trim_end_matches('\n')),
        Err(EventLogError::InvalidFrame)
    );
    let two = format!("{line}{line}");
    assert_eq!(decode_frame(&two), Err(EventLogError::InvalidFrame));
}

#[test]
fn a_frame_from_a_schema_this_does_not_read_is_refused() {
    let line = encode_frame(&frame(1, STARTED_AT, session_started())).expect("a frame");
    let ahead = line.replace("\"schema_version\":1", "\"schema_version\":7");
    assert_eq!(decode_frame(&ahead), Err(EventLogError::UnsupportedSchema));
}

#[test]
fn frames_have_to_run_unbroken_within_one_run_of_the_log() {
    let mut validator = SequenceValidator::default();
    validator
        .validate(&frame(1, STARTED_AT, session_started()))
        .expect("the first frame");
    assert_eq!(
        validator.validate(&frame(3, STARTED_AT, Event::RecoveryCheckpointCleared)),
        Err(EventLogError::NonContiguousSequence)
    );

    let mut elsewhere = frame(2, STARTED_AT, Event::RecoveryCheckpointCleared);
    elsewhere.log_generation = named(0xBB);
    assert_eq!(validator.validate(&elsewhere), Err(EventLogError::GenerationChanged));
    validator
        .validate(&frame(2, STARTED_AT, Event::RecoveryCheckpointCleared))
        .expect("the frame that follows");
    assert_eq!(validator.next_seq, at(3));
}

#[test]
fn the_frame_cap_counts_the_newline_that_ends_the_frame() {
    let mut oversized = "x".repeat(EVENT_FRAME_MAX_BYTES);
    oversized.push('\n');
    assert_eq!(decode_frame(&oversized), Err(EventLogError::FrameTooLarge));
    assert_eq!(reduce_jsonl(&oversized, None), Err(EventLogError::FrameTooLarge));

    let huge = frame(
        1,
        STARTED_AT,
        Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("en").expect("a language"),
            total_input_tokens: 1,
            total_output_tokens: 1,
            work_id: None,
            turn: turn(&"a".repeat(EVENT_FRAME_MAX_BYTES)),
        }),
    );
    assert_eq!(encode_frame(&huge), Err(EventLogError::FrameTooLarge));
}

#[test]
fn a_log_that_ends_part_way_through_a_frame_says_so() {
    let mut source = log(&[frame(1, STARTED_AT, session_started())]);
    source.push_str("{\"schema_version\":1");
    assert_eq!(reduce_jsonl(&source, None), Err(EventLogError::TruncatedFrame));
}

#[test]
fn a_log_that_never_started_a_session_reduces_to_nothing() {
    assert_eq!(reduce_jsonl("", None), Err(EventLogError::MissingSessionStarted));
    let orphan = log(&[frame(1, STARTED_AT, Event::RecoveryCheckpointCleared)]);
    assert_eq!(reduce_jsonl(&orphan, None), Err(EventLogError::MissingSessionStarted));
}

#[test]
fn a_session_can_only_be_started_once() {
    let twice = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(2, STARTED_AT + 1, session_started()),
    ]);
    assert_eq!(reduce_jsonl(&twice, None), Err(EventLogError::ImmutableSessionIdentity));
}

#[test]
fn a_reduction_takes_its_times_from_the_frames_that_carry_them() {
    let source = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(
            2,
            STARTED_AT + 5,
            Event::PreferencesChanged(PreferencesChanged {
                provider: None,
                service_tier: None,
                model: None,
                effort: None,
                fast_mode: Some(true),
            }),
        ),
        frame(
            3,
            STARTED_AT + 9,
            Event::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: ConversationLanguage::new("es").expect("a language"),
                total_input_tokens: 120,
                total_output_tokens: 45,
                work_id: None,
                turn: turn("first"),
            }),
        ),
    ]);
    let reduced = reduce_jsonl(&source, None).expect("a session these frames add up to");
    assert_eq!(reduced.state.created_at.as_millis(), STARTED_AT);
    assert_eq!(reduced.state.updated_at.as_millis(), STARTED_AT + 9);
    assert!(reduced.state.preferences.fast_mode);
    assert_eq!(reduced.state.conversation_language.as_str(), "es");
    assert_eq!(reduced.state.total_input_tokens, 120);
    assert_eq!(reduced.state.total_output_tokens, 45);
    assert_eq!(reduced.state.history.len(), 1);
    assert_eq!(reduced.truncate_from, None);
    assert_eq!(reduced.bytes_consumed, source.len() as u64);
    let through = reduced.through.expect("a last frame that counted");
    assert_eq!(through.seq, at(3));
    assert_eq!(through.byte_offset, source.len() as u64);
}

#[test]
fn a_session_moves_between_projects_only_from_the_one_it_is_in() {
    let moved = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(
            2,
            STARTED_AT + 1,
            Event::WorkspaceRebound(WorkspaceRebound {
                previous_workspace_root: root("/projects/trogonai"),
                workspace_root: root("/projects/other-project"),
            }),
        ),
    ]);
    let reduced = reduce_jsonl(&moved, None).expect("a session that moved");
    assert_eq!(reduced.state.workspace_root.as_str(), "/projects/other-project");
    assert_eq!(reduced.state.origin_workspace_root.as_str(), "/projects/trogonai");

    let elsewhere = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(
            2,
            STARTED_AT + 1,
            Event::WorkspaceRebound(WorkspaceRebound {
                previous_workspace_root: root("/somewhere/else"),
                workspace_root: root("/projects/other-project"),
            }),
        ),
    ]);
    assert_eq!(
        reduce_jsonl(&elsewhere, None),
        Err(EventLogError::ImmutableSessionIdentity)
    );
}

#[test]
fn a_committed_turn_forgets_the_turn_that_was_cut_off() {
    let source = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(
            2,
            STARTED_AT + 1,
            Event::RecoveryCheckpointSet(Box::new(RecoveryCheckpointSet {
                checkpoint: checkpoint(),
            })),
        ),
    ]);
    let interrupted = reduce_jsonl(&source, None).expect("a session with a turn cut off");
    assert!(interrupted.state.recovery_checkpoint.is_some());

    let committed = format!(
        "{source}{}",
        encode_frame(&frame(
            3,
            STARTED_AT + 2,
            Event::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: ConversationLanguage::new("en").expect("a language"),
                total_input_tokens: 1,
                total_output_tokens: 2,
                work_id: None,
                turn: turn("first"),
            }),
        ))
        .expect("a frame")
    );
    let reduced = reduce_jsonl(&committed, None).expect("a session that finished its turn");
    assert_eq!(reduced.state.recovery_checkpoint, None);

    let cleared = format!(
        "{source}{}",
        encode_frame(&frame(3, STARTED_AT + 2, Event::RecoveryCheckpointCleared)).expect("a frame")
    );
    let reduced = reduce_jsonl(&cleared, None).expect("a session that gave up its turn");
    assert_eq!(reduced.state.recovery_checkpoint, None);
    assert_eq!(reduced.state.updated_at.as_millis(), STARTED_AT + 2);
}

#[test]
fn an_old_usage_checkpoint_replays_as_nothing_but_the_last_update() {
    let source = format!(
        "{}{}",
        log(&[frame(1, STARTED_AT, session_started())]),
        old_usage_frame(2, STARTED_AT + 1, &format!("{{\"usage\":{OLD_USAGE}}}")),
    );
    let reduced = reduce_jsonl(&source, None).expect("an old session that spent something");
    assert_eq!(
        reduced.state,
        DurableSessionState {
            updated_at: UnixMillis::new(STARTED_AT + 1),
            ..started_state()
        }
    );
    assert_eq!(reduced.through.map(|through| through.seq), Some(at(2)));
}

#[test]
fn an_old_usage_checkpoint_frame_still_needs_its_one_key() {
    let decoded = decode_frame(&old_usage_frame(2, STARTED_AT, &format!("{{\"usage\":{OLD_USAGE}}}")))
        .expect("an old usage frame");
    assert_eq!(decoded.event, Event::UsageCheckpointed(UsageCheckpointed));

    for payload in ["{}", "{\"usage\":null,\"extra\":1}", "null"] {
        assert_eq!(
            decode_frame(&old_usage_frame(2, STARTED_AT, payload)),
            Err(EventLogError::InvalidFrame),
            "{payload}"
        );
    }
}

#[test]
fn a_usage_checkpoint_is_written_without_a_snapshot() {
    let line = encode_frame(&frame(2, STARTED_AT, Event::UsageCheckpointed(UsageCheckpointed))).expect("a frame");
    assert!(line.contains("\"payload\":{\"usage\":null}"), "{line}");
    assert_eq!(
        decode_frame(&line).expect("a frame this wrote").event,
        Event::UsageCheckpointed(UsageCheckpointed)
    );
}

#[test]
fn an_old_session_start_with_usage_loads_without_it() {
    let line = encode_frame(&frame(1, STARTED_AT, session_started())).expect("a frame");
    let old = line.replacen("}}\n", &format!(",\"usage\":{OLD_USAGE}}}}}\n"), 1);
    assert_ne!(old, line);
    assert!(old.ends_with(&format!(",\"usage\":{OLD_USAGE}}}}}\n")), "{old}");

    let reduced = reduce_jsonl(&old, None).expect("an old session start");
    assert_eq!(reduced.state, started_state());
    assert_eq!(
        encode_frame(&decode_frame(&old).expect("an old frame")).expect("a frame"),
        line,
        "the old usage is not written back"
    );
}

#[test]
fn a_committed_turn_takes_the_work_the_event_names() {
    let job = work("job-9");
    let source = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(
            2,
            STARTED_AT + 1,
            Event::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: ConversationLanguage::new("en").expect("a language"),
                total_input_tokens: 1,
                total_output_tokens: 2,
                work_id: Some(job.clone()),
                turn: turn("first"),
            }),
        ),
    ]);
    let reduced = reduce_jsonl(&source, None).expect("a session a manager drove");
    assert_eq!(
        crate::turn::history_turn_work_id(&reduced.state.history.turns()[0]),
        Some(&job)
    );
    assert_eq!(reduced.state.last_subagent_work_id, Some(job));
}

#[test]
fn a_turn_and_an_event_that_name_different_work_are_refused() {
    let job = work("job-4");
    let committed = frame(
        2,
        STARTED_AT + 1,
        Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("en").expect("a language"),
            total_input_tokens: 1,
            total_output_tokens: 2,
            work_id: Some(job.clone()),
            turn: claimed("first", &job),
        }),
    );
    let agreeing = encode_frame(&committed).expect("a frame this wrote");

    let mut conflicting = agreeing.clone();
    let named_work = conflicting
        .rfind("\"work_id\":\"job-4\"")
        .expect("the work the event names");
    conflicting.replace_range(
        named_work..named_work + "\"work_id\":\"job-4\"".len(),
        "\"work_id\":\"job-9\"",
    );
    assert_eq!(
        decode_frame(&conflicting),
        Err(EventLogError::InvalidFrame),
        "a frame that claims a turn another manager already claimed is not one trogonai wrote"
    );

    let unclaimed = frame(
        2,
        STARTED_AT + 1,
        Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("en").expect("a language"),
            total_input_tokens: 1,
            total_output_tokens: 2,
            work_id: None,
            turn: claimed("first", &job),
        }),
    );
    assert_eq!(
        encode_frame(&unclaimed),
        Err(EventLogError::InvalidFrame),
        "an event that names no work cannot commit a turn that belongs to some"
    );

    let source = format!("{}{agreeing}", log(&[frame(1, STARTED_AT, session_started())]));
    let reduced = reduce_jsonl(&source, None).expect("a session a manager drove");
    assert_eq!(
        crate::turn::history_turn_work_id(&reduced.state.history.turns()[0]),
        Some(&job)
    );
}

#[test]
fn a_provider_change_is_kept_and_written_at_a_schema_older_readers_refuse() {
    let provider_change = frame(
        2,
        STARTED_AT + 1,
        Event::PreferencesChanged(PreferencesChanged {
            provider: Some(Box::new(trogonai_harness_types::ProviderId::Codex)),
            model: Some(ModelId::new("gpt-5").expect("a model")),
            ..PreferencesChanged::default()
        }),
    );
    let encoded = encode_frame(&provider_change).expect("a frame");
    // Older readers refuse unknown payload keys as corruption. A schema
    // they do not know is a clean refusal instead.
    assert!(encoded.starts_with("{\"schema_version\":5,"), "{encoded}");
    assert!(encoded.contains("\"provider\":\"codex\""), "{encoded}");

    let source = log(&[
        frame(1, STARTED_AT, session_started()),
        provider_change,
        frame(
            3,
            STARTED_AT + 2,
            Event::PreferencesChanged(PreferencesChanged {
                fast_mode: Some(true),
                ..PreferencesChanged::default()
            }),
        ),
    ]);
    let reduced = reduce_jsonl(&source, None).expect("a session that changed provider");
    // A later change that names no provider leaves the choice alone.
    assert_eq!(
        reduced.state.preferences.provider.as_deref(),
        Some(&trogonai_harness_types::ProviderId::Codex)
    );
}

#[test]
fn a_change_that_names_no_provider_keeps_its_old_schema() {
    let encoded = encode_frame(&frame(
        2,
        STARTED_AT,
        Event::PreferencesChanged(PreferencesChanged {
            fast_mode: Some(true),
            ..PreferencesChanged::default()
        }),
    ))
    .expect("a frame");
    assert!(encoded.starts_with("{\"schema_version\":1,"), "{encoded}");
    assert!(!encoded.contains("provider"), "{encoded}");
}

#[test]
fn a_session_that_starts_on_a_provider_keeps_a_schema_older_readers_open() {
    let Event::SessionStarted(mut started) = session_started() else {
        unreachable!("the fixture starts a session");
    };
    started.preferences.provider = Some(Box::new(trogonai_harness_types::ProviderId::Codex));
    let encoded = encode_frame(&frame(1, STARTED_AT, Event::SessionStarted(started))).expect("a frame");
    // A preferences object was already allowed a provider key.
    assert!(encoded.starts_with("{\"schema_version\":1,"), "{encoded}");
    let reduced = reduce_jsonl(&encoded, None).expect("a session that started on a provider");
    assert_eq!(
        reduced.state.preferences.provider.as_deref(),
        Some(&trogonai_harness_types::ProviderId::Codex)
    );
}

#[test]
fn a_provider_with_no_durable_identity_is_not_written() {
    let unbound = trogonai_harness_types::ProviderId::parse("local").expect("an id");
    assert_eq!(
        encode_frame(&frame(
            2,
            STARTED_AT,
            Event::PreferencesChanged(PreferencesChanged {
                provider: Some(Box::new(unbound)),
                ..PreferencesChanged::default()
            }),
        )),
        Err(EventLogError::InvalidFrame)
    );
}

#[test]
fn preferences_change_only_in_what_the_event_names() {
    let source = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(
            2,
            STARTED_AT + 1,
            Event::PreferencesChanged(PreferencesChanged {
                provider: None,
                service_tier: None,
                model: Some(ModelId::new("anthropic/claude-sonnet-4").expect("a model")),
                effort: None,
                fast_mode: None,
            }),
        ),
        frame(
            3,
            STARTED_AT + 2,
            Event::PreferencesChanged(PreferencesChanged {
                provider: None,
                service_tier: None,
                model: None,
                effort: None,
                fast_mode: Some(true),
            }),
        ),
    ]);
    let reduced = reduce_jsonl(&source, None).expect("a session that changed its mind");
    assert_eq!(reduced.state.preferences.model.as_str(), "anthropic/claude-sonnet-4");
    assert!(reduced.state.preferences.fast_mode);

    assert_eq!(
        encode_frame(&frame(
            2,
            STARTED_AT,
            Event::PreferencesChanged(PreferencesChanged::default())
        )),
        Err(EventLogError::InvalidFrame),
        "an event that changes nothing is not a change"
    );
}

#[test]
fn a_reduction_carries_on_from_a_session_already_read() {
    let prefix = log(&[frame(1, STARTED_AT, session_started())]);
    let head = reduce_jsonl(&prefix, None).expect("a started session");
    let boundary = head.through.expect("a first frame");

    let suffix = log(&[frame(
        2,
        STARTED_AT + 4,
        Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("en").expect("a language"),
            total_input_tokens: 7,
            total_output_tokens: 8,
            work_id: None,
            turn: turn("second"),
        }),
    )]);
    let reduced = reduce_jsonl_from(
        &suffix,
        Some(head.state.clone()),
        ReductionStart {
            generation: Some(boundary.log_generation),
            next_seq: at(2),
        },
    )
    .expect("a session the rest of the log carried on");
    assert_eq!(reduced.state.history.len(), 1);
    assert_eq!(reduced.state.updated_at.as_millis(), STARTED_AT + 4);
    assert_eq!(reduced.bytes_consumed, suffix.len() as u64);

    assert_eq!(
        reduce_jsonl_from(
            &suffix,
            None,
            ReductionStart {
                generation: Some(boundary.log_generation),
                next_seq: at(2),
            },
        ),
        Err(EventLogError::InvalidReductionStart),
        "there is nothing for a suffix to carry on from"
    );
}

#[test]
fn one_frame_applies_to_a_session_the_caller_already_holds() {
    let mut state = started_state();
    let envelope = frame(
        2,
        STARTED_AT + 3,
        Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("en").expect("a language"),
            total_input_tokens: 3,
            total_output_tokens: 4,
            work_id: None,
            turn: turn("second"),
        }),
    );
    let line = encode_frame(&envelope).expect("a frame");
    let start = ReductionStart {
        generation: Some(envelope.log_generation),
        next_seq: at(2),
    };
    let boundary = apply_event_frame(&mut state, &line, start, envelope.event_id).expect("a frame this session takes");
    assert_eq!(boundary.seq, at(2));
    assert_eq!(boundary.byte_offset, line.len() as u64);
    assert_eq!(state.history.len(), 1);
    assert_eq!(state.updated_at.as_millis(), STARTED_AT + 3);
}

#[test]
fn one_frame_is_refused_unless_it_is_the_frame_that_was_expected() {
    let envelope = frame(2, STARTED_AT + 3, Event::RecoveryCheckpointCleared);
    let line = encode_frame(&envelope).expect("a frame");
    let start = ReductionStart {
        generation: Some(envelope.log_generation),
        next_seq: at(2),
    };

    let mut state = started_state();
    assert_eq!(
        apply_event_frame(&mut state, &line, start, named(0x77)),
        Err(EventLogError::InvalidFrame)
    );
    assert_eq!(
        apply_event_frame(
            &mut state,
            &line,
            ReductionStart {
                generation: Some(envelope.log_generation),
                next_seq: at(3),
            },
            envelope.event_id,
        ),
        Err(EventLogError::NonContiguousSequence)
    );
    assert_eq!(
        apply_event_frame(
            &mut state,
            &line,
            ReductionStart {
                generation: Some(named(0xBB)),
                next_seq: at(2),
            },
            envelope.event_id,
        ),
        Err(EventLogError::GenerationChanged)
    );
    assert_eq!(
        apply_event_frame(&mut state, &line, ReductionStart::default(), envelope.event_id),
        Err(EventLogError::InvalidReductionStart)
    );
    assert_eq!(state, started_state(), "a refused frame changes nothing");
}

#[test]
fn one_frame_never_starts_a_session_or_replaces_its_state() {
    let mut state = started_state();
    let refused = [
        session_started(),
        Event::StateReplacementStarted(StateReplacementStarted {
            replacement_id: named(1),
            reason: ReplacementReason::Compaction,
            encoded_bytes: 4,
            digest: ContentHash::of(b"1234"),
            chunk_count: 1,
        }),
        Event::StateReplacementCommitted(StateReplacementCommitted {
            replacement_id: named(1),
            encoded_bytes: 4,
            digest: ContentHash::of(b"1234"),
            chunk_count: 1,
        }),
        Event::StateReplacementChunk(StateReplacementChunk {
            replacement_id: named(1),
            chunk_index: 0,
            bytes: b"1234".to_vec(),
        }),
    ];
    for event in refused {
        let envelope = frame(2, STARTED_AT + 1, event);
        let line = encode_frame(&envelope).expect("a frame");
        assert_eq!(
            apply_event_frame(
                &mut state,
                &line,
                ReductionStart {
                    generation: Some(envelope.log_generation),
                    next_seq: at(2),
                },
                envelope.event_id,
            ),
            Err(EventLogError::InvalidFrame)
        );
    }
    assert_eq!(state, started_state());
}

#[test]
fn a_replacement_frame_on_its_own_is_not_a_replacement() {
    for event in [
        Event::StateReplacementChunk(StateReplacementChunk {
            replacement_id: named(1),
            chunk_index: 0,
            bytes: b"1234".to_vec(),
        }),
        Event::StateReplacementCommitted(StateReplacementCommitted {
            replacement_id: named(1),
            encoded_bytes: 4,
            digest: ContentHash::of(b"1234"),
            chunk_count: 1,
        }),
    ] {
        let source = log(&[frame(1, STARTED_AT, session_started()), frame(2, STARTED_AT + 1, event)]);
        assert_eq!(reduce_jsonl(&source, None), Err(EventLogError::InvalidReplacement));
    }
}

fn replacement_log(reason: ReplacementReason, state: &DurableSessionState) -> (String, String) {
    let prefix = log(&[frame(1, STARTED_AT, session_started())]);
    let mut replacement = String::new();
    let mut ids = Counter(0x10);
    write_state_replacement(
        &mut replacement,
        state,
        ReplacementWriteOptions {
            log_generation: named(0xAA),
            first_seq: at(2),
            replacement_id: named(0x99),
            event_ids: &mut ids,
            timestamp: state.updated_at,
            reason,
        },
    )
    .expect("a replacement this wrote");
    (prefix, replacement)
}

#[test]
fn a_whole_state_written_back_into_the_log_replaces_the_session() {
    let mut replaced = started_state();
    replaced.history = DurableHistory::new(vec![turn("folded"), turn("away")]);
    replaced.total_input_tokens = 900;
    replaced.updated_at = UnixMillis::new(STARTED_AT + 40);

    let (prefix, replacement) = replacement_log(ReplacementReason::Compaction, &replaced);
    let reduced = reduce_jsonl(&format!("{prefix}{replacement}"), None).expect("a replaced session");
    assert_eq!(reduced.state, replaced);
    assert_eq!(reduced.truncate_from, None);
    let through = reduced.through.expect("a frame that closed the replacement");
    assert_eq!(through.seq, at(4));
    assert_eq!(through.event_id, named(0x13));
}

#[test]
fn a_replacement_that_never_finished_says_where_to_cut_the_log_back_to() {
    let mut replaced = started_state();
    replaced.updated_at = UnixMillis::new(STARTED_AT + 40);
    let (prefix, replacement) = replacement_log(ReplacementReason::Compaction, &replaced);
    let opened = replacement.find('\n').expect("a frame that opens the replacement");

    let cut = format!("{prefix}{}", &replacement[..=opened]);
    let reduced = reduce_jsonl(&cut, None).expect("a session the replacement never replaced");
    assert_eq!(reduced.state, started_state());
    assert_eq!(reduced.truncate_from, Some(prefix.len() as u64));
    assert_eq!(reduced.through.expect("the frame before it").seq, at(1));

    let half = format!("{prefix}{replacement}");
    let half = &half[..half.len() - 1];
    let reduced = reduce_jsonl(half, None).expect("a session whose commit never landed");
    assert_eq!(reduced.state, started_state());
    assert_eq!(reduced.truncate_from, Some(prefix.len() as u64));
}

#[test]
fn a_replacement_may_not_change_which_session_it_replaces() {
    let mut elsewhere = started_state();
    elsewhere.updated_at = UnixMillis::new(STARTED_AT + 40);
    elsewhere.workspace_root = root("/somewhere/else");
    let (prefix, replacement) = replacement_log(ReplacementReason::Compaction, &elsewhere);
    assert_eq!(
        reduce_jsonl(&format!("{prefix}{replacement}"), None),
        Err(EventLogError::ImmutableSessionIdentity)
    );

    let mut stale = started_state();
    stale.updated_at = UnixMillis::new(STARTED_AT + 40);
    let (prefix, replacement) = replacement_log(ReplacementReason::Compaction, &stale);
    let moved = replacement.replace(
        &format!("\"timestamp_ms\":{}", STARTED_AT + 40),
        &format!("\"timestamp_ms\":{}", STARTED_AT + 41),
    );
    assert_eq!(
        reduce_jsonl(&format!("{prefix}{moved}"), None),
        Err(EventLogError::ImmutableSessionIdentity),
        "the state says when it was last touched and the commit has to agree"
    );
}

#[test]
fn shortening_the_log_alone_may_not_move_the_session_forward() {
    let unchanged = started_state();
    let (prefix, replacement) = replacement_log(ReplacementReason::LogCompaction, &unchanged);
    reduce_jsonl(&format!("{prefix}{replacement}"), None).expect("a log that was only shortened");

    let mut later = started_state();
    later.updated_at = UnixMillis::new(STARTED_AT + 40);
    let (prefix, replacement) = replacement_log(ReplacementReason::LogCompaction, &later);
    assert_eq!(
        reduce_jsonl(&format!("{prefix}{replacement}"), None),
        Err(EventLogError::InvalidReplacement)
    );
}

#[test]
fn a_replacement_says_how_many_bytes_and_which_digest_to_expect() {
    let mut replaced = started_state();
    replaced.updated_at = UnixMillis::new(STARTED_AT + 40);
    let mut written = String::new();
    let mut ids = Counter(0x10);
    let summary = write_state_replacement(
        &mut written,
        &replaced,
        ReplacementWriteOptions {
            log_generation: named(0xAA),
            first_seq: at(2),
            replacement_id: named(0x99),
            event_ids: &mut ids,
            timestamp: replaced.updated_at,
            reason: ReplacementReason::Migration,
        },
    )
    .expect("a replacement this wrote");

    let mut encoded = String::new();
    let expected = encode_state(&mut encoded, &replaced).expect("a session this wrote");
    assert_eq!(summary.encoded_bytes as usize, expected.encoded_bytes);
    assert_eq!(summary.digest, expected.digest);
    assert_eq!(summary.chunk_count, 1);
    assert_eq!(summary.last_seq, at(4));
    assert_eq!(summary.last_event_id, named(0x13));

    let frames: Vec<Envelope> = written
        .lines()
        .map(|line| decode_frame(&format!("{line}\n")).expect("a frame this wrote"))
        .collect();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0].kind(), Kind::StateReplacementStarted);
    assert_eq!(frames[1].kind(), Kind::StateReplacementChunk);
    assert_eq!(frames[2].kind(), Kind::StateReplacementCommitted);
    let Event::StateReplacementChunk(chunk) = &frames[1].event else {
        panic!("the middle frame carries the state");
    };
    assert_eq!(chunk.bytes, encoded.as_bytes());
    assert_eq!(chunk.digest(), expected.digest);
    assert!(chunk.bytes.len() <= RAW_STATE_CHUNK_BYTES);
}

#[test]
fn a_chunk_that_disagrees_with_itself_is_refused() {
    let mut replaced = started_state();
    replaced.updated_at = UnixMillis::new(STARTED_AT + 40);
    let (_, replacement) = replacement_log(ReplacementReason::Recovery, &replaced);
    let chunk = replacement.lines().nth(1).expect("a frame that carries the state");

    let lying = chunk.replace("\"raw_bytes\":", "\"raw_bytes\":1,\"unused\":");
    assert_eq!(decode_frame(&format!("{lying}\n")), Err(EventLogError::InvalidFrame));

    let digest = ContentHash::of(b"something else").to_string();
    let start = chunk
        .find("\"chunk_sha256\":\"")
        .expect("a chunk that carries its digest")
        + "\"chunk_sha256\":\"".len();
    let mut wrong = chunk.to_owned();
    wrong.replace_range(start..start + digest.len(), &digest);
    assert_eq!(
        decode_frame(&format!("{wrong}\n")),
        Err(EventLogError::InvalidReplacement)
    );
}

#[test]
fn a_run_of_a_log_is_named_by_what_nobody_can_guess() {
    let entropy = FixedEntropy::repeating([0xab, 0x07]);
    let generation = EventIdentifier::generate(&entropy);

    assert_eq!(generation.to_string(), "ab07ab07ab07ab07ab07ab07ab07ab07");
    assert_eq!(EventIdentifier::parse(&generation.to_string()), Some(generation));
}

#[test]
fn the_frames_of_one_replacement_are_named_in_order() {
    let mut ids = IdentifierSequence::from_seed(7);

    assert_eq!(ids.next(), EventIdentifier::from_bytes(8u128.to_be_bytes()));
    assert_eq!(ids.next(), EventIdentifier::from_bytes(9u128.to_be_bytes()));
}

#[test]
fn two_replacements_do_not_name_their_frames_the_same() {
    let mut first = IdentifierSequence::seeded(&FixedEntropy::repeating([0x01]));
    let mut second = IdentifierSequence::seeded(&FixedEntropy::repeating([0x02]));

    assert_ne!(first.next(), second.next());
}

#[test]
fn a_sequence_that_runs_out_of_room_keeps_handing_out_names() {
    let mut ids = IdentifierSequence::from_seed(u128::MAX);

    assert_eq!(ids.next(), EventIdentifier::from_bytes([0u8; 16]));
    assert_eq!(ids.next(), EventIdentifier::from_bytes(1u128.to_be_bytes()));
}
#[test]
fn an_explicit_ultrafast_off_event_survives_log_reduction() {
    let source = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(
            2,
            STARTED_AT + 1,
            Event::PreferencesChanged(PreferencesChanged {
                provider: None,
                model: None,
                effort: None,
                fast_mode: None,
                service_tier: Some(ServiceTierPreference::Ultrafast),
            }),
        ),
        frame(
            3,
            STARTED_AT + 2,
            Event::PreferencesChanged(PreferencesChanged {
                provider: None,
                model: None,
                effort: None,
                fast_mode: None,
                service_tier: Some(ServiceTierPreference::Off),
            }),
        ),
    ]);
    assert!(source.contains("\"ultrafast_mode\":false"));
    assert_eq!(
        reduce_jsonl(&source, None).unwrap().state.preferences.service_tier,
        ServiceTierPreference::Off
    );
}

fn committing(turn: HistoryTurn) -> Event {
    Event::HistoryTurnCommitted(HistoryTurnCommitted {
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        total_input_tokens: 1,
        total_output_tokens: 1,
        work_id: None,
        turn,
    })
}

#[test]
fn a_turn_that_names_its_definition_is_written_at_a_schema_older_readers_refuse() {
    let definition = trogonai_harness_types::ContentHash::of(b"the shipped definition");
    let mut answered = AssistantHistoryTurn::new(UserTurn::new("hello"), "answered");
    answered.definition = Some(definition);
    let committed = frame(2, STARTED_AT + 1, committing(HistoryTurn::from(answered)));
    let encoded = encode_frame(&committed).expect("a frame");
    // An older reader refuses the turn's unknown `definition` key as
    // corruption; a schema it does not know is a clean refusal instead.
    assert!(encoded.starts_with("{\"schema_version\":6,"), "{encoded}");
    assert!(
        encoded.contains(&format!("\"definition\":\"{definition}\"")),
        "{encoded}"
    );
    assert_eq!(decode_frame(&encoded), Ok(committed));

    let unnamed = frame(2, STARTED_AT + 1, committing(turn("hello")));
    assert!(
        encode_frame(&unnamed)
            .expect("a frame")
            .starts_with("{\"schema_version\":1,"),
        "a turn without a definition keeps the schema every reader knows"
    );
}

#[test]
fn a_session_whose_turn_names_its_definition_asks_its_readers_for_that_record() {
    let mut answered = AssistantHistoryTurn::new(UserTurn::new("hello"), "answered");
    answered.definition = Some(trogonai_harness_types::ContentHash::of(b"the shipped definition"));
    let state = reduce_jsonl(
        &log(&[
            frame(1, STARTED_AT, session_started()),
            frame(2, STARTED_AT + 1, committing(HistoryTurn::from(answered))),
        ]),
        None,
    )
    .expect("a session")
    .state;

    let metadata = crate::conversation_storage::metadata_from_state(&state, None);
    assert_eq!(
        metadata.schema_version,
        crate::session_metadata::TURN_DEFINITION_METADATA_SCHEMA_VERSION
    );
    assert!(
        metadata.tool_memory.is_some(),
        "the newer requirement still carries every older one"
    );
    let encoded = crate::session_metadata::encode_session_metadata(&metadata).expect("valid metadata");
    assert_eq!(crate::session_metadata::decode_session_metadata(&encoded), Ok(metadata));

    let mut unmarked = crate::conversation_storage::metadata_from_state(&state, None);
    unmarked.tool_memory = None;
    assert_eq!(
        crate::session_metadata::encode_session_metadata(&unmarked),
        Err(crate::session_metadata::SessionMetadataError::UnsupportedSchema)
    );
}

#[test]
fn history_window_legacy_appends_preserve_adoption_until_a_summary_commits() {
    let record = crate::adopted_transcript::AdoptedTranscriptRecord::new(
        "transcript-123.txt",
        3,
        ContentHash::of(b"old"),
        at(1),
    )
    .unwrap();
    let mut state = started_state();
    apply_event_to_state(
        &mut state,
        Event::TranscriptAdopted(Box::new(record.clone())),
        STARTED_AT + 1,
    )
    .unwrap();
    apply_event_to_state(&mut state, committing(turn("ordinary")), STARTED_AT + 2).unwrap();
    assert_eq!(state.adopted_transcript.current(), Some(&record));
    let summary = |text| {
        committing(HistoryTurn::CompactedSummary(
            trogonai_harness_types::history::CompactedSummaryHistoryTurn::new(text, 1, 1),
        ))
    };
    assert!(apply_event_to_state(&mut state, summary(" "), STARTED_AT + 3).is_err());
    assert_eq!(state.adopted_transcript.current(), Some(&record));
    apply_event_to_state(&mut state, summary("retained"), STARTED_AT + 4).unwrap();
    assert!(state.adopted_transcript.is_empty());
    assert!(matches!(state.history.context(), [HistoryTurn::CompactedSummary(_)]));
}

#[test]
fn history_window_legacy_replacement_needs_a_new_checkpoint_and_compaction_reason() {
    let record = crate::adopted_transcript::AdoptedTranscriptRecord::new(
        "transcript-123.txt",
        3,
        ContentHash::of(b"old"),
        at(1),
    )
    .unwrap();
    let prefix = log(&[
        frame(1, STARTED_AT, session_started()),
        frame(2, STARTED_AT + 1, committing(turn("ordinary"))),
        frame(3, STARTED_AT + 2, Event::TranscriptAdopted(Box::new(record))),
    ]);
    let mut replaced = reduce_jsonl(&prefix, None).unwrap().state;
    replaced.adopted_transcript = Default::default();
    replaced.updated_at = UnixMillis::new(STARTED_AT + 3);
    let reduce = |state: &DurableSessionState, reason| {
        let mut text = prefix.clone();
        write_state_replacement(
            &mut text,
            state,
            ReplacementWriteOptions {
                log_generation: named(0xAA),
                first_seq: at(4),
                replacement_id: named(0x99),
                event_ids: &mut Counter(0x10),
                timestamp: state.updated_at,
                reason,
            },
        )
        .unwrap();
        reduce_jsonl(&text, None)
    };
    assert_eq!(
        reduce(&replaced, ReplacementReason::Compaction),
        Err(EventLogError::InvalidReplacement)
    );
    replaced
        .history
        .compact(
            trogonai_harness_types::history::CompactedSummaryHistoryTurn::new("summary", 1, 1),
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        reduce(&replaced, ReplacementReason::Recovery),
        Err(EventLogError::InvalidReplacement)
    );
    let committed = reduce(&replaced, ReplacementReason::Compaction).unwrap().state;
    assert!(committed.adopted_transcript.is_empty());
    assert!(
        matches!(committed.history.context(), [HistoryTurn::CompactedSummary(summary)] if summary.summary == "summary")
    );
    assert_eq!(committed.history.turns()[0], turn("ordinary"));
}
