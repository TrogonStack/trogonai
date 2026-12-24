use trogonai_harness_types::{ActivityCounts, TokenCount, TurnPhase, TurnTiming};

use crate::compaction_activity::{
    CompactionError, Origin, Outcome as CompactionOutcome, Publication, Stage, State, failure,
};

use super::*;

fn thinking(started_ms: Option<i64>, tokens: TurnTokens) -> StreamState {
    StreamState {
        active: true,
        token_progress: tokens,
        timing: TurnTiming {
            started: started_ms.map(UnixMillis::new),
            waiting_since: None,
        },
        ..StreamState::default()
    }
}

fn tokens(input: u64, output: u64) -> TurnTokens {
    TurnTokens {
        input: TokenCount::Estimated(input),
        output: TokenCount::Estimated(output),
    }
}

fn counted(counts: &[(ToolActivityKind, u32)]) -> ActivityCounts {
    let mut activity = ActivityCounts::default();
    for (kind, count) in counts {
        for _ in 0..*count {
            activity.record(*kind);
        }
    }
    activity
}

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

#[test]
fn a_turn_that_has_done_nothing_yet_says_only_that_it_is_thinking() {
    let state = thinking(None, TurnTokens::default());
    assert_eq!(turn_label(&state, at(0)).as_deref(), Some("• Thinking"));
}

#[test]
fn a_turn_that_has_spent_something_says_what_it_spent() {
    let input_only = thinking(None, tokens(10, 0));
    assert_eq!(turn_label(&input_only, at(0)).as_deref(), Some("• Thinking (↑10 ↓0)"));

    let both = thinking(None, tokens(10, 20));
    assert_eq!(turn_label(&both, at(0)).as_deref(), Some("• Thinking (↑10 ↓20)"));
}

#[test]
fn the_elapsed_counter_drops_the_units_it_does_not_need() {
    let state = thinking(Some(1_000), TurnTokens::default());
    let cases = [
        (6_500, "• Thinking (5s)"),
        (1_000 + 1_080 * 1_000, "• Thinking (18m0s)"),
        (1_000 + 3_663 * 1_000, "• Thinking (1h1m3s)"),
    ];

    for (now, expected) in cases {
        assert_eq!(turn_label(&state, at(now)).as_deref(), Some(expected));
    }
}

#[test]
fn the_clock_comes_before_what_the_turn_has_spent() {
    let state = thinking(Some(1_000), tokens(10, 20));
    assert_eq!(
        turn_label(&state, at(13_000)).as_deref(),
        Some("• Thinking (12s) (↑10 ↓20)")
    );
}

#[test]
fn the_marker_relights_exactly_as_the_seconds_digit_advances() {
    let state = thinking(Some(1_000), TurnTokens::default());
    let cases = [
        (1_000, true),
        (1_499, true),
        (1_500, false),
        (1_999, false),
        (2_000, true),
    ];

    for (now, lit) in cases {
        assert_eq!(
            activity_blink_visible(&state, at(now)),
            Some(lit),
            "the marker at {now}ms"
        );
    }
    assert_eq!(turn_label(&state, at(2_000)).as_deref(), Some("• Thinking (1s)"));
}

#[test]
fn a_turn_nobody_is_timing_has_no_marker_to_light() {
    assert_eq!(
        activity_blink_visible(&thinking(None, TurnTokens::default()), at(5_000)),
        None
    );
    assert_eq!(
        activity_blink_visible(&thinking(Some(6_000), TurnTokens::default()), at(5_000)),
        None,
        "a clock that has not started cannot be read"
    );
}

#[test]
fn a_clock_that_has_not_reached_its_own_start_shows_nothing() {
    let state = thinking(Some(2_000), TurnTokens::default());
    assert_eq!(turn_label(&state, at(1_000)).as_deref(), Some("• Thinking"));
}

#[test]
fn time_spent_waiting_on_a_person_is_not_time_spent_thinking() {
    let mut state = thinking(Some(1_000), TurnTokens::default());

    sync_waiting_clock(&mut state, true, at(5_000));
    assert_eq!(state.timing.waiting_since, Some(at(5_000)));
    assert_eq!(
        turn_label(&state, at(900_000)).as_deref(),
        Some("• Thinking (4s)"),
        "the clock froze where the wait began"
    );
    assert_eq!(activity_blink_visible(&state, at(900_000)), Some(true));

    sync_waiting_clock(&mut state, false, at(900_000));
    assert_eq!(state.timing.waiting_since, None);
    assert_eq!(
        turn_label(&state, at(900_000)).as_deref(),
        Some("• Thinking (4s)"),
        "and it picks up from where it froze"
    );
    assert_eq!(turn_label(&state, at(903_000)).as_deref(), Some("• Thinking (7s)"));
}

#[test]
fn every_wait_in_one_turn_comes_off_the_clock() {
    let mut state = thinking(Some(1_000), TurnTokens::default());
    sync_waiting_clock(&mut state, true, at(2_000));
    sync_waiting_clock(&mut state, false, at(10_000));
    sync_waiting_clock(&mut state, true, at(11_000));
    sync_waiting_clock(&mut state, false, at(20_000));

    assert_eq!(turn_label(&state, at(20_000)).as_deref(), Some("• Thinking (2s)"));
}

#[test]
fn a_turn_with_no_clock_has_nothing_for_a_wait_to_come_off() {
    let mut state = thinking(None, TurnTokens::default());
    sync_waiting_clock(&mut state, true, at(1_000));
    sync_waiting_clock(&mut state, false, at(9_000));

    assert_eq!(state.timing.started, None);
    assert_eq!(state.timing.waiting_since, None);
}

#[test]
fn nothing_waits_on_a_person_before_the_turn_starts() {
    let mut state = StreamState::default();
    sync_waiting_clock(&mut state, true, at(5_000));
    assert_eq!(state.timing.waiting_since, None);
}

#[test]
fn a_printing_response_keeps_only_the_counter_and_the_marker_column() {
    let printing = StreamState {
        active: true,
        token_progress: TurnTokens {
            input: TokenCount::Estimated(1_500),
            output: TokenCount::Exact(20),
        },
        ..StreamState::default()
    };
    assert_eq!(completed_turn_label(&printing), "  (↑1.5k ↓20)");
    assert_eq!(
        completed_turn_label(&StreamState {
            active: true,
            ..StreamState::default()
        }),
        "  ",
        "the column is held before the first usage report"
    );
}

#[test]
fn the_phase_names_the_work_without_disturbing_the_clock_or_the_counter() {
    let waiting = StreamState {
        phase: TurnPhase::WaitingForSubagent,
        ..thinking(Some(1_000), tokens(32, 253))
    };
    assert_eq!(
        turn_label(&waiting, at(31_000)).as_deref(),
        Some("• Running (30s) (↑32 ↓253)")
    );

    let resumed = StreamState {
        phase: TurnPhase::Generating,
        ..waiting
    };
    assert_eq!(
        turn_label(&resumed, at(32_000)).as_deref(),
        Some("• Generating (31s) (↑32 ↓253)")
    );
}

#[test]
fn a_turn_that_has_started_a_tool_is_not_thinking() {
    let reading = StreamState {
        last_activity_kind: Some(ToolActivityKind::Write),
        ..thinking(None, TurnTokens::default())
    };
    assert_eq!(turn_label(&reading, at(0)), None);
}

#[test]
fn mcp_progress_counts_calls_without_claiming_shell_commands() {
    for (count, expected) in [(1, "calling | 1 MCP call made"), (2, "calling | 2 MCP calls made")] {
        let busy = StreamState {
            last_activity_kind: Some(ToolActivityKind::Mcp),
            activity: counted(&[(ToolActivityKind::Mcp, count)]),
            ..thinking(None, TurnTokens::default())
        };
        assert_eq!(progress_label(&busy).as_deref(), Some(expected));
    }
}

#[test]
fn the_summary_reads_every_tally_in_order() {
    let busy = StreamState {
        last_activity_kind: Some(ToolActivityKind::List),
        activity: counted(&[
            (ToolActivityKind::Read, 2),
            (ToolActivityKind::List, 3),
            (ToolActivityKind::Write, 4),
            (ToolActivityKind::Edit, 5),
            (ToolActivityKind::Command, 6),
            (ToolActivityKind::Subagent, 7),
            (ToolActivityKind::Open, 8),
        ]),
        ..thinking(None, TurnTokens::default())
    };

    assert_eq!(
        progress_label(&busy).as_deref(),
        Some(
            "listing | 2 files read, 3 directories listed, 4 files wrote, 5 files edited, \
                 6 commands started, 7 subagents created, 8 files opened"
        )
    );
}

#[test]
fn one_of_something_is_said_in_the_singular() {
    let running = StreamState {
        last_activity_kind: Some(ToolActivityKind::Command),
        activity: counted(&[(ToolActivityKind::Command, 1)]),
        ..thinking(None, TurnTokens::default())
    };
    assert_eq!(progress_label(&running).as_deref(), Some("running | 1 command started"));
}

#[test]
fn work_that_counts_nothing_is_named_and_left_at_that() {
    let asking = StreamState {
        last_activity_kind: Some(ToolActivityKind::Ask),
        ..thinking(None, TurnTokens::default())
    };
    assert_eq!(progress_label(&asking).as_deref(), Some("asking"));
}

#[test]
fn what_the_turn_spent_comes_after_the_summary() {
    let busy = StreamState {
        last_activity_kind: Some(ToolActivityKind::List),
        activity: counted(&[(ToolActivityKind::Read, 2), (ToolActivityKind::List, 3)]),
        ..thinking(None, tokens(10, 20))
    };
    assert_eq!(
        progress_label(&busy).as_deref(),
        Some("listing | 2 files read, 3 directories listed (↑10 ↓20)")
    );
}

#[test]
fn nothing_says_what_a_turn_that_is_not_running_is_doing() {
    assert_eq!(progress_label(&StreamState::default()), None);
}

#[test]
fn a_count_is_abbreviated_without_saying_how_it_was_arrived_at() {
    let cases = [
        (0, "0"),
        (999, "999"),
        (1_000, "1k"),
        (1_250, "1.2k"),
        (5_100, "5.1k"),
        (10_000, "10k"),
        (50_000, "50k"),
        (999_999, "999k"),
    ];

    for (count, expected) in cases {
        assert_eq!(format_token_count_compact(count), expected);
    }

    assert_eq!(
        token_progress(TurnTokens {
            input: TokenCount::Exact(50_000),
            output: TokenCount::Estimated(1_250),
        })
        .as_deref(),
        Some("(↑50k ↓1.2k)"),
        "whether a count was vouched for is not the row's business"
    );
    assert_eq!(token_progress(TurnTokens::default()), None);
}

#[test]
fn compaction_feedback_distinguishes_authentication_and_capacity_from_other_setup_failures() {
    assert_eq!(
        compaction_feedback_label(failure(
            CompactionError::CompactionAuthenticationRejected,
            Stage::Preparation,
            false,
        )),
        "Compaction was not started. Check authentication and try /compact again."
    );
    assert_eq!(
        compaction_feedback_label(failure(
            CompactionError::ContextCapacityExceeded,
            Stage::Preparation,
            false,
        )),
        "Context is too large to compact. Choose a model with a larger context window."
    );
    assert_eq!(
        compaction_feedback_label(failure(CompactionError::OutOfMemory, Stage::Preparation, false)),
        "Compaction was not started. Try /compact again."
    );
}

#[test]
fn compaction_projection_preserves_turn_accounting_and_selects_the_origin_clock() {
    let mut state = State::default();
    let stream = StreamState {
        active: true,
        phase: TurnPhase::Running,
        last_activity_kind: Some(ToolActivityKind::Read),
        timing: TurnTiming {
            started: Some(at(1_000)),
            waiting_since: None,
        },
        token_progress: tokens(100, 20),
        ..StreamState::default()
    };

    for origin in [Origin::Manual, Origin::Automatic, Origin::ProviderOverflow] {
        let id = state.begin(origin, Some(1), at(3_500));
        state.running(id, Stage::Summary);
        let projection = compaction_projection(&state.snapshot, &stream, at(4_000));
        let ActivityProjection::TurnThinking { label, .. } = projection else {
            panic!("expected turn thinking for {origin:?}");
        };
        let expected = if origin == Origin::Manual {
            "• Compacting (0s)"
        } else {
            "• Compacting (3s)"
        };
        assert_eq!(label, expected);
        let operation = state.snapshot.operation.as_ref().expect("an operation");
        assert_eq!(
            activity_blink_visible(&compaction_clock(stream.clone(), operation), at(4_000)),
            Some(origin != Origin::Manual)
        );
        state.stopping(id);
        let stopping = compaction_projection(&state.snapshot, &stream, at(4_000));
        let ActivityProjection::TurnThinking { label, .. } = stopping else {
            panic!("expected stopping label");
        };
        assert!(label.starts_with("• Stopping compaction"));
        state.settle(
            id,
            crate::compaction_activity::Feedback {
                outcome: CompactionOutcome::Succeeded,
                publication: Publication::Committed,
                ..Default::default()
            },
            at(4_000),
        );
        assert_eq!(
            compaction_projection(&state.snapshot, &stream, at(4_000)),
            ActivityProjection::None
        );
    }

    assert_eq!(stream.token_progress.input.value(), 100);
    assert_eq!(
        turn_label(
            &StreamState {
                phase: stream.phase,
                timing: stream.timing,
                token_progress: stream.token_progress,
                ..StreamState::default()
            },
            at(4_000),
        )
        .as_deref(),
        Some("• Running (3s) (↑100 ↓20)")
    );
}

#[test]
fn compaction_terminal_feedback_is_static_scoped_and_publication_honest() {
    let mut state = State::default();
    let id = state.begin(Origin::Manual, None, at(1_000));
    assert_eq!(
        compaction_projection(&state.snapshot, &StreamState::default(), at(1_000)),
        ActivityProjection::turn_thinking("• Preparing compaction (0s)", Tone::Thinking)
    );
    state.settle(
        id,
        crate::compaction_activity::Feedback {
            outcome: CompactionOutcome::Failed,
            stage: Stage::Publication,
            publication: Publication::Uncertain,
            err: Some(CompactionError::SessionPersistenceUncertain),
        },
        at(1_500),
    );
    let failed = compaction_projection(&state.snapshot, &StreamState::default(), at(9_000));
    let ActivityProjection::TurnThinking { label, tone } = failed else {
        panic!("expected failed feedback");
    };
    assert_eq!(tone, Tone::Danger);
    assert_eq!(
        label,
        "Compaction could not confirm saved context. Reopen the session before retrying."
    );
    assert!(state.dismiss(id, state.snapshot.revision));
    assert_eq!(
        compaction_projection(&state.snapshot, &StreamState::default(), at(9_000)),
        ActivityProjection::None
    );
    let next = state.begin(Origin::Manual, None, at(10_000));
    state.settle(
        next,
        crate::compaction_activity::Feedback {
            outcome: CompactionOutcome::NoOp,
            ..Default::default()
        },
        at(10_000),
    );
    let no_op = compaction_projection(&state.snapshot, &StreamState::default(), at(11_499));
    let ActivityProjection::TurnThinking { tone, .. } = no_op else {
        panic!("expected no-op feedback");
    };
    assert_eq!(tone, Tone::Neutral);
    assert_eq!(
        compaction_projection(&state.snapshot, &StreamState::default(), at(11_500)),
        ActivityProjection::None
    );
}
