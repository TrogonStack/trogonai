use super::*;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn};

fn work(raw: &str) -> WorkId {
    WorkId::new(raw).expect("a work id")
}

fn unclaimed() -> HistoryTurn {
    AssistantHistoryTurn::new(UserTurn::new("fix the build"), "fixed").into()
}

fn claimed(raw: &str) -> HistoryTurn {
    AssistantHistoryTurn::new(UserTurn::new("fix the build").for_work(work(raw)), "fixed").into()
}

fn summary() -> HistoryTurn {
    HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("earlier turns", 4, 1))
}

#[test]
fn a_turn_that_ended_early_says_why_it_ended() {
    assert_eq!(
        interrupted_turn_notice(InterruptedTerminalReason::Cancelled).body,
        "cancelled"
    );
    assert_eq!(
        interrupted_turn_notice(InterruptedTerminalReason::Failed).body,
        "failed"
    );
    assert_eq!(
        interrupted_turn_notice(InterruptedTerminalReason::Failed).tone,
        NoticeTone::Error
    );
}

#[test]
fn an_image_keeps_only_the_part_of_its_path_that_travels() {
    assert_eq!(
        project_snapshot_locator(Path::new("/Homes/someone/shot.png")),
        "images/shot.png"
    );
    assert_eq!(
        project_snapshot_locator(Path::new("images/shot.png")),
        "images/shot.png"
    );
    assert_eq!(project_snapshot_locator(Path::new("shot.png")), "shot.png");
}

#[test]
fn a_turn_nobody_claimed_takes_the_identifier_of_the_event_that_claims_it() {
    let mut turn = unclaimed();
    assert_eq!(
        decide_work_id_association(&turn, Some(&work("job-9"))),
        Ok(WorkIdAssociation::CopyEvent)
    );
    copy_work_id_to_turn(&mut turn, &work("job-9")).expect("an unclaimed turn");
    assert_eq!(history_turn_work_id(&turn), Some(&work("job-9")));
}

#[test]
fn replaying_the_event_that_claimed_a_turn_changes_nothing() {
    let mut turn = claimed("job-9");
    assert_eq!(
        decide_work_id_association(&turn, Some(&work("job-9"))),
        Ok(WorkIdAssociation::AlreadyAssociated)
    );
    copy_work_id_to_turn(&mut turn, &work("job-9")).expect("the same claim twice");
    assert_eq!(history_turn_work_id(&turn), Some(&work("job-9")));
}

#[test]
fn a_turn_is_never_moved_from_one_piece_of_work_to_another() {
    let mut turn = claimed("job-9");
    assert_eq!(
        decide_work_id_association(&turn, Some(&work("job-10"))),
        Err(ConflictingWorkIdError)
    );
    assert_eq!(
        copy_work_id_to_turn(&mut turn, &work("job-10")),
        Err(ConflictingWorkIdError)
    );
    assert_eq!(
        history_turn_work_id(&turn),
        Some(&work("job-9")),
        "the refused claim left the turn as it was"
    );
}

#[test]
fn an_event_that_names_no_work_may_only_reach_a_turn_that_belongs_to_none() {
    assert_eq!(
        decide_work_id_association(&unclaimed(), None),
        Ok(WorkIdAssociation::None)
    );
    assert_eq!(
        decide_work_id_association(&claimed("job-9"), None),
        Err(ConflictingWorkIdError)
    );
}

#[test]
fn a_summary_stands_for_many_turns_so_it_belongs_to_no_one_piece_of_work() {
    assert_eq!(history_turn_work_id(&summary()), None);
    assert_eq!(
        decide_work_id_association(&summary(), None),
        Ok(WorkIdAssociation::None)
    );
    assert_eq!(
        decide_work_id_association(&summary(), Some(&work("job-9"))),
        Err(ConflictingWorkIdError)
    );
}

#[test]
fn a_call_is_reanswered_only_where_it_carries_the_answer_being_replaced() {
    let held = ToolCallId::new("held").expect("a call id");
    let finished = ToolCallId::new("finished").expect("a call id");
    let shell = trogonai_harness_types::ToolName::new("shell").expect("a tool name");
    let mut execution = ExecutionMemory::default();
    execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            Vec::new(),
            vec![
                PersistedToolResult::new(
                    held.clone(),
                    shell.clone(),
                    PersistedToolStatus::Failure,
                    INTERRUPTED_TOOL_OUTPUT,
                ),
                PersistedToolResult::new(finished.clone(), shell, PersistedToolStatus::Success, "done"),
            ],
        ));

    assert!(reanswer_call(
        &mut execution,
        &held,
        INTERRUPTED_TOOL_OUTPUT,
        AWAITING_APPROVAL_TOOL_OUTPUT
    ));
    assert!(!reanswer_call(
        &mut execution,
        &finished,
        INTERRUPTED_TOOL_OUTPUT,
        AWAITING_APPROVAL_TOOL_OUTPUT
    ));
    assert!(!reanswer_call(
        &mut execution,
        &held,
        INTERRUPTED_TOOL_OUTPUT,
        AWAITING_APPROVAL_TOOL_OUTPUT
    ));

    let step = &execution.tool_steps[0];
    assert_eq!(
        step.result_for(&held).map(|r| r.output.as_str()),
        Some(AWAITING_APPROVAL_TOOL_OUTPUT)
    );
    assert_eq!(step.result_for(&finished).map(|r| r.output.as_str()), Some("done"));
}
