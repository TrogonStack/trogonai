use std::convert::Infallible;

use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::{TokenCount, TurnSummary, UserTurn};

use super::*;

#[derive(Debug, Default)]
struct Capture {
    emitted: Vec<u8>,
    finished: Vec<FinishedPrompt>,
}

impl TickCallbacks for Capture {
    type Error = Infallible;

    fn emit(&mut self, text: &[u8]) -> Result<(), Self::Error> {
        self.emitted.extend_from_slice(text);
        Ok(())
    }

    fn finish(&mut self, finished: FinishedPrompt) -> Result<FinishResult<Self::Error>, Self::Error> {
        self.finished.push(finished);
        Ok(FinishResult::Committed)
    }
}

fn at(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn assistant_turn() -> HistoryTurn {
    AssistantHistoryTurn::new(UserTurn::new("u"), "a").into()
}

fn interrupted_turn() -> HistoryTurn {
    InterruptedHistoryTurn::cancelled(UserTurn::new("u")).into()
}

fn compacted_turn() -> HistoryTurn {
    CompactedSummaryHistoryTurn::new("summary", 1, 1).into()
}

fn finished(turn: HistoryTurn) -> FinishedPrompt {
    FinishedPrompt::new(turn)
}

#[test]
fn tick_emits_one_queued_rendered_block_atomically() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"A complete rendered paragraph.\n\n");

    pacer.tick(Duration::ZERO, &mut capture).unwrap();

    assert_eq!(capture.emitted, b"A complete rendered paragraph.\n\n");
    assert!(!pacer.has_pending());
}

#[test]
fn presentation_boundary_emits_the_queued_block_before_continuing() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"Explanation before a tool.\n");

    pacer
        .flush_presentation_at_boundary(Duration::ZERO, &mut capture)
        .unwrap();

    assert_eq!(capture.emitted, b"Explanation before a tool.\n");
    assert!(!pacer.has_pending());
}

#[test]
fn tick_emits_a_complete_utf8_block() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue("áñ".as_bytes());

    pacer.tick(Duration::ZERO, &mut capture).unwrap();

    assert_eq!(capture.emitted, "áñ".as_bytes());
    assert!(!pacer.has_pending());
}

#[test]
fn partial_utf8_at_buffer_tail_is_held_until_rest_arrives() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(&[0xc3]);

    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    assert!(capture.emitted.is_empty());
    assert_eq!(pacer.pending, [0xc3]);

    pacer.enqueue(&[0xa1]);
    pacer.tick(at(1), &mut capture).unwrap();
    assert_eq!(capture.emitted, "á".as_bytes());
}

#[test]
fn large_rendered_block_emits_in_one_tick() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    let big = vec![b'x'; 1_000];
    pacer.enqueue(&big);

    pacer.tick(Duration::ZERO, &mut capture).unwrap();

    assert_eq!(capture.emitted, big);
    assert!(!pacer.has_pending());
}

#[test]
fn defer_finish_returns_false_when_buffer_empty() {
    let mut pacer = AssistantPacer::default();
    assert!(!pacer.defer_finish(finished(assistant_turn())));
    assert!(pacer.deferred_turn.is_none());
}

#[test]
fn presentation_boundary_neutralizes_only_the_incomplete_ansi_or_utf8_tail() {
    let mut csi_pacer = AssistantPacer::default();
    let mut csi_capture = Capture::default();
    csi_pacer.enqueue(b"visible\x1b[1");
    csi_pacer.tick(Duration::ZERO, &mut csi_capture).unwrap();
    csi_pacer
        .flush_presentation_at_boundary(at(100), &mut csi_capture)
        .unwrap();
    assert_eq!(csi_capture.emitted, b"visible\xef\xbf\xbd\x1b[0m");
    assert!(!csi_pacer.has_pending());
    assert!(!csi_pacer.sgr.is_active());

    let mut utf8_pacer = AssistantPacer::default();
    let mut utf8_capture = Capture::default();
    utf8_pacer.enqueue(&[0xc3]);
    utf8_pacer
        .flush_presentation_at_boundary(Duration::ZERO, &mut utf8_capture)
        .unwrap();
    assert_eq!(utf8_capture.emitted, BOUNDARY_REPLACEMENT);
    assert!(!utf8_pacer.has_pending());

    let mut osc_pacer = AssistantPacer::default();
    let mut osc_capture = Capture::default();
    osc_pacer.enqueue(b"visible\x1b]52;c;unsafe");
    osc_pacer.tick(Duration::ZERO, &mut osc_capture).unwrap();
    osc_pacer
        .flush_presentation_at_boundary(at(100), &mut osc_capture)
        .unwrap();
    assert_eq!(osc_capture.emitted, b"visible\xef\xbf\xbd\x1b[0m");
    assert!(
        !osc_capture
            .emitted
            .windows(b"52;c;unsafe".len())
            .any(|window| window == b"52;c;unsafe")
    );
    assert!(!osc_pacer.has_pending());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InjectedEmitFailure;

struct FailingEmit;

impl TickCallbacks for FailingEmit {
    type Error = InjectedEmitFailure;

    fn emit(&mut self, _: &[u8]) -> Result<(), Self::Error> {
        Err(InjectedEmitFailure)
    }

    fn finish(&mut self, _: FinishedPrompt) -> Result<FinishResult<Self::Error>, Self::Error> {
        Ok(FinishResult::Committed)
    }
}

#[test]
fn presentation_boundary_preserves_callback_errors_and_pending_bytes() {
    let mut pacer = AssistantPacer::default();
    pacer.enqueue(b"\x1b[1");

    assert_eq!(
        pacer.flush_presentation_at_boundary(Duration::ZERO, &mut FailingEmit),
        Err(InjectedEmitFailure)
    );
    assert_eq!(pacer.pending, b"\x1b[1");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeferredFinishError {
    Persistence,
    Presentation,
}

struct DeferredFinishCallbacks {
    committed: bool,
    fail: bool,
    commits: usize,
    capture: Capture,
}

impl TickCallbacks for DeferredFinishCallbacks {
    type Error = DeferredFinishError;

    fn emit(&mut self, text: &[u8]) -> Result<(), Self::Error> {
        self.capture.emit(text).map_err(|error| match error {})
    }

    fn finish(&mut self, finished: FinishedPrompt) -> Result<FinishResult<Self::Error>, Self::Error> {
        if self.fail && !self.committed {
            return Err(DeferredFinishError::Persistence);
        }
        self.commits += 1;
        if self.fail {
            return Ok(FinishResult::PresentationFailed(DeferredFinishError::Presentation));
        }
        match self.capture.finish(finished) {
            Ok(FinishResult::Committed) => Ok(FinishResult::Committed),
            Ok(FinishResult::PresentationFailed(_)) => {
                Ok(FinishResult::PresentationFailed(DeferredFinishError::Presentation))
            }
        }
    }
}

#[test]
fn deferred_finish_retains_unacknowledged_history_without_retrying_committed_presentation() {
    for committed in [false, true] {
        let mut pacer = AssistantPacer::default();
        let mut callbacks = DeferredFinishCallbacks {
            committed,
            fail: true,
            commits: 0,
            capture: Capture::default(),
        };
        pacer.enqueue(b"tail");
        assert!(pacer.defer_finish(finished(assistant_turn())));
        assert_eq!(
            pacer.tick(Duration::ZERO, &mut callbacks),
            Err(if committed {
                DeferredFinishError::Presentation
            } else {
                DeferredFinishError::Persistence
            })
        );
        assert_eq!(pacer.deferred_turn.is_some(), !committed);
        callbacks.fail = false;
        pacer.tick(at(1), &mut callbacks).unwrap();
        assert_eq!(callbacks.commits, 1);
        assert!(!pacer.has_pending());
    }
}

#[test]
fn finished_presentation_closes_an_incomplete_text_tail() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"body \xe2\x82");
    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    assert!(pacer.has_pending());
    assert!(pacer.defer_finish(finished(assistant_turn())));
    pacer.tick(at(1), &mut capture).unwrap();
    assert_eq!(capture.finished.len(), 1);
    assert!(!pacer.has_pending());
    assert!(std::str::from_utf8(&capture.emitted).is_ok());
    pacer.tick(at(2), &mut capture).unwrap();
    assert_eq!(capture.finished.len(), 1);
}

#[test]
fn defer_finish_defers_and_fires_when_buffer_drains() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"hi");
    assert!(pacer.defer_finish(finished(assistant_turn())));

    pacer.tick(Duration::ZERO, &mut capture).unwrap();

    assert_eq!(capture.emitted, b"hi");
    assert_eq!(capture.finished.len(), 1);
    assert!(pacer.deferred_turn.is_none());
}

#[test]
fn defer_finish_carries_summary_only_after_pending_text_drains() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"hi");
    let mut completion = finished(assistant_turn());
    completion.summary = Some(TurnSummary {
        thinking: Duration::from_secs(15),
        duration: Duration::from_secs(130),
        tokens: TurnTokens {
            input: TokenCount::Estimated(10_000),
            output: TokenCount::Estimated(5_000),
        },
        ..TurnSummary::default()
    });
    assert!(pacer.defer_finish(completion));

    pacer.tick(Duration::ZERO, &mut capture).unwrap();

    assert_eq!(capture.emitted, b"hi");
    assert_eq!(capture.finished.len(), 1);
    let summary = capture.finished[0].summary.as_ref().unwrap();
    assert_eq!(summary.tokens.output.value(), 5_000);
    assert_eq!(summary.duration, Duration::from_secs(130));
}

#[test]
fn presentation_boundary_emits_text_before_deferred_finish() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"tail");
    let mut completion = finished(assistant_turn());
    completion.summary = Some(TurnSummary {
        duration: Duration::from_secs(2),
        thinking: Duration::from_secs(1),
        tokens: TurnTokens {
            output: TokenCount::Estimated(3),
            ..TurnTokens::default()
        },
        ..TurnSummary::default()
    });
    completion.terminal_outcome = Some(TurnPresentationOutcome::Completed);
    assert!(pacer.defer_finish(completion));

    pacer.flush_presentation_at_boundary(at(50), &mut capture).unwrap();

    assert_eq!(capture.emitted, b"tail");
    assert_eq!(capture.finished.len(), 1);
    assert_eq!(capture.finished[0].summary.as_ref().unwrap().tokens.output.value(), 3);
    assert!(!pacer.has_pending());
}

fn summary_with_tokens(input: u64, output: u64) -> TurnSummary {
    TurnSummary {
        duration: Duration::from_secs(2),
        thinking: Duration::from_secs(1),
        tokens: TurnTokens {
            input: TokenCount::Estimated(input),
            output: TokenCount::Estimated(output),
        },
        ..TurnSummary::default()
    }
}

fn pacer_with_deferred(completion: FinishedPrompt) -> AssistantPacer {
    let mut pacer = AssistantPacer::default();
    pacer.enqueue(b"tail");
    assert!(pacer.defer_finish(completion));
    pacer
}

#[test]
fn completed_assistant_summary_is_the_only_deferred_presentation_tail() {
    let summary = summary_with_tokens(50_000, 20_000);

    let mut eligible = finished(assistant_turn());
    eligible.summary = Some(summary);
    eligible.terminal_outcome = Some(TurnPresentationOutcome::Completed);
    let eligible_pacer = pacer_with_deferred(eligible);
    assert!(eligible_pacer.has_completed_assistant_presentation_tail());
    assert_eq!(
        eligible_pacer.completed_assistant_presentation_token_progress(),
        Some(summary.tokens)
    );

    let bytes_only = {
        let mut pacer = AssistantPacer::default();
        pacer.enqueue(b"error bytes");
        pacer
    };
    assert!(!bytes_only.has_completed_assistant_presentation_tail());

    let mut no_summary = finished(assistant_turn());
    no_summary.terminal_outcome = Some(TurnPresentationOutcome::Completed);
    assert!(!pacer_with_deferred(no_summary).has_completed_assistant_presentation_tail());

    let mut failed = finished(assistant_turn());
    failed.summary = Some(summary);
    failed.terminal_outcome = Some(TurnPresentationOutcome::Failed);
    assert!(!pacer_with_deferred(failed).has_completed_assistant_presentation_tail());

    let mut other_kind = finished(interrupted_turn());
    other_kind.summary = Some(summary);
    other_kind.terminal_outcome = Some(TurnPresentationOutcome::Completed);
    assert!(!pacer_with_deferred(other_kind).has_completed_assistant_presentation_tail());

    let mut compacted = finished(compacted_turn());
    compacted.summary = Some(summary);
    compacted.terminal_outcome = Some(TurnPresentationOutcome::Completed);
    assert!(!pacer_with_deferred(compacted).has_completed_assistant_presentation_tail());

    let mut interrupted = finished(assistant_turn());
    interrupted.summary = Some(summary);
    interrupted.terminal_outcome = Some(TurnPresentationOutcome::Interrupted);
    assert!(!pacer_with_deferred(interrupted).has_completed_assistant_presentation_tail());
}

#[test]
fn clear_drops_pending_and_the_deferred_turn() {
    let mut pacer = AssistantPacer::default();
    pacer.enqueue(b"lots of text");
    assert!(pacer.defer_finish(finished(assistant_turn())));
    assert!(pacer.has_pending());

    pacer.clear();

    assert!(!pacer.has_pending());
    assert!(pacer.deferred_turn.is_none());
}

struct VisualCapture {
    outcome: DeferredFinishCommit,
    calls: usize,
}

impl DeferredPresentationCallbacks for VisualCapture {
    type Error = Infallible;

    fn append_history(&mut self, _: &FinishedPrompt) -> Result<DeferredFinishCommit, Self::Error> {
        self.calls += 1;
        Ok(self.outcome)
    }
}

#[test]
fn visual_epoch_discard_retains_uncommitted_finish_and_drops_committed_presentation() {
    let mut pacer = AssistantPacer::default();
    pacer.enqueue(b"stale presentation");
    assert!(pacer.defer_finish(finished(assistant_turn())));
    let mut capture = VisualCapture {
        outcome: DeferredFinishCommit::Uncommitted,
        calls: 0,
    };

    assert!(
        !pacer
            .discard_deferred_presentation_for_visual_epoch(&mut capture)
            .unwrap()
    );
    assert!(pacer.has_pending());
    assert_eq!(capture.calls, 1);

    capture.outcome = DeferredFinishCommit::Committed;
    assert!(
        pacer
            .discard_deferred_presentation_for_visual_epoch(&mut capture)
            .unwrap()
    );
    assert!(!pacer.has_pending());
    assert_eq!(capture.calls, 2);
}

#[test]
fn ansi_styled_block_emits_atomically() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"\x1b[1mhi\x1b[22m!");

    pacer.tick(Duration::ZERO, &mut capture).unwrap();

    assert_eq!(capture.emitted, b"\x1b[1mhi\x1b[22m!");
    assert!(pacer.pending.is_empty());
}

#[test]
fn incomplete_ansi_sequence_at_tail_is_held_until_completion_arrives() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"x\x1b[1");
    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    assert_eq!(capture.emitted, b"x");
    assert_eq!(pacer.pending, b"\x1b[1");

    pacer.enqueue(b"my");
    pacer.tick(at(100), &mut capture).unwrap();
    assert_eq!(capture.emitted, b"x\x1b[1my");
}

#[test]
fn builtin_inline_code_opens_have_the_same_length() {
    assert_eq!(
        trogonai_harness_text::theme::Theme::trogonai_dark()
            .inline_code_open
            .len(),
        trogonai_harness_text::theme::Theme::trogonai_light()
            .inline_code_open
            .len()
    );
}

#[test]
fn code_style_is_restored_across_rendered_blocks() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"\x1b[38;5;255mcode");
    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    pacer.enqueue(b"\x1b[39m done");
    pacer.tick(at(1), &mut capture).unwrap();

    assert!(
        capture
            .emitted
            .windows(b"code\x1b[0m\x1b[38;5;255m\x1b[39m done".len())
            .any(|window| window == b"code\x1b[0m\x1b[38;5;255m\x1b[39m done")
    );
}

#[test]
fn light_code_style_is_restored_across_rendered_blocks() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"\x1b[38;5;235mcode");
    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    pacer.enqueue(b"\x1b[39m done");
    pacer.tick(at(1), &mut capture).unwrap();

    assert!(
        capture
            .emitted
            .windows(b"code\x1b[0m\x1b[38;5;235m\x1b[39m done".len())
            .any(|window| window == b"code\x1b[0m\x1b[38;5;235m\x1b[39m done")
    );
}

#[test]
fn combined_truecolor_style_is_restored_across_rendered_blocks() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"\x1b[1;38;2;255;0;0mred");
    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    pacer.enqueue(b"\x1b[0m done");
    pacer.tick(at(1), &mut capture).unwrap();

    let restored = b"red\x1b[0m\x1b[1m\x1b[1;38;2;255;0;0m\x1b[0m done";
    assert!(capture.emitted.windows(restored.len()).any(|window| window == restored));
}

#[test]
fn theme_change_retints_active_code_before_the_next_block() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"\x1b[38;5;255mcode");
    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    let emitted_before_change = capture.emitted.len();

    let previous = trogonai_harness_text::theme::current();
    trogonai_harness_text::theme::activate(trogonai_harness_text::theme::Theme::trogonai_light());
    pacer.retheme_inline_code(true);
    pacer.enqueue(b"\x1b[39m");
    pacer.tick(at(1), &mut capture).unwrap();
    trogonai_harness_text::theme::activate(previous);

    let after_change = &capture.emitted[emitted_before_change..];
    assert!(
        after_change
            .windows(b"\x1b[0m\x1b[38;5;235m".len())
            .any(|window| window == b"\x1b[0m\x1b[38;5;235m")
    );
    assert!(
        !after_change
            .windows(b"\x1b[38;5;255m".len())
            .any(|window| window == b"\x1b[38;5;255m")
    );
}

#[test]
fn theme_change_retints_a_queued_inline_code_opener_before_it_is_emitted() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();
    pacer.enqueue(b"x\x1b[38;5;235mcode\x1b[39m");
    pacer.retheme_inline_code(false);
    pacer.tick(Duration::ZERO, &mut capture).unwrap();

    assert!(
        capture
            .emitted
            .windows(b"\x1b[38;5;255m".len())
            .any(|window| window == b"\x1b[38;5;255m")
    );
    assert!(
        !capture
            .emitted
            .windows(b"\x1b[38;5;235m".len())
            .any(|window| window == b"\x1b[38;5;235m")
    );
}

#[test]
fn tick_on_empty_pacer_without_deferred_finish_is_a_no_op() {
    let mut pacer = AssistantPacer::default();
    let mut capture = Capture::default();

    pacer.tick(Duration::ZERO, &mut capture).unwrap();
    pacer.tick(at(1_000), &mut capture).unwrap();

    assert!(capture.emitted.is_empty());
    assert!(capture.finished.is_empty());
}

struct FailingVisualAppend;

impl DeferredPresentationCallbacks for FailingVisualAppend {
    type Error = InjectedEmitFailure;

    fn append_history(&mut self, _: &FinishedPrompt) -> Result<DeferredFinishCommit, Self::Error> {
        Err(InjectedEmitFailure)
    }
}

#[test]
fn visual_epoch_append_error_retains_the_finish_and_pending_bytes() {
    let mut pacer = AssistantPacer::default();
    pacer.enqueue(b"stale presentation");
    assert!(pacer.defer_finish(finished(assistant_turn())));

    assert_eq!(
        pacer.discard_deferred_presentation_for_visual_epoch(&mut FailingVisualAppend),
        Err(InjectedEmitFailure)
    );
    assert_eq!(pacer.pending, b"stale presentation");
    assert!(pacer.deferred_turn.is_some());
}
