//! Tests for the program status line.

use super::*;
use trogonai_harness_host::terminal_output::{CapturingTerminalOutput, NoTerminalOutput};
use trogonai_harness_output::compaction_activity::{Feedback, State};
use trogonai_harness_types::UnixMillis;

/// The exact report for `state`, with the fields after `app` encoded as
/// the protocol does.
fn report_with(state: &str, title: Option<&str>, message: Option<&str>) -> String {
    let mut report = format!("\x1b]7501;state={state}:id=trogonai:app=trogonai");
    for (key, text) in [("title", title), ("msg", message)] {
        if let Some(text) = text {
            push_encoded(&mut report, key, text);
        }
    }
    report.push_str("\x1b\\");
    report
}

fn report(state: &str) -> String {
    report_with(state, None, None)
}

fn titled(state: &str, title: &str) -> String {
    report_with(state, Some(title), None)
}

#[test]
fn reports_idle_working_decisions_and_each_turn_outcome() {
    let mut reporter = Reporter::default();
    assert_eq!(reporter.update(Activity::Settled), Some(report("idle")));
    reporter.note_turn_started();
    assert_eq!(reporter.update(Activity::Working), Some(report("working")));
    assert_eq!(reporter.update(Activity::Working), None);
    assert_eq!(
        reporter.update(Activity::Permission(Message::new(b"Run tests?"))),
        Some("\x1b]7501;state=blocked:kind=permission:id=trogonai:app=trogonai:msg=UnVuIHRlc3RzPw==\x1b\\".to_owned())
    );
    assert_eq!(
        reporter.update(Activity::Question(Message::new(b"Continue?"))),
        Some("\x1b]7501;state=blocked:kind=question:id=trogonai:app=trogonai:msg=Q29udGludWU/\x1b\\".to_owned())
    );
    for (outcome, state) in [
        (TurnPresentationOutcome::Completed, "done"),
        (TurnPresentationOutcome::Failed, "error"),
        (TurnPresentationOutcome::Interrupted, "idle"),
        (TurnPresentationOutcome::Paused, "idle"),
    ] {
        reporter.note_turn_started();
        reporter.update(Activity::Working);
        reporter.note_turn_finished(outcome);
        assert_eq!(reporter.update(Activity::Settled), Some(report(state)));
        assert_eq!(reporter.update(Activity::Settled), None);
    }
}

#[test]
fn unrelated_work_cannot_replay_an_outcome_and_identical_new_results_are_observable() {
    let mut reporter = Reporter::default();
    reporter.note_failure();
    assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
    reporter.note_failure();
    assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
    assert_eq!(reporter.update(Activity::Settled), None);
    assert_eq!(reporter.update(Activity::Working), Some(report("working")));
    assert_eq!(reporter.update(Activity::Settled), Some(report("idle")));
    reporter.note_turn_started();
    reporter.note_turn_finished(TurnPresentationOutcome::Completed);
    reporter.update(Activity::Working);
    assert_eq!(reporter.update(Activity::Settled), Some(report("done")));
}

#[test]
fn each_manual_compaction_result_is_noted_once_and_automatic_compaction_belongs_to_its_turn() {
    let mut state = State::default();
    let mut reporter = Reporter::default();
    for (outcome, expected) in [
        (Outcome::Succeeded, "done"),
        (Outcome::Failed, "error"),
        (Outcome::Failed, "error"),
        (Outcome::Cancelled, "idle"),
        (Outcome::NoOp, "idle"),
        (Outcome::Busy, "idle"),
    ] {
        let id = state.begin(Origin::Manual, None, UnixMillis::new(0));
        reporter.update(Activity::Working);
        reporter.note_compaction(&state.snapshot);
        state.settle(
            id,
            Feedback {
                outcome,
                ..Feedback::default()
            },
            UnixMillis::new(1),
        );
        reporter.note_compaction(&state.snapshot);
        assert_eq!(reporter.update(Activity::Settled), Some(report(expected)));
        assert_eq!(reporter.update(Activity::Settled), None);
        reporter.update(Activity::Working);
        reporter.note_compaction(&state.snapshot);
        assert_eq!(reporter.update(Activity::Settled), Some(report("idle")));
    }
    reporter.note_turn_started();
    let id = state.begin(Origin::Automatic, Some(7), UnixMillis::new(2));
    state.settle(
        id,
        Feedback {
            outcome: Outcome::Failed,
            ..Feedback::default()
        },
        UnixMillis::new(3),
    );
    reporter.note_compaction(&state.snapshot);
    reporter.note_turn_finished(TurnPresentationOutcome::Completed);
    assert_eq!(reporter.update(Activity::Settled), Some(report("done")));
}

#[test]
fn invalidation_reissues_activity_but_never_replays_a_reported_result() {
    let mut reporter = Reporter::default();
    reporter.update(Activity::Working);
    reporter.invalidate();
    assert_eq!(reporter.update(Activity::Working), Some(report("working")));
    reporter.note_turn_finished(TurnPresentationOutcome::Completed);
    reporter.update(Activity::Settled);
    reporter.invalidate();
    assert_eq!(reporter.update(Activity::Settled), Some(report("idle")));
    reporter.note_failure();
    reporter.invalidate();
    assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
}

#[test]
fn native_completion_waits_for_publication_and_stale_or_duplicate_boundaries_are_ignored() {
    let mut reporter = Reporter::default();
    reporter.note_turn_started();
    reporter.note_lifecycle_finished(TurnFinished {
        turn: TurnId::new(1),
        outcome: TurnPresentationOutcome::Completed,
    });
    assert!(!reporter.has_pending_result());
    reporter.update(Activity::Working);
    assert_eq!(reporter.update(Activity::Settled), None);
    reporter.note_published_outcome(TurnPresentationOutcome::Completed);
    assert!(reporter.has_pending_result());
    assert_eq!(reporter.update(Activity::Settled), Some(report("done")));
    reporter.note_published_outcome(TurnPresentationOutcome::Completed);
    reporter.note_lifecycle_finished(TurnFinished {
        turn: TurnId::new(1),
        outcome: TurnPresentationOutcome::Completed,
    });
    assert_eq!(reporter.update(Activity::Settled), None);
    reporter.note_turn_started();
    reporter.update(Activity::Working);
    reporter.note_lifecycle_finished(TurnFinished {
        turn: TurnId::new(1),
        outcome: TurnPresentationOutcome::Failed,
    });
    assert_eq!(reporter.update(Activity::Settled), Some(report("idle")));
    for turn in [2, 3] {
        reporter.note_lifecycle_finished(TurnFinished {
            turn: TurnId::new(turn),
            outcome: TurnPresentationOutcome::Failed,
        });
        assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
    }
}

#[test]
fn a_late_worker_error_cannot_replace_an_authoritative_paused_or_interrupted_outcome() {
    for outcome in [TurnPresentationOutcome::Paused, TurnPresentationOutcome::Interrupted] {
        let mut reporter = Reporter::default();
        reporter.note_turn_started();
        reporter.update(Activity::Working);
        reporter.note_lifecycle_finished(TurnFinished {
            turn: TurnId::new(1),
            outcome,
        });
        assert_eq!(reporter.update(Activity::Settled), Some(report("idle")));
        reporter.note_worker_failure();
        assert_eq!(reporter.update(Activity::Settled), None);
        reporter.note_turn_started();
        reporter.update(Activity::Working);
        reporter.note_worker_failure();
        assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
    }
}

#[test]
fn an_unpublished_completion_settles_when_the_worker_finishes_and_failure_wins() {
    let mut reporter = Reporter::default();
    reporter.note_lifecycle_finished(TurnFinished {
        turn: TurnId::new(1),
        outcome: TurnPresentationOutcome::Completed,
    });
    reporter.note_worker_settled();
    assert_eq!(reporter.update(Activity::Settled), Some(report("done")));
    reporter.note_turn_started();
    reporter.note_lifecycle_finished(TurnFinished {
        turn: TurnId::new(2),
        outcome: TurnPresentationOutcome::Completed,
    });
    reporter.note_worker_failure();
    assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
    reporter.note_worker_settled();
    assert_eq!(reporter.update(Activity::Settled), None);
}

#[test]
fn one_worker_failure_and_its_terminal_boundary_share_one_result() {
    for reported in [false, true] {
        let mut reporter = Reporter::default();
        reporter.note_turn_started();
        reporter.note_worker_failure();
        if reported {
            assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
        }
        reporter.note_worker_failure();
        reporter.note_lifecycle_finished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Failed,
        });
        assert_eq!(reporter.update(Activity::Settled), (!reported).then(|| report("error")));
    }
}

#[test]
fn a_finished_turn_stays_settled_during_worker_cleanup_until_new_work_starts() {
    let mut reporter = Reporter::default();
    reporter.note_turn_started();
    assert!(!reporter.has_settled_turn());
    reporter.note_lifecycle_finished(TurnFinished {
        turn: TurnId::new(1),
        outcome: TurnPresentationOutcome::Interrupted,
    });
    reporter.update(Activity::Settled);
    assert!(reporter.has_settled_turn());
    reporter.note_worker_failure();
    assert_eq!(reporter.update(Activity::Settled), None);
    reporter.note_turn_started();
    assert!(!reporter.has_settled_turn());
}

#[test]
fn a_busy_compaction_rejection_cannot_consume_a_turn_awaiting_publication() {
    let mut reporter = Reporter::default();
    reporter.note_lifecycle_finished(TurnFinished {
        turn: TurnId::new(1),
        outcome: TurnPresentationOutcome::Completed,
    });
    let mut state = State::default();
    let operation = state.begin(Origin::Manual, None, UnixMillis::new(0));
    state.settle(
        operation,
        Feedback {
            outcome: Outcome::Busy,
            ..Feedback::default()
        },
        UnixMillis::new(1),
    );
    reporter.note_compaction(&state.snapshot);
    reporter.note_published_outcome(TurnPresentationOutcome::Completed);
    assert_eq!(reporter.update(Activity::Settled), Some(report("done")));
}

#[test]
fn a_turn_start_publishes_working_before_a_synchronous_failure_settles_it() {
    let mut reporter = Reporter::default();
    reporter.note_turn_started();
    assert_eq!(reporter.update(Activity::Working), Some(report("working")));
    reporter.note_worker_failure();
    assert_eq!(reporter.update(Activity::Settled), Some(report("error")));
}

#[test]
fn a_failed_status_write_does_not_consume_the_result_or_its_retry() {
    let mut reporter = Reporter::default();
    reporter.note_failure();
    assert!(reporter.write_to(&NoTerminalOutput, Activity::Settled).is_err());
    let output = CapturingTerminalOutput::new();
    reporter.write_to(&output, Activity::Settled).unwrap();
    reporter.write_to(&output, Activity::Settled).unwrap();
    assert_eq!(output.written(), report("error").as_bytes());
}

#[test]
fn messages_drop_invalid_utf8_collapse_controls_and_bound_without_splitting_characters() {
    let message = Message::new(b"  Run\n\ttests?\x1b]2;owned\x07 \xc2\x9b now\xff\xe2 ok  ");
    assert_eq!(message.0, "Run tests? ]2;owned now ok");
    let message = Message::new("é".repeat(200).as_bytes());
    assert!(message.0.len() <= 256);
    assert!(message.0.ends_with("..."));
    assert!(std::str::from_utf8(message.0.as_bytes()).is_ok());
    let mut reporter = Reporter::default();
    let report = reporter.update(Activity::Question(message)).unwrap();
    assert_eq!(report.matches('\x1b').count(), 2);
    let encoded = report.split_once(":msg=").unwrap().1.strip_suffix("\x1b\\").unwrap();
    let decoded = trogonai_harness_text::base64::decode(encoded).unwrap();
    assert!(decoded.len() <= 256);
    assert!(std::str::from_utf8(&decoded).unwrap().chars().all(|c| !c.is_control()));
}

#[test]
fn every_report_repeats_the_title_before_the_message() {
    let mut reporter = Reporter::default();
    reporter.set_title(Title::new("fix the parser"));
    assert_eq!(
        reporter.update(Activity::Working),
        Some(titled("working", "fix the parser"))
    );
    assert_eq!(
        reporter.update(Activity::Permission(Message::new(b"Run tests?"))),
        Some(report_with(
            "blocked:kind=permission",
            Some("fix the parser"),
            Some("Run tests?")
        ))
    );
    reporter.note_turn_finished(TurnPresentationOutcome::Completed);
    assert_eq!(
        reporter.update(Activity::Settled),
        Some(titled("done", "fix the parser"))
    );
}

#[test]
fn a_new_title_reissues_idle_or_working_but_never_repeats_a_result_or_a_block() {
    let mut reporter = Reporter::default();
    reporter.set_title(Title::new("one"));
    reporter.update(Activity::Working);
    reporter.set_title(Title::new("one"));
    assert_eq!(reporter.update(Activity::Working), None);
    reporter.set_title(Title::new("two"));
    assert_eq!(reporter.update(Activity::Working), Some(titled("working", "two")));
    reporter.set_title(None);
    assert_eq!(reporter.update(Activity::Working), Some(report("working")));

    reporter.note_turn_finished(TurnPresentationOutcome::Completed);
    reporter.update(Activity::Settled);
    reporter.set_title(Title::new("three"));
    assert_eq!(reporter.update(Activity::Settled), None);
    assert_eq!(reporter.update(Activity::Working), Some(titled("working", "three")));

    reporter.update(Activity::Question(Message::new(b"Continue?")));
    reporter.set_title(Title::new("four"));
    assert_eq!(reporter.update(Activity::Question(Message::new(b"Continue?"))), None);
}

#[test]
fn titles_drop_controls_and_bound_to_the_protocol_limit_without_splitting_characters() {
    assert_eq!(Title::new(" \n\t\x1b "), None);
    assert_eq!(
        Title::new("fix\n the\x1b]2;x\x07 parser").unwrap().0,
        "fix the ]2;x parser"
    );
    let title = Title::new(&"é".repeat(200)).unwrap();
    assert!(title.0.len() <= 192);
    assert!(title.0.ends_with("..."));
    let mut reporter = Reporter::default();
    reporter.set_title(Some(title));
    let report = reporter.update(Activity::Working).unwrap();
    assert_eq!(report.matches('\x1b').count(), 2);
}
