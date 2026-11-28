use super::*;
use crate::ToolOutcomeKind;

#[test]
fn a_deletion_carries_no_line_number_in_the_file_it_is_missing_from() {
    let deletion = CommittedFileLine::deletion(12, "old text");
    assert_eq!(deletion.old_line(), Some(12));
    assert_eq!(deletion.new_line(), None);

    let addition = CommittedFileLine::addition(12, "new text");
    assert_eq!(addition.old_line(), None);
    assert_eq!(addition.new_line(), Some(12));

    let elision = CommittedFileLine::elision("40 lines");
    assert_eq!(elision.old_line(), None);
    assert_eq!(elision.new_line(), None);
}

#[test]
fn an_abridged_change_still_reports_the_totals_of_the_whole_change() {
    let presentation = CommittedFilePresentation::new(
        "src/main.rs",
        CommittedFileKind::Edited,
        vec![CommittedFileLine::elision("120 lines")],
        DiffStat {
            additions: 80,
            deletions: 40,
        },
    )
    .abridged();

    assert_eq!(presentation.lines.len(), 1);
    assert_eq!(presentation.stat.additions, 80);
    assert!(presentation.truncated);
}

#[test]
fn a_lost_command_output_offers_no_handle_to_fetch_it_by() {
    assert_eq!(CommandOutputReplay::Unavailable.descriptor(), None);
    let available = CommandOutputReplay::Available(CommandOutputReplayDescriptor {
        handle: "run-7".to_owned(),
        framed_bytes: 4096,
    });
    assert_eq!(available.descriptor().map(|held| held.handle.as_str()), Some("run-7"));
}

#[test]
fn a_terminal_action_somebody_stopped_is_cancelled_from_either_side() {
    assert_eq!(
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Cancelled).outcome_kind(),
        ToolOutcomeKind::Cancelled
    );
    assert_eq!(
        TerminalActionPresentation::Failed(TerminalFailurePresentation::Cancelled).outcome_kind(),
        ToolOutcomeKind::Cancelled
    );
}

#[test]
fn only_a_zero_status_from_the_terminal_completed_the_call() {
    assert_eq!(
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Exited { code: 0 }).outcome_kind(),
        ToolOutcomeKind::Completed
    );
    assert_eq!(
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Exited { code: 1 }).outcome_kind(),
        ToolOutcomeKind::Failed
    );
    assert_eq!(
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Signaled { signal: 9 }).outcome_kind(),
        ToolOutcomeKind::Failed
    );
    assert_eq!(
        TerminalActionPresentation::Returned(TerminalReturnPresentation::SafetyCeiling).outcome_kind(),
        ToolOutcomeKind::Completed
    );
}

#[test]
fn a_terminal_that_never_started_is_not_a_terminal_that_returned_a_status() {
    let never_started = TerminalActionPresentation::Failed(TerminalFailurePresentation::ShellUnavailable);

    assert_eq!(never_started.outcome_kind(), ToolOutcomeKind::Failed);
    assert_eq!(
        TerminalFailurePresentation::ShellUnavailable.detail(),
        "terminal shell is unavailable"
    );
}
