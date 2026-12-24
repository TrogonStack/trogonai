use trogonai_harness_types::ToolCallId;

use super::*;

fn id(turn: u64, call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(turn), ToolCallId::new(call).expect("a call identity"))
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

fn started(state: &mut ToolActivityState, turn: u64, call: &str, entry: u32) {
    assert!(state.insert_record(
        id(turn, call),
        None,
        ToolActivityKind::Read,
        EntryId::new(entry),
        ToolLifecyclePhase::Provisional,
    ));
}

#[test]
fn a_call_that_names_no_turn_cannot_open_a_row() {
    let state = ToolActivityState::new();
    assert_eq!(state.admit_start(&id(0, "call")), StartAdmission::InvalidIdentity);
    assert_eq!(state.admit_start(&id(1, "call")), StartAdmission::Accepted);
}

#[test]
fn a_call_from_a_turn_that_is_already_over_cannot_open_a_row() {
    let mut state = ToolActivityState::new();
    state.commit_cleanup(TurnId::new(1));

    assert_eq!(
        state.admit_start(&id(1, "call")),
        StartAdmission::Finalized(TurnId::new(1))
    );
    assert_eq!(state.admit_start(&id(2, "call")), StartAdmission::Accepted);
}

#[test]
fn a_turn_closed_for_the_batch_still_refuses_late_calls() {
    let mut state = ToolActivityState::new();
    started(&mut state, 4, "call", 1);
    let fallbacks = state.fallback_records(TurnId::new(4));
    state.commit_turn_finished(TurnId::new(4), &fallbacks);

    assert_eq!(
        state.admit_start(&id(4, "later")),
        StartAdmission::Finalized(TurnId::new(4))
    );
    assert!(state.is_fenced(TurnId::new(4)));
    assert!(!state.should_apply_turn_finished(TurnId::new(4)));
    assert!(state.should_apply_turn_finished(TurnId::new(5)));
    assert_eq!(
        state.finalized_turn_watermark(),
        None,
        "the rows are still on screen, so nothing is released yet"
    );
}

#[test]
fn a_turn_that_never_ran_has_no_finish_to_apply() {
    let state = ToolActivityState::new();
    assert!(!state.should_apply_turn_finished(TurnId::new(0)));
    assert!(state.should_apply_turn_finished(TurnId::new(1)));
}

#[test]
fn the_row_is_about_the_most_recent_call_that_is_still_running() {
    let mut state = ToolActivityState::new();
    started(&mut state, 1, "first", 10);
    started(&mut state, 1, "second", 20);
    assert_eq!(
        state.focused_record().map(|record| record.entry),
        Some(EntryId::new(20))
    );

    state.record_mut(&id(1, "second")).expect("the second call").phase = ToolLifecyclePhase::Terminal;
    assert_eq!(
        state.focused_record().map(|record| record.entry),
        Some(EntryId::new(10)),
        "a finished call hands the row back"
    );
    assert_eq!(state.active_count(), 1);
    assert_eq!(state.record_count(), 2);
}

#[test]
fn a_call_takes_the_row_when_it_names_itself_and_not_again_after() {
    let mut state = ToolActivityState::new();
    started(&mut state, 1, "first", 10);
    started(&mut state, 1, "second", 20);

    assert_eq!(
        state.promote(&id(1, "first"), tool("read_file"), ToolActivityKind::Read),
        Some(true)
    );
    assert_eq!(
        state.focused_record().map(|record| record.entry),
        Some(EntryId::new(10))
    );

    state.promote(&id(1, "second"), tool("list_files"), ToolActivityKind::List);
    assert_eq!(
        state.promote(&id(1, "first"), tool("read_file"), ToolActivityKind::Read),
        Some(false),
        "hearing the same thing twice is not news"
    );
    assert_eq!(
        state.focused_record().map(|record| record.entry),
        Some(EntryId::new(20)),
        "so the row stays with the call that took it"
    );
}

#[test]
fn nothing_can_be_said_about_a_call_that_is_not_accounted_for() {
    let mut state = ToolActivityState::new();
    assert_eq!(
        state.promote(&id(1, "missing"), tool("read_file"), ToolActivityKind::Read),
        None
    );
    assert!(!state.rekey(
        &id(1, "missing"),
        id(1, "real"),
        tool("read_file"),
        ToolActivityKind::Read
    ));
    assert_eq!(state.record_count(), 0);
}

#[test]
fn a_call_that_turns_out_to_have_another_identity_keeps_its_row() {
    let mut state = ToolActivityState::new();
    started(&mut state, 1, "provisional", 10);

    assert!(state.rekey(
        &id(1, "provisional"),
        id(1, "authoritative"),
        tool("read_file"),
        ToolActivityKind::Read
    ));

    assert_eq!(state.record(&id(1, "provisional")), None);
    let record = state.record(&id(1, "authoritative")).expect("the call");
    assert_eq!(record.entry, EntryId::new(10));
    assert_eq!(record.tool_name.as_ref(), Some(&tool("read_file")));
    assert_eq!(record.phase, ToolLifecyclePhase::Authoritative);
    assert_eq!(state.record_count(), 1);
}

#[test]
fn one_call_is_only_accounted_for_once() {
    let mut state = ToolActivityState::new();
    started(&mut state, 1, "call", 10);
    assert!(!state.insert_record(
        id(1, "call"),
        None,
        ToolActivityKind::List,
        EntryId::new(99),
        ToolLifecyclePhase::Authoritative,
    ));

    let record = state.record(&id(1, "call")).expect("the call");
    assert_eq!(record.entry, EntryId::new(10));
    assert_eq!(record.phase, ToolLifecyclePhase::Provisional);
}

#[test]
fn a_finishing_turn_ends_every_call_it_never_heard_back_about() {
    let mut state = ToolActivityState::new();
    started(&mut state, 1, "provisional", 10);
    started(&mut state, 1, "named", 20);
    started(&mut state, 2, "next-turn", 30);
    state.promote(&id(1, "named"), tool("read_file"), ToolActivityKind::Read);

    let fallbacks = state.fallback_records(TurnId::new(1));
    assert_eq!(
        fallbacks,
        vec![
            FallbackRecord {
                id: id(1, "provisional"),
                entry: EntryId::new(10),
                was_provisional: true,
            },
            FallbackRecord {
                id: id(1, "named"),
                entry: EntryId::new(20),
                was_provisional: false,
            },
        ]
    );

    state.commit_turn_finished(TurnId::new(1), &fallbacks);
    assert_eq!(state.active_count(), 1, "the next turn's call is untouched");
    assert_eq!(
        state.focused_record().map(|record| record.entry),
        Some(EntryId::new(30))
    );
    assert!(state.fallback_records(TurnId::new(1)).is_empty());
}

#[test]
fn a_paused_turn_gives_up_its_rows_without_closing_the_turn() {
    let mut state = ToolActivityState::new();
    started(&mut state, 1, "first", 10);
    started(&mut state, 1, "second", 20);
    started(&mut state, 2, "other", 30);

    assert_eq!(
        state.paused_turn_entries(TurnId::new(1)),
        vec![EntryId::new(10), EntryId::new(20)]
    );
    state.release_paused_turn(TurnId::new(1));

    assert_eq!(state.record_count(), 1);
    assert!(
        !state.is_fenced(TurnId::new(1)),
        "a resumed turn must still be able to open a row"
    );
    assert_eq!(state.admit_start(&id(1, "resumed")), StartAdmission::Accepted);
}

#[test]
fn a_cleanup_releases_every_turn_up_to_its_watermark() {
    let mut state = ToolActivityState::new();
    started(&mut state, 1, "first", 10);
    started(&mut state, 2, "second", 20);
    started(&mut state, 3, "third", 30);

    assert_eq!(
        state.cleanup_entries(TurnId::new(2)),
        vec![EntryId::new(10), EntryId::new(20)]
    );
    state.commit_cleanup(TurnId::new(2));

    assert_eq!(state.record_count(), 1);
    assert_eq!(state.finalized_turn_watermark(), Some(TurnId::new(2)));
    assert!(state.is_fenced(TurnId::new(2)));
    assert!(!state.is_fenced(TurnId::new(3)));
}

#[test]
fn a_watermark_never_goes_backwards() {
    let mut state = ToolActivityState::new();
    state.commit_cleanup(TurnId::new(5));
    state.commit_cleanup(TurnId::new(2));
    assert_eq!(state.finalized_turn_watermark(), Some(TurnId::new(5)));
    assert!(state.is_fenced(TurnId::new(5)));

    started(&mut state, 6, "call", 10);
    let fallbacks = state.fallback_records(TurnId::new(6));
    state.commit_turn_finished(TurnId::new(6), &fallbacks);
    state.commit_turn_finished(TurnId::new(4), &[]);
    assert!(!state.should_apply_turn_finished(TurnId::new(6)));
}

#[test]
fn a_cleanup_reopens_the_turns_a_batch_had_closed() {
    let mut state = ToolActivityState::new();
    started(&mut state, 3, "call", 10);
    let fallbacks = state.fallback_records(TurnId::new(3));
    state.commit_turn_finished(TurnId::new(3), &fallbacks);
    assert!(state.is_fenced(TurnId::new(3)));

    state.commit_cleanup(TurnId::new(1));
    assert!(
        !state.is_fenced(TurnId::new(3)),
        "only what the cleanup released stays closed"
    );
    assert_eq!(state.finalized_turn_watermark(), Some(TurnId::new(1)));
}

#[test]
fn a_row_that_moves_to_another_entry_is_two_rows_to_redraw() {
    let snapshot = LifecycleSnapshot {
        finalized_turn_watermark: Some(TurnId::new(1)),
        active_tool_count: 1,
        focused_entry: Some(EntryId::new(4)),
        focused_activity_kind: Some(ToolActivityKind::Read),
        activity: ActivityProjection::None,
    };
    let unchanged = LifecycleTransition {
        previous_focused_entry: Some(EntryId::new(4)),
        snapshot: snapshot.clone(),
        applied_activity_kind: Some(ToolActivityKind::Read),
        terminal_record: None,
    };
    assert!(!unchanged.focus_changed());

    let mut changed = unchanged;
    changed.snapshot.focused_entry = Some(EntryId::new(7));
    assert!(changed.focus_changed());
}

#[test]
fn a_cancelled_turn_waits_for_its_last_settling_call_before_noticing() {
    let mut state = ToolActivityState::new();
    state.mark_turn_cancellation_presented(TurnId::new(1));
    state.mark_turn_interrupted(TurnId::new(1));
    started(&mut state, 1, "first", 10);
    started(&mut state, 1, "second", 20);

    assert!(
        !state.needs_turn_cancellation_notice_after_terminal(&id(1, "first")),
        "another call is still pending"
    );

    state
        .record_mut(&id(1, "first"))
        .expect("the first call")
        .cancellation_presentation = CancellationPresentation::Replaced;
    assert!(
        !state.needs_turn_cancellation_notice_after_terminal(&id(1, "first")),
        "the first call settled, but the second is still pending"
    );

    state
        .record_mut(&id(1, "second"))
        .expect("the second call")
        .cancellation_presentation = CancellationPresentation::ToolStatus;
    assert!(state.needs_turn_cancellation_notice_after_terminal(&id(1, "second")));

    state.mark_turn_cancellation_notice_presented(TurnId::new(1));
    assert!(!state.needs_turn_cancellation_notice_after_terminal(&id(1, "second")));
}

#[test]
fn a_cancelled_turn_notices_after_finish_when_no_call_is_still_pending() {
    let mut state = ToolActivityState::new();
    state.mark_turn_cancellation_presented(TurnId::new(1));
    started(&mut state, 1, "call", 10);
    state
        .record_mut(&id(1, "call"))
        .expect("the call")
        .cancellation_presentation = CancellationPresentation::Replaced;

    assert!(state.needs_turn_cancellation_notice_after_turn_finished(TurnId::new(1)));
    state.mark_turn_cancellation_notice_presented(TurnId::new(1));
    assert!(!state.needs_turn_cancellation_notice_after_turn_finished(TurnId::new(1)));
}

#[test]
fn a_call_started_during_cancellation_tracking_is_marked_pending() {
    let mut state = ToolActivityState::new();
    state.mark_turn_cancellation_presented(TurnId::new(1));
    started(&mut state, 1, "call", 10);

    assert_eq!(
        state
            .record(&id(1, "call"))
            .expect("the call")
            .cancellation_presentation,
        CancellationPresentation::Pending
    );
}

#[test]
fn a_line_about_the_turn_reads_as_work_under_way_unless_told_otherwise() {
    assert_eq!(
        ActivityProjection::thinking("• Thinking"),
        ActivityProjection::TurnThinking {
            label: "• Thinking".to_owned(),
            tone: Tone::Thinking,
        }
    );
    assert_eq!(ActivityProjection::default(), ActivityProjection::None);
}
