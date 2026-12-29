//! Human responses owned by the terminal's existing modal input and renderer.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use futures_channel::oneshot;
use trogonai_harness_agent::question_prompt::{
    Action as QuestionAction, Event as QuestionEvent, FreeformSlot, QuestionPrompt,
};
use trogonai_harness_agent::question_tool::{Answered, AskFailure, QuestionAsker};
use trogonai_harness_host::{CancelToken, Tracer};
use trogonai_harness_input::Action as InputAction;
use trogonai_harness_permissions::{
    Action, AmendmentPolicy, ApprovalPrompt, Event, OfferedAnswers, PermissionRequest, PromptAnswer,
};
use trogonai_harness_text::ProseDisplay;
use trogonai_harness_types::question::QuestionBatchEntry;
use trogonai_harness_types::{MenuStep, ToolCall};

#[derive(Default)]
pub(crate) struct State {
    pub approval: ApprovalPrompt<'static>,
    pub question: QuestionPrompt,
    approval_reply: Option<oneshot::Sender<PromptAnswer>>,
    question_reply: Option<oneshot::Sender<Answered>>,
    opened: u64,
}

pub(crate) struct Interaction {
    state: Mutex<State>,
    tracer: Arc<Tracer>,
    next_request: AtomicU64,
    redraw: AtomicBool,
}

impl Interaction {
    pub fn new(tracer: Arc<Tracer>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            tracer,
            next_request: AtomicU64::new(1),
            redraw: AtomicBool::new(false),
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("terminal interaction")
    }
    /// Whether a person is being asked something.
    pub fn waiting(&self) -> bool {
        let state = self.state();
        state.approval_reply.is_some() || state.question_reply.is_some()
    }
    pub fn take_redraw(&self) -> bool {
        self.redraw.swap(false, Ordering::SeqCst)
    }
    pub fn clear(&self) {
        self.close(&mut self.state());
    }
    fn close(&self, state: &mut State) {
        state.approval.clear(&self.tracer);
        state.question.discard(&self.tracer, "turn_closed");
        state.approval_reply.take();
        state.question_reply.take();
        self.redraw.store(true, Ordering::SeqCst);
    }

    /// Asks about `call`, showing the change it makes when it is about a file.
    pub async fn approve(
        &self,
        call: &ToolCall,
        file: Option<trogonai_harness_permissions::FileApprovalRequest>,
        cancel: &CancelToken,
    ) -> Option<PromptAnswer> {
        let request = match file {
            Some(file) => PermissionRequest::new(0, label(call)).ok()?.about_a_file(file).ok()?,
            None => described(call)?,
        };
        self.approve_request(request.confirming_only(), cancel, false).await
    }

    /// Asks `request` about one of the terminal's own calls, to be allowed only this once.
    pub async fn approve_once(&self, request: PermissionRequest, cancel: &CancelToken) -> Option<PromptAnswer> {
        self.approve_request(request.confirming_only(), cancel, false).await
    }

    /// Asks the question a child put, whose own turn may remember the answer.
    pub async fn approve_child(&self, request: PermissionRequest, cancel: &CancelToken) -> Option<PromptAnswer> {
        self.approve_request(request, cancel, true).await
    }

    async fn approve_request(
        &self,
        request: PermissionRequest,
        cancel: &CancelToken,
        remember: bool,
    ) -> Option<PromptAnswer> {
        if cancel.is_cancelled() {
            return None;
        }
        let request_id = loop {
            let current = self.next_request.load(Ordering::SeqCst);
            let next = current.checked_add(1)?;
            if self
                .next_request
                .compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break current;
            }
        };
        let request = request.numbered(request_id).without_amendment();
        let (sender, receiver) = oneshot::channel();
        let opened = {
            let mut state = self.state();
            if state.approval_reply.is_some() || state.question_reply.is_some() {
                return None;
            }
            state.approval.sync_request(&self.tracer, Some(request));
            state.approval.decision_mut().set_offered(if remember {
                OfferedAnswers::Every
            } else {
                OfferedAnswers::WithoutRemembering
            });
            state.approval_reply = Some(sender);
            state.opened = state.opened.wrapping_add(1);
            state.opened
        };
        self.redraw.store(true, Ordering::SeqCst);
        let _closing = Closing(self, opened);
        let cancelled = cancel.cancelled();
        futures_util::pin_mut!(receiver, cancelled);
        let answer = match futures_util::future::select(receiver, cancelled).await {
            futures_util::future::Either::Left((answer, _)) => answer.ok(),
            futures_util::future::Either::Right(_) => None,
        };
        answer.filter(|_| !cancel.is_cancelled())
    }

    pub fn approval_byte(&self, byte: u8) -> bool {
        let action = match byte {
            4 => return false,
            b'1' => Some(Action::Number(0)),
            b'2' => Some(Action::Number(1)),
            b'3' => Some(Action::Deny),
            b'\r' | b'\n' => Some(Action::Submit),
            3 => Some(Action::Deny),
            _ => None,
        };
        self.approval_action(action)
    }

    pub fn approval_input(&self, action: InputAction) -> bool {
        let action = match action {
            InputAction::RemappedByte(4) => return false,
            InputAction::Escape => Some(Action::Deny),
            InputAction::CursorLeft | InputAction::HistoryUp | InputAction::CursorUp => {
                Some(Action::MoveChoice(MenuStep::Previous))
            }
            InputAction::CursorRight | InputAction::HistoryDown | InputAction::CursorDown => {
                Some(Action::MoveChoice(MenuStep::Next))
            }
            InputAction::InsertNewline => Some(Action::Submit),
            _ => None,
        };
        self.approval_action(action)
    }

    fn approval_action(&self, action: Option<Action>) -> bool {
        let mut state = self.state();
        if state.approval_reply.is_none() {
            return false;
        }
        if let Some(action) = action {
            let event = state
                .approval
                .decision_mut()
                .apply(&self.tracer, action, AmendmentPolicy::Refused, Some(0));
            if let Event::Answered(answer) = event {
                if let Some(reply) = state.approval_reply.take() {
                    let _ = reply.send(answer);
                }
                state.approval.clear_after_accepted_submission(&self.tracer);
            }
            self.redraw.store(true, Ordering::SeqCst);
        }
        true
    }

    pub fn question_input(&self, input: InputAction, action: Option<QuestionAction>) -> bool {
        if input == InputAction::Escape {
            let mut state = self.state();
            if state.question_reply.is_none() {
                return false;
            }
            if state.question.freeform_draft_len() > 0 {
                state.question.clear_freeform_draft(&self.tracer, "escape_clear");
                self.redraw.store(true, Ordering::SeqCst);
                return true;
            }
            drop(state);
            return self.question_action(Some(QuestionAction::Cancel));
        }
        self.question_action(action)
    }

    pub fn question_action(&self, action: Option<QuestionAction>) -> bool {
        let mut state = self.state();
        if state.question_reply.is_none() {
            return false;
        }
        if let Some(action) = action {
            let answer = match state.question.apply_within(action, 4096) {
                QuestionEvent::AllDecided => Some(Answered::Given(
                    state
                        .question
                        .answers()
                        .unwrap_or_default()
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                )),
                QuestionEvent::Cancelled => Some(Answered::Declined),
                _ => None,
            };
            if let Some(answer) = answer {
                if let Some(reply) = state.question_reply.take() {
                    let _ = reply.send(answer);
                }
                state.question.reset_after_submission(&self.tracer);
            }
            self.redraw.store(true, Ordering::SeqCst);
        }
        true
    }
}

/// Takes a prompt down when whoever asked it stops waiting.
struct Closing<'a>(&'a Interaction, u64);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        if state.opened == self.1 {
            self.0.close(&mut state);
        }
    }
}

#[async_trait]
impl QuestionAsker for Interaction {
    async fn ask(&self, entries: &[QuestionBatchEntry]) -> Result<Answered, AskFailure> {
        let (sender, receiver) = oneshot::channel();
        let opened = {
            let mut state = self.state();
            if state.approval_reply.is_some() || state.question_reply.is_some() {
                return Err(AskFailure::Unreachable);
            }
            state.question.sync(&self.tracer, entries, FreeformSlot::Offered);
            state.question_reply = Some(sender);
            state.opened = state.opened.wrapping_add(1);
            state.opened
        };
        self.redraw.store(true, Ordering::SeqCst);
        let _closing = Closing(self, opened);
        receiver.await.map_err(|_| AskFailure::Interrupted)
    }
}

/// The line a question about `call` is asked under: its name and identity.
pub(crate) fn label(call: &ToolCall) -> String {
    format!("{} ({})", call.name, call.id)
}

/// The question about `call` when nothing knows more about it than its name
/// and what it was given: the arguments, masked for secrets and escaped.
pub(crate) fn described(call: &ToolCall) -> Option<PermissionRequest> {
    let preview = ProseDisplay::encode(&crate::rendering::feedback::redacted(&call.arguments_json), 4096).into_string();
    PermissionRequest::new(0, label(call))
        .ok()?
        .showing_arguments(preview)
        .ok()
}

#[cfg(test)]
mod tests;
