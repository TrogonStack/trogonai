use std::cell::Cell;
use std::rc::Rc;

use super::*;
use trogonai_harness_types::{FinishedTool, ToolCallId, ToolOutcome, TurnFinished};

#[derive(Debug)]
struct DropTracker {
    value: u8,
    drops: Rc<Cell<usize>>,
}

impl Drop for DropTracker {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

fn lifecycle_id(turn: u64, call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(turn), ToolCallId::new(call).expect("a valid tool call id"))
}

fn cancelled_terminal(id: ToolLifecycleId) -> ToolLifecycleEvent {
    ToolLifecycleEvent::Terminal(FinishedTool {
        id,
        outcome: ToolOutcome::new(ToolOutcomeKind::Cancelled, "cancelled"),
        result: None,
        result_memory: None,
        command_artifact_handle: None,
    })
}

fn interrupted_turn(turn: u64) -> ToolLifecycleEvent {
    ToolLifecycleEvent::TurnFinished(TurnFinished {
        turn: TurnId::new(turn),
        outcome: TurnPresentationOutcome::Interrupted,
    })
}

#[derive(Default)]
struct Handler {
    ordinary_prompts: usize,
}

impl WorkerEventHandler for Handler {
    type Error = ();
    type SkillBinding = ();
    type SkillDisplaySpan = ();
    type Table = ();
    type CodeBlock = ();
    type CommandStream = ();
    type Diff = ();
    type SessionGrant = ();
    type LifecycleSnapshot = ();
    type LifecycleRecord = ();
    type LifecycleTransition = ();

    fn lifecycle_snapshot(&self) {}

    fn lifecycle_record(&self, _id: &ToolLifecycleId) -> Option<Self::LifecycleRecord> {
        None
    }

    fn apply_tool_lifecycle(&mut self, _event: ToolLifecycleEvent) -> Result<Self::LifecycleTransition, Self::Error> {
        Ok(())
    }

    fn finish_tool_lifecycle_batch(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn write_user_prompt(&mut self, _prompt: UserTurn) -> Result<(), Self::Error> {
        self.ordinary_prompts += 1;
        Ok(())
    }

    fn append_text(&mut self, _text: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn drain_assistant_text(&mut self) -> Result<AssistantTextDrainResult, Self::Error> {
        Ok(AssistantTextDrainResult::Drained)
    }

    fn open_model_picker(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn semantic_notice(&mut self, _notice: SemanticNotice) -> Result<(), Self::Error> {
        Ok(())
    }

    fn command_output(
        &mut self,
        _lifecycle_id: Option<ToolLifecycleId>,
        _stream: Self::CommandStream,
        _text: &str,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn command_output_complete(&mut self, _lifecycle_id: Option<ToolLifecycleId>) -> Result<(), Self::Error> {
        Ok(())
    }

    fn diff_block(&mut self, _diff: Self::Diff) -> Result<(), Self::Error> {
        Ok(())
    }

    fn append_history_turn(&mut self, _prompt: FinishedPrompt) -> Result<(), Self::Error> {
        Ok(())
    }

    fn session_grant(&mut self, _grant: Self::SessionGrant) -> Result<(), Self::Error> {
        Ok(())
    }

    fn error_text(&mut self, _notice: SemanticNotice) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn a_bound_prompt_falls_back_to_the_ordinary_prompt_writer() {
    let mut handler = Handler::default();

    handler
        .write_user_prompt_with_skill_bindings(UserTurn::default(), &[()], &[()])
        .expect("the fallback writer succeeds");

    assert_eq!(handler.ordinary_prompts, 1);
}

#[test]
fn a_worker_picker_request_stays_out_of_the_borrowed_composer() {
    let mut runtime = crate::runtime::Runtime::new();
    runtime.stash_model_picker_draft();
    let opened = Cell::new(false);

    assert_eq!(
        open_worker_model_picker(&runtime, || {
            opened.set(true);
            Ok::<_, ()>(())
        }),
        Ok(false)
    );
    assert!(!opened.get());
    assert!(runtime.model_picker_draft_is_stashed());
    assert!(runtime.editor().composer().text().is_empty());
}

#[test]
fn a_worker_picker_request_opens_when_the_composer_is_available() {
    let runtime = crate::runtime::Runtime::new();
    let opened = Cell::new(false);

    assert_eq!(
        open_worker_model_picker(&runtime, || {
            opened.set(true);
            Ok::<_, ()>(())
        }),
        Ok(true)
    );
    assert!(opened.get());
}

#[test]
fn a_detached_batch_releases_claimed_and_unvisited_events_exactly_once() {
    let drops = Rc::new(Cell::new(0));
    let events = (1..=3)
        .map(|value| DropTracker {
            value,
            drops: Rc::clone(&drops),
        })
        .collect();

    {
        let mut batch = DetachedWorkerEventBatch::init(events);
        assert_eq!(batch.claim().map(|event| event.value), Some(1));
    }

    assert_eq!(drops.get(), 3);
}

#[test]
fn a_blocked_claim_transfers_with_its_suffix_in_original_order() {
    let drops = Rc::new(Cell::new(0));
    let events = (1..=4)
        .map(|value| DropTracker {
            value,
            drops: Rc::clone(&drops),
        })
        .collect();
    let mut batch = DetachedWorkerEventBatch::init(events);

    assert_eq!(batch.claim().map(|event| event.value), Some(1));
    assert_eq!(batch.claim().map(|event| event.value), Some(2));
    assert_eq!(
        batch
            .claimed_and_remaining()
            .map(|event| event.value)
            .collect::<Vec<_>>(),
        vec![2, 3, 4]
    );

    let transferred = batch.mark_claimed_and_remaining_transferred();
    drop(batch);
    assert_eq!(drops.get(), 1);
    assert_eq!(
        transferred.iter().map(|event| event.value).collect::<Vec<_>>(),
        vec![2, 3, 4]
    );

    drop(transferred);
    assert_eq!(drops.get(), 4);
}

#[test]
#[should_panic(expected = "claimed_and_remaining requires a successful claim")]
fn an_unclaimed_batch_rejects_suffix_access() {
    let batch = DetachedWorkerEventBatch::init(vec![1]);

    let _ = batch.claimed_and_remaining().count();
}

#[test]
fn web_progress_labels_keep_the_non_bold_status_style() {
    let cases = [
        format_web_search_progress(&WebSearchProgress::QueryStarted("zig terminal".to_owned())),
        format_web_search_progress(&WebSearchProgress::ResultsReceived {
            query: "zig terminal".to_owned(),
            result_count: 2,
        }),
        format_web_fetch_progress(&WebFetchProgress::Fetching("https://example.com".to_owned())),
        format_web_fetch_progress(&WebFetchProgress::Converting("https://example.com".to_owned())),
    ];

    assert!(cases.iter().all(|label| !label.contains("\x1b[1m")));
    assert_eq!(
        cases,
        [
            "● Searching\x1b[0m \x1b[38;5;245mzig terminal\x1b[0m",
            "● Found 2 results\x1b[0m \x1b[38;5;245mzig terminal\x1b[0m",
            "● Fetching\x1b[0m \x1b[38;5;245mhttps://example.com\x1b[0m",
            "● Converting\x1b[0m \x1b[38;5;245mhttps://example.com\x1b[0m",
        ]
    );
}

#[test]
fn one_search_result_uses_the_singular_label() {
    assert_eq!(
        format_web_search_progress(&WebSearchProgress::ResultsReceived {
            query: "rust".to_owned(),
            result_count: 1,
        }),
        "● Found 1 result\x1b[0m \x1b[38;5;245mrust\x1b[0m"
    );
}

#[test]
fn an_interrupted_closure_is_admitted_before_the_finalized_watermark_can_drop_it() {
    let id = lifecycle_id(7, "call");
    let closure = interrupted_turn(7);
    let events = [CancellationEvent::ToolLifecycle(&closure)];

    assert_eq!(
        cancelled_tool_start_admission(TurnId::new(7), &id, &events),
        CancelledEventAdmission::Admit
    );
}

#[test]
fn a_finalized_tool_start_without_a_closure_is_dropped() {
    let id = lifecycle_id(7, "call");

    assert_eq!(
        cancelled_tool_start_admission(TurnId::new(7), &id, &[]),
        CancelledEventAdmission::Drop
    );
}

#[test]
fn an_unfinalized_tool_start_without_a_closure_is_deferred() {
    let id = lifecycle_id(8, "call");

    assert_eq!(
        cancelled_tool_start_admission(TurnId::new(7), &id, &[]),
        CancelledEventAdmission::DeferUntilClosure
    );
}

#[test]
fn only_a_matching_cancelled_terminal_closes_a_tool_start() {
    let id = lifecycle_id(7, "call");
    let matching = cancelled_terminal(id.clone());
    let other_call = cancelled_terminal(lifecycle_id(7, "other"));
    let other_turn = cancelled_terminal(lifecycle_id(8, "call"));
    let completed = ToolLifecycleEvent::Terminal(FinishedTool {
        id: id.clone(),
        outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "completed"),
        result: None,
        result_memory: None,
        command_artifact_handle: None,
    });

    assert!(batch_contains_interrupted_closure(
        &[CancellationEvent::ToolLifecycle(&matching)],
        &id
    ));
    for event in [&other_call, &other_turn, &completed] {
        assert!(!batch_contains_interrupted_closure(
            &[CancellationEvent::ToolLifecycle(event)],
            &id
        ));
    }
}

#[test]
fn a_terminal_whose_outcome_is_unknown_closes_a_tool_start() {
    let id = lifecycle_id(7, "call");
    let unknown = ToolLifecycleEvent::Terminal(FinishedTool {
        id: id.clone(),
        outcome: ToolOutcome::new(ToolOutcomeKind::Unknown, "may have executed"),
        result: None,
        result_memory: None,
        command_artifact_handle: None,
    });

    assert!(batch_contains_interrupted_closure(
        &[CancellationEvent::ToolLifecycle(&unknown)],
        &id
    ));
}

#[test]
fn an_interrupted_turn_closes_only_tools_from_that_turn() {
    let closure = interrupted_turn(7);

    assert!(batch_contains_interrupted_closure(
        &[CancellationEvent::ToolLifecycle(&closure)],
        &lifecycle_id(7, "call")
    ));
    assert!(!batch_contains_interrupted_closure(
        &[CancellationEvent::ToolLifecycle(&closure)],
        &lifecycle_id(8, "call")
    ));
}

#[test]
fn a_later_prompt_fences_an_interrupted_batch_segment() {
    let closure = interrupted_turn(7);
    let events = [
        CancellationEvent::Other,
        CancellationEvent::BeginPrompt,
        CancellationEvent::ToolLifecycle(&closure),
    ];

    assert!(!batch_segment_ends_interrupted(&events));
    assert!(batch_segment_ends_interrupted(&events[1..]));
}
