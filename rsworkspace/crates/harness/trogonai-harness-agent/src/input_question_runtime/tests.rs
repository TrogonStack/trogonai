use trogonai_harness_host::Tracer;
use trogonai_harness_types::lifecycle::StreamState;
use trogonai_harness_types::question::{QuestionBatchEntry, QuestionOption};

use super::*;
use crate::question_prompt::FreeformSlot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestError {}

struct FakeTarget {
    prompt: QuestionPrompt,
    source: QuestionPromptSource,
    stream: StreamState,
    tracer: Tracer,
    cancel_requested: bool,
    queue_open_requested: bool,
    pacer_cleared: bool,
    submitted: Option<Option<Vec<String>>>,
    resolution: Option<(String, bool)>,
    vertical_reset: bool,
    rejection_cleared: bool,
    escape_disarmed: bool,
    redraws: usize,
    vertical_move_result: bool,
}

impl FakeTarget {
    fn new() -> Self {
        Self {
            prompt: QuestionPrompt::new(),
            source: QuestionPromptSource::AgentQuestion,
            stream: StreamState {
                active: true,
                ..StreamState::default()
            },
            tracer: Tracer::disabled(),
            cancel_requested: false,
            queue_open_requested: false,
            pacer_cleared: false,
            submitted: None,
            resolution: None,
            vertical_reset: false,
            rejection_cleared: false,
            escape_disarmed: false,
            redraws: 0,
            vertical_move_result: false,
        }
    }

    fn sync(&mut self, questions: &[&str]) {
        let entries: Vec<_> = questions
            .iter()
            .map(|question| {
                QuestionBatchEntry::new(
                    *question,
                    vec![QuestionOption::new("First"), QuestionOption::new("Second")],
                )
            })
            .collect();
        self.prompt.sync(&self.tracer, &entries, FreeformSlot::Offered);
    }
}

impl InterruptTarget for FakeTarget {
    type Error = TestError;

    fn tracer(&self) -> &Tracer {
        &self.tracer
    }

    fn stream(&self) -> &StreamState {
        &self.stream
    }

    fn clear_stream(&mut self) {
        self.stream = StreamState::default();
    }

    fn is_cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    fn queued_prompt_count(&self) -> usize {
        0
    }

    fn request_cancel(&mut self) {
        self.cancel_requested = true;
    }

    fn request_cancel_opening_queue(&mut self) -> Result<bool, Self::Error> {
        self.queue_open_requested = true;
        self.request_cancel();
        Ok(false)
    }

    fn clear_pacer(&mut self) {
        self.pacer_cleared = true;
    }

    fn write_domain_notice(
        &mut self,
        _notice: trogonai_harness_types::SemanticNotice,
        _persist: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn request_footer(&mut self) {}

    fn approval_prompt_active(&self) -> bool {
        false
    }

    fn question_prompt_active(&self) -> bool {
        self.prompt.is_active()
    }
}

impl QuestionTarget for FakeTarget {
    fn question_prompt(&self) -> &QuestionPrompt {
        &self.prompt
    }

    fn question_prompt_mut(&mut self) -> &mut QuestionPrompt {
        &mut self.prompt
    }

    fn discard_question_prompt(&mut self, reason: &str) {
        self.prompt.discard(&self.tracer, reason);
    }

    fn reset_question_prompt_after_submission(&mut self) {
        self.prompt.reset_after_submission(&self.tracer);
    }

    fn pending_question_batch_source(&self) -> QuestionPromptSource {
        self.source
    }

    fn submit_question_batch_answer(&mut self, answers: Option<Vec<String>>) -> Result<(), Self::Error> {
        self.submitted = Some(answers);
        Ok(())
    }

    fn compose_question_resolutions(&self, cancelled: bool) -> Result<String, Self::Error> {
        Ok(if cancelled {
            "cancelled resolution"
        } else {
            "answered resolution"
        }
        .to_owned())
    }

    fn append_question_resolution(&mut self, body: &str, cancelled: bool) -> Result<(), Self::Error> {
        self.resolution = Some((body.to_owned(), cancelled));
        Ok(())
    }

    fn move_freeform_cursor_vertical(&mut self, _direction: FreeformVerticalDirection) -> bool {
        self.vertical_move_result
    }

    fn reset_vertical_navigation(&mut self) {
        self.vertical_reset = true;
    }

    fn clear_input_limit_rejection(&mut self) {
        self.rejection_cleared = true;
    }

    fn disarm_escape_clear(&mut self) {
        self.escape_disarmed = true;
    }

    fn request_question_redraw(&mut self) {
        self.redraws += 1;
    }
}

#[test]
fn submit_routes_answers_in_entry_order_and_closes_the_prompt() {
    let mut target = FakeTarget::new();
    target.sync(&["First?", "Second?"]);
    assert_eq!(handle_question_action(&mut target, QuestionAction::Submit), Ok(true));
    target.prompt.move_choice(ChoiceDirection::Next);
    assert_eq!(handle_question_action(&mut target, QuestionAction::Submit), Ok(true));

    assert_eq!(
        target.submitted,
        Some(Some(vec!["First".to_owned(), "Second".to_owned()]))
    );
    assert_eq!(target.resolution, Some(("answered resolution".to_owned(), false)));
    assert!(!target.prompt.is_active());
    assert!(target.rejection_cleared);
}

#[test]
fn route_recovery_cancel_stays_local_and_closes_the_stream() {
    let mut target = FakeTarget::new();
    target.source = QuestionPromptSource::RouteRecovery;
    target.sync(&["Retry?"]);

    assert_eq!(cancel_question_prompt(&mut target), Ok(()));

    assert!(!target.queue_open_requested);
    assert!(!target.cancel_requested);
    assert!(target.pacer_cleared);
    assert_eq!(target.submitted, Some(None));
    assert_eq!(target.resolution, None);
    assert!(!target.prompt.is_active());
    assert!(!target.stream.active);
    assert!(target.escape_disarmed);
    assert_eq!(target.redraws, 1);
}

#[test]
fn cancelling_an_agent_question_does_not_open_queue_review() {
    let mut target = FakeTarget::new();
    target.sync(&["Proceed?"]);

    assert_eq!(cancel_question_prompt(&mut target), Ok(()));

    assert!(target.cancel_requested);
    assert!(!target.queue_open_requested);
    assert_eq!(target.submitted, Some(None));
    assert_eq!(target.resolution, Some(("cancelled resolution".to_owned(), true)));
}

#[test]
fn escape_routing_prefers_typed_actions_then_routes_navigation() {
    let mut target = FakeTarget::new();
    target.sync(&["First?", "Second?"]);

    assert_eq!(
        route_question_escape_action(
            &mut target,
            InputAction::CursorDown,
            Some(QuestionAction::MoveChoice(ChoiceDirection::Next)),
        ),
        Ok(())
    );
    assert_eq!(target.prompt.selected_label(), Some("Second"));
    assert_eq!(target.redraws, 1);

    assert_eq!(
        route_question_escape_action(&mut target, InputAction::CursorLeft, None),
        Ok(())
    );
    assert_eq!(target.redraws, 1);

    assert_eq!(handle_question_action(&mut target, QuestionAction::Submit), Ok(true));
    assert_eq!(
        route_question_escape_action(&mut target, InputAction::CursorLeft, None),
        Ok(())
    );
    assert_eq!(target.prompt.projection().expect("the prompt remains active").index, 0);
    assert!(target.vertical_reset);
    assert!(target.rejection_cleared);
}

#[test]
fn bounded_insert_reports_limit_exceeded_without_partial_input() {
    let mut target = FakeTarget::new();
    target.sync(&["Answer?"]);
    target.prompt.move_choice(ChoiceDirection::Previous);
    let typed = crate::question_prompt::TypedCharacter::new('x').expect("a printable ASCII character");

    assert_eq!(
        handle_question_action_bounded(&mut target, QuestionAction::Insert(typed), 0),
        Ok(QuestionActionResult::LimitExceeded)
    );
    assert_eq!(
        target
            .prompt
            .freeform_cursor_view()
            .expect("freeform stays selected")
            .text,
        ""
    );
}
