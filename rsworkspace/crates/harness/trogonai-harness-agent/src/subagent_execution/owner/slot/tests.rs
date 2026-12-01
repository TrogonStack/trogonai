use trogonai_harness_subagent::communication::ToolActivityPhase;
use trogonai_harness_subagent::execution::presentation::{LiveEvent, LivePresentationSink};
use trogonai_harness_text::diff::{DiffEntryPayload, FullDiff};
use trogonai_harness_text::markdown_stream::Event as PresentationEvent;
use trogonai_harness_tooling::Stream;
use trogonai_harness_types::lifecycle::{
    FinishedTool, ProvisionalTool, StartedTool, ToolActivityKind, ToolLifecycleEvent, ToolOutcome,
};
use trogonai_harness_types::lifecycle_id::ToolLifecycleId;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{SessionId, StepId, ToolCallId, ToolName, TurnId, TurnPhase, TurnPhaseUpdate, WorkId};

use trogonai_harness_subagent::execution::recovery::ChildResult;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_subagent::ui_projection_chat::LiveChildOwner;

use super::super::fixture::Borrowed;
use super::{Owner, Slot, SlotFinalizer};
use crate::prompt_queue::CommandOutputChunk;
use crate::worker_event::WorkerEvent;

fn child() -> SessionId {
    SessionId::new("child-1").expect("a non-empty session id")
}

fn a_phase_update() -> TurnPhaseUpdate {
    TurnPhaseUpdate {
        turn_id: TurnId::new(1),
        step_id: StepId::new(1),
        phase: TurnPhase::Running,
    }
}

fn lifecycle_id(call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(1), ToolCallId::new(call).expect("a non-empty call id"))
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a non-empty tool name")
}

fn work(id: &str) -> WorkId {
    WorkId::new(id).expect("a non-empty work id")
}

fn running_slot() -> Slot {
    let slot = Slot::new(child(), false);
    slot.begin_live(&work("r-work"));
    slot
}

#[test]
fn a_new_slot_is_unclaimed_and_running() {
    let slot = Slot::new(child(), true);

    assert_eq!(slot.finalizer, SlotFinalizer::Unclaimed);
    assert!(slot.retry_interrupted);
    assert!(!slot.is_finished());
    assert!(!slot.cancel);
    assert!(!slot.shutdown);
}

#[test]
fn text_a_running_turn_says_is_kept_as_text_and_as_an_event() {
    let slot = running_slot();

    slot.append_text("hello");

    let presentation = slot.live_presentation().expect("the turn said something");
    assert_eq!(presentation.text, "hello");
    assert!(
        matches!(
            presentation.events.as_slice(),
            [WorkerEvent::AssistantPresentation(event)]
                if **event == PresentationEvent::Text("hello".to_owned())
        ),
        "text must remain available both as retained text and as a replayable event"
    );
}

#[test]
fn nothing_is_kept_for_a_slot_whose_run_has_stopped() {
    let slot = running_slot();
    slot.append_text("before");
    slot.mark_finished();

    slot.append_text("after");
    slot.append_tool(&tool("read"), ToolActivityPhase::Started);
    slot.append_event(&WorkerEvent::TurnPhaseUpdate(a_phase_update()));

    let presentation = slot.live_presentation().expect("the turn said something");
    assert_eq!(presentation.text, "before");
    assert!(presentation.tools.is_empty());
    assert_eq!(presentation.events.len(), 1);
}

#[test]
fn a_tool_a_running_turn_reports_is_kept() {
    let slot = running_slot();

    slot.append_tool(&tool("read"), ToolActivityPhase::Started);

    let presentation = slot.live_presentation().expect("the turn said something");
    assert_eq!(presentation.tools.len(), 1);
    assert_eq!(presentation.tools[0].tool_name.as_str(), "read");
}

#[test]
fn an_event_a_reader_would_not_draw_has_no_cost_at_all() {
    assert_eq!(WorkerEvent::QuestionRequested.live_byte_cost(), None);
    assert_eq!(WorkerEvent::OpenModelPicker.live_byte_cost(), None);
}

#[test]
fn an_event_with_no_cost_is_dropped_without_marking_the_turn_truncated() {
    let slot = running_slot();

    slot.append_event(&WorkerEvent::QuestionRequested);

    let presentation = slot.live_presentation().expect("the turn began");
    assert!(presentation.events.is_empty());
    assert!(
        !presentation.events_truncated,
        "nothing a reader would have drawn was lost, so saying so would be a lie"
    );
}

#[test]
fn text_costs_what_it_holds() {
    assert_eq!(
        WorkerEvent::ApiStatusText("thinking".to_owned()).live_byte_cost(),
        Some(8)
    );
    assert_eq!(
        WorkerEvent::AppendUserFeedback("hi".to_owned()).live_byte_cost(),
        Some(2)
    );
    assert_eq!(
        WorkerEvent::AssistantPresentation(Box::new(PresentationEvent::Text("abcd".to_owned()))).live_byte_cost(),
        Some(4)
    );
}

#[test]
fn an_event_that_carries_nothing_still_costs_one_so_the_budget_counts_it() {
    assert_eq!(WorkerEvent::TurnPhaseUpdate(a_phase_update()).live_byte_cost(), Some(1));
    assert_eq!(WorkerEvent::ClearRouteRecoveryStatus.live_byte_cost(), Some(1));
    assert_eq!(WorkerEvent::CommandOutputComplete(None).live_byte_cost(), Some(1));
}

#[test]
fn a_notice_costs_its_topic_and_its_body_but_not_its_tone() {
    let notice = SemanticNotice::new("tool", NoticeTone::Warning, "went wrong");

    assert_eq!(
        WorkerEvent::SemanticNotice(Box::new(notice.clone())).live_byte_cost(),
        Some(14)
    );
    assert_eq!(
        WorkerEvent::ErrorText(Box::new(notice)).live_byte_cost(),
        Some(14),
        "both stored forms must use the same byte accounting"
    );
}

#[test]
fn command_output_costs_its_text_and_the_call_it_belongs_to() {
    let without = WorkerEvent::CommandOutput(CommandOutputChunk {
        lifecycle_id: None,
        stream: Stream::Stdout,
        text: "abc".to_owned(),
    });
    let with = WorkerEvent::CommandOutput(CommandOutputChunk {
        lifecycle_id: Some(lifecycle_id("call-42")),
        stream: Stream::Stdout,
        text: "abc".to_owned(),
    });

    assert_eq!(without.live_byte_cost(), Some(3));
    assert_eq!(with.live_byte_cost(), Some(10));
}

#[test]
fn a_tool_call_costs_every_string_it_carries() {
    let provisional = WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::Provisional(ProvisionalTool {
        id: lifecycle_id("c1"),
        presentation_group: None,
        tool_name: Some(tool("read")),
        activity_kind: ToolActivityKind::Read,
    })));
    let started = WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
        id: lifecycle_id("c1"),
        presentation_group: None,
        reconciles: Some(ToolCallId::new("c0").expect("a non-empty call id")),
        tool_name: tool("read"),
        activity_kind: ToolActivityKind::Read,
        arguments_json: Some("{}".to_owned()),
        place_after_current_transcript: false,
        resolved_display_target: None,
    })));
    let progress = WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::Progress {
        id: lifecycle_id("c1"),
        text: "half".to_owned(),
    }));
    let terminal = WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::Terminal(FinishedTool {
        id: lifecycle_id("c1"),
        outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "ok"),
        result: Some("out".to_owned()),
        result_memory: None,
        command_artifact_handle: None,
    })));

    assert_eq!(provisional.live_byte_cost(), Some(6));
    assert_eq!(started.live_byte_cost(), Some(10));
    assert_eq!(progress.live_byte_cost(), Some(6));
    assert_eq!(terminal.live_byte_cost(), Some(7));
}

#[test]
fn a_diff_costs_its_preview_and_the_whole_change_behind_it() {
    let preview_only = WorkerEvent::DiffBlock(Box::new(DiffEntryPayload {
        preview: b"ab".to_vec(),
        additions: 1,
        deletions: 0,
        full: None,
    }));
    let with_full = WorkerEvent::DiffBlock(Box::new(DiffEntryPayload {
        preview: b"ab".to_vec(),
        additions: 1,
        deletions: 0,
        full: Some(FullDiff::new(b"abcd".to_vec(), lifecycle_id("c1"))),
    }));

    assert_eq!(preview_only.live_byte_cost(), Some(2));
    assert_eq!(with_full.live_byte_cost(), Some(8));
}

#[test]
fn a_provisional_call_that_has_not_named_its_tool_costs_only_the_call() {
    let event = WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::Provisional(ProvisionalTool {
        id: lifecycle_id("c1"),
        presentation_group: None,
        tool_name: None,
        activity_kind: ToolActivityKind::Read,
    })));

    assert_eq!(event.live_byte_cost(), Some(2));
}

fn other_child() -> SessionId {
    SessionId::new("child-2").expect("a non-empty session id")
}

#[test]
fn a_slot_is_found_by_the_child_it_runs_and_not_by_another() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.slots.push(Slot::new(child(), false));

    assert!(owner.find_slot(&child()).is_some());
    assert!(owner.find_slot(&other_child()).is_none());
    assert!(owner.has_local_execution(&child()));
    assert!(!owner.has_local_execution(&other_child()));
}

#[test]
fn removing_a_slot_hands_it_back_and_leaves_the_child_unowned() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.slots.push(Slot::new(child(), false));
    owner.slots.push(Slot::new(other_child(), false));

    let removed = owner.remove_slot(&child()).expect("the slot just pushed");

    assert_eq!(removed.child_id, child());
    assert!(!owner.has_local_execution(&child()));
    assert!(owner.has_local_execution(&other_child()));
    assert!(owner.remove_slot(&child()).is_none());
}

#[test]
fn removing_the_first_of_three_slots_swaps_the_last_into_its_place() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let third = SessionId::new("child-3").expect("a non-empty session id");
    owner.slots.push(Slot::new(child(), false));
    owner.slots.push(Slot::new(other_child(), false));
    owner.slots.push(Slot::new(third.clone(), false));

    owner.remove_slot(&child());

    assert_eq!(owner.slots[0].child_id, third);
    assert_eq!(owner.slots[1].child_id, other_child());
}

#[test]
fn a_slot_restarts_only_when_woken_and_neither_it_nor_the_owner_is_stopping() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let mut slot = Slot::new(child(), false);

    assert!(!owner.should_restart(&slot));

    slot.wake_requested = true;
    assert!(owner.should_restart(&slot));

    slot.shutdown = true;
    assert!(!owner.should_restart(&slot));

    slot.shutdown = false;
    owner.closed = true;
    assert!(!owner.should_restart(&slot));
}

#[test]
fn a_child_is_externally_busy_from_a_finished_slot_a_completion_or_recovery() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);

    assert!(!owner.external_busy(&child()));

    owner.recovery_external_busy.mark(child());
    assert!(owner.external_busy(&child()));
    assert!(!owner.external_busy(&other_child()));

    owner.cache_completion(other_child(), ChildResult::ExternalBusy);
    assert!(owner.external_busy(&other_child()));
}

#[test]
fn a_running_slot_is_not_externally_busy_however_it_ends_up() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let mut slot = Slot::new(child(), false);
    slot.result = ChildResult::ExternalBusy;
    owner.slots.push(slot);

    assert!(!owner.external_busy(&child()));

    owner.slots[0].mark_finished();
    assert!(owner.external_busy(&child()));
}

#[test]
fn a_finished_slot_presents_nothing_however_much_it_said_while_running() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    let slot = running_slot();
    slot.append_text("half a sentence");
    owner.slots.push(slot);

    assert!(owner.live_presentation(&child()).is_some());
    assert!(owner.live_presentation(&other_child()).is_none());

    owner.slots[0].mark_finished();

    assert!(owner.live_presentation(&child()).is_none());
}

#[test]
fn a_slot_that_has_said_nothing_yet_presents_nothing() {
    let borrowed = Borrowed::new();
    let manager = Manager::new(&borrowed.store);
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.slots.push(Slot::new(child(), false));

    assert!(owner.live_presentation(&child()).is_none());
}

#[test]
fn a_slot_put_back_to_work_presents_what_the_new_turn_says() {
    let slot = running_slot();
    slot.append_text("before");
    slot.mark_finished();
    slot.append_text("while stopped");

    slot.mark_running();
    slot.append_text(" and after");

    assert!(!slot.is_finished());
    let presentation = slot.live_presentation().expect("the turn said something");
    assert_eq!(presentation.text, "before and after");
}

#[test]
fn putting_a_slot_back_to_work_keeps_what_its_last_turn_said() {
    let slot = running_slot();
    slot.append_text("the previous turn");
    slot.mark_finished();

    slot.mark_running();

    let presentation = slot.live_presentation().expect("the turn said something");
    assert_eq!(
        presentation.text, "the previous turn",
        "the restart path resets finished and touches neither live nor result, so rebuilding the slot here would lose this"
    );
}

#[test]
fn a_turn_that_says_something_before_it_begins_is_not_heard() {
    let slot = Slot::new(child(), false);

    slot.append_text("said before the turn opened");

    assert!(
        slot.live_presentation().is_none(),
        "a presentation belongs to one piece of work, so there is nothing to attach this to"
    );
}

#[test]
fn beginning_a_turn_discards_what_the_slot_was_still_holding() {
    let slot = running_slot();
    slot.append_text("the previous turn");

    slot.begin_live(&work("s-work"));

    let presentation = slot.live_presentation().expect("a turn is in flight");
    assert_eq!(presentation.work_id, work("s-work"));
    assert_eq!(
        presentation.text, "",
        "the new turn starts from nothing, whatever the last one left"
    );
}

#[test]
fn beginning_a_turn_is_not_refused_by_the_finished_flag() {
    let slot = running_slot();
    slot.append_text("the previous turn");
    slot.mark_finished();

    slot.begin_live(&work("s-work"));

    let presentation = slot
        .live_presentation()
        .expect("the slot took the new work despite the flag");
    assert_eq!(presentation.work_id, work("s-work"));
    assert_eq!(
        presentation.text, "",
        "guarding this on finished would run the restarted turn under the last turn's presentation"
    );
}

#[test]
fn clearing_a_finished_turn_leaves_a_reader_nothing_to_draw() {
    let slot = running_slot();
    slot.append_text("what the turn said");

    slot.clear_live();

    assert!(slot.live_presentation().is_none());
    assert!(
        !slot.is_finished(),
        "the turn ending and the slot being finished are separate, which is why this is not folded into mark_finished"
    );
}
