use trogonai_harness_output::entry::EntryId;
use trogonai_harness_types::question::QuestionBatchEntry;
use trogonai_harness_types::{FinishedPrompt, SemanticNotice, ToolCallId, ToolName, TurnPresentationOutcome, UserTurn};

use super::*;

fn question(text: &str) -> QuestionBatchEntry {
    QuestionBatchEntry::new(text, Vec::new())
}

#[derive(Default)]
struct Surface {
    stream: StreamState,
    footer_requests: usize,
    modal_requests: usize,
    admission_depth: usize,
    fatal: bool,
    modal: ModalState,
    now: i64,
}

impl WorkerSurface for Surface {
    type Error = &'static str;

    fn stream_state(&mut self) -> &mut StreamState {
        &mut self.stream
    }

    fn now(&self) -> UnixMillis {
        UnixMillis::new(self.now)
    }

    fn begin_frame_admission_block(&mut self) {
        self.admission_depth += 1;
    }

    fn end_frame_admission_block(&mut self) {
        self.admission_depth -= 1;
    }

    fn request_footer(&mut self) {
        self.footer_requests += 1;
    }

    fn request_modal(&mut self) {
        self.modal_requests += 1;
    }

    fn sync_modals(
        &mut self,
        _worker: &StateSnapshot<'_>,
        _question: Option<PendingQuestionBatchSnapshot>,
    ) -> Result<ModalState, Self::Error> {
        Ok(self.modal)
    }

    fn mark_turn_finalization_delivery_failed(&mut self) {
        self.fatal = true;
    }
}

struct Handler {
    drain: VecDeque<AssistantTextDrainResult>,
    prompts: Vec<String>,
    text: Vec<String>,
    notices: Vec<String>,
    lifecycle: LifecycleSnapshot,
    lifecycle_records: Vec<ToolPresentationRecord>,
    lifecycle_events: Vec<ToolLifecycleEvent>,
    finished_batches: usize,
}

impl Default for Handler {
    fn default() -> Self {
        Self {
            drain: VecDeque::new(),
            prompts: Vec::new(),
            text: Vec::new(),
            notices: Vec::new(),
            lifecycle: LifecycleSnapshot {
                finalized_turn_watermark: None,
                active_tool_count: 0,
                focused_entry: None,
                focused_activity_kind: None,
                activity: trogonai_harness_output::tool_activity::ActivityProjection::None,
            },
            lifecycle_records: Vec::new(),
            lifecycle_events: Vec::new(),
            finished_batches: 0,
        }
    }
}

impl WorkerEventHandler for Handler {
    type Error = &'static str;
    type SkillBinding = SkillBinding;
    type SkillDisplaySpan = SkillDisplaySpan;
    type Table = TablePayload;
    type CodeBlock = CodeBlockPayload;
    type CommandStream = Stream;
    type Diff = DiffEntryPayload;
    type SessionGrant = SessionGrant;
    type LifecycleSnapshot = LifecycleSnapshot;
    type LifecycleRecord = ToolPresentationRecord;
    type LifecycleTransition = LifecycleTransition;

    fn lifecycle_snapshot(&self) -> Self::LifecycleSnapshot {
        self.lifecycle.clone()
    }

    fn lifecycle_record(&self, id: &ToolLifecycleId) -> Option<Self::LifecycleRecord> {
        self.lifecycle_records.iter().find(|record| record.id == *id).cloned()
    }

    fn apply_tool_lifecycle(&mut self, event: ToolLifecycleEvent) -> Result<Self::LifecycleTransition, Self::Error> {
        let previous_focused_entry = self.lifecycle.focused_entry;
        let applied_activity_kind = match &event {
            ToolLifecycleEvent::Provisional(started) => Some(started.activity_kind),
            ToolLifecycleEvent::AuthoritativeStarted(started) => Some(started.activity_kind),
            ToolLifecycleEvent::Progress { .. }
            | ToolLifecycleEvent::Terminal(_)
            | ToolLifecycleEvent::TurnFinished(_) => None,
        };
        if let Some(kind) = applied_activity_kind {
            self.lifecycle.focused_entry = Some(EntryId::new(1));
            self.lifecycle.focused_activity_kind = Some(kind);
            self.lifecycle.active_tool_count += 1;
        }
        self.lifecycle_events.push(event);
        Ok(LifecycleTransition {
            previous_focused_entry,
            snapshot: self.lifecycle.clone(),
            applied_activity_kind,
            terminal_record: None,
        })
    }

    fn finish_tool_lifecycle_batch(&mut self) -> Result<(), Self::Error> {
        self.finished_batches += 1;
        Ok(())
    }

    fn write_user_prompt(&mut self, prompt: UserTurn) -> Result<(), Self::Error> {
        self.prompts.push(prompt.text);
        Ok(())
    }

    fn append_text(&mut self, text: &str) -> Result<(), Self::Error> {
        self.text.push(text.to_owned());
        Ok(())
    }

    fn drain_assistant_text(&mut self) -> Result<AssistantTextDrainResult, Self::Error> {
        Ok(self.drain.pop_front().unwrap_or(AssistantTextDrainResult::Drained))
    }

    fn open_model_picker(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn semantic_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice.body);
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

    fn error_text(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice.body);
        Ok(())
    }
}

fn lifecycle_id(turn: u64, call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(turn), ToolCallId::new(call).expect("a valid call id"))
}

fn tool_start(turn: u64, call: &str) -> ToolLifecycleEvent {
    ToolLifecycleEvent::AuthoritativeStarted(trogonai_harness_types::StartedTool {
        id: lifecycle_id(turn, call),
        presentation_group: None,
        reconciles: None,
        tool_name: ToolName::new("read_file").expect("a valid tool name"),
        activity_kind: ToolActivityKind::Read,
        arguments_json: None,
        place_after_current_transcript: false,
        resolved_display_target: None,
    })
}

#[test]
fn a_blocked_prompt_is_retained_before_stream_reset_or_presentation() {
    let mut worker = WorkerRuntime::new();
    worker.push_event(WorkerEvent::BeginPrompt(Box::new(UserTurn::new("next"))));
    let mut surface = Surface {
        stream: StreamState {
            active: true,
            token_progress: trogonai_harness_types::TurnTokens {
                input: trogonai_harness_types::TokenCount::Exact(10),
                output: trogonai_harness_types::TokenCount::Exact(20),
            },
            ..StreamState::default()
        },
        now: 50,
        ..Surface::default()
    };
    let mut handler = Handler {
        drain: [AssistantTextDrainResult::Blocked].into(),
        ..Handler::default()
    };

    Runtime::tick(&mut worker, &mut surface, &mut handler).expect("retention is not failure");

    assert!(handler.prompts.is_empty());
    assert_eq!(surface.stream.token_progress.input.value(), 10);
    assert_eq!(worker.pending_event_count(), 1);
    assert_eq!(surface.admission_depth, 0);
    assert_eq!(handler.finished_batches, 1);
}

#[test]
fn a_later_prompt_fences_the_cancelled_prefix_and_keeps_the_next_turn_live() {
    let mut worker = WorkerRuntime::new();
    worker.begin_processing(&trogonai_harness_host::trace::Tracer::disabled());
    worker.push_event(WorkerEvent::AssistantPresentation(Box::new(PresentationEvent::Text(
        "late".to_owned(),
    ))));
    worker.push_event(WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::TurnFinished(
        trogonai_harness_types::TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Interrupted,
        },
    ))));
    worker.push_event(WorkerEvent::BeginPrompt(Box::new(UserTurn::new("next"))));
    worker.push_event(WorkerEvent::AssistantPresentation(Box::new(PresentationEvent::Text(
        "live".to_owned(),
    ))));
    let mut surface = Surface {
        now: 100,
        ..Surface::default()
    };
    let mut handler = Handler::default();

    Runtime::tick(&mut worker, &mut surface, &mut handler).expect("the batch reduces");

    assert_eq!(handler.prompts, ["next"]);
    assert_eq!(handler.text, ["live"]);
    assert!(surface.stream.active);
}

#[test]
fn tool_start_drains_first_and_updates_the_stream_activity() {
    let mut worker = WorkerRuntime::new();
    worker.push_event(WorkerEvent::ToolLifecycle(Box::new(tool_start(1, "call"))));
    let mut surface = Surface::default();
    let mut handler = Handler::default();

    Runtime::tick(&mut worker, &mut surface, &mut handler).expect("the start reduces");

    assert_eq!(handler.lifecycle_events.len(), 1);
    assert_eq!(surface.stream.chunks, 1);
    assert_eq!(surface.stream.activity.of(ToolActivityKind::Read), 1);
    assert_eq!(surface.stream.last_activity_kind, Some(ToolActivityKind::Read));
    assert_eq!(surface.footer_requests, 1);
}

#[test]
fn fatal_finalization_refuses_tick_before_background_or_event_work() {
    let tracer = trogonai_harness_host::trace::Tracer::disabled();
    let mut worker = WorkerRuntime::new();
    worker.latch_finalization_failure(
        crate::worker_state::FinalizationFailure {
            turn_id: TurnId::new(31),
            outcome: TurnPresentationOutcome::Failed,
        },
        &tracer,
    );
    worker.push_event(WorkerEvent::AssistantPresentation(Box::new(PresentationEvent::Text(
        "pending".to_owned(),
    ))));
    let mut surface = Surface::default();
    let mut handler = Handler::default();

    let error = Runtime::tick(&mut worker, &mut surface, &mut handler).expect_err("fatal admission closes the tick");

    assert!(matches!(error, WorkerSurfaceError::TurnFinalizationDeliveryFailed));
    assert!(surface.fatal);
    assert_eq!(worker.pending_event_count(), 1);
    assert!(handler.text.is_empty());
}

fn permission(id: u64) -> PermissionRequest {
    PermissionRequest::new(id, "write to a file").expect("a label a prompt can carry")
}

fn batch(source: QuestionPromptSource) -> PendingQuestionBatchSnapshot {
    PendingQuestionBatchSnapshot::new(vec![question("which one?")]).asked_by(source)
}

#[test]
fn an_approval_opened_by_the_frame_path_alerts_once_and_the_later_tick_stays_quiet() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    let turn = Some(TurnId::new(73));

    let frame = sync_approval_prompt(&mut prompt, &tracer, Some(permission(1)), turn);
    let tick = sync_approval_prompt(&mut prompt, &tracer, Some(permission(1)), turn);
    let replaced = sync_approval_prompt(&mut prompt, &tracer, Some(permission(2)), turn);

    assert_eq!(
        frame.alert,
        Some(AttentionAlert {
            turn: TurnId::new(73),
            kind: AttentionKind::Permission,
        })
    );
    assert_eq!(tick.alert, None);
    assert_eq!(replaced.alert, None);
}

#[test]
fn an_approval_that_closes_and_reopens_alerts_again() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();

    sync_approval_prompt(&mut prompt, &tracer, Some(permission(1)), None);
    let closed = sync_approval_prompt(&mut prompt, &tracer, None, None);
    let reopened = sync_approval_prompt(&mut prompt, &tracer, Some(permission(2)), None);

    assert_eq!(closed.alert, None);
    assert!(closed.visibility_changed);
    assert_eq!(reopened.alert.map(|alert| alert.kind), Some(AttentionKind::Permission));
}

#[test]
fn a_question_alert_follows_its_source_and_fires_only_for_the_opening_sync() {
    let tracer = Tracer::disabled();
    let cases = [
        (QuestionPromptSource::AgentQuestion, AttentionKind::Question),
        (QuestionPromptSource::McpElicitation, AttentionKind::Question),
        (QuestionPromptSource::RouteRecovery, AttentionKind::RouteRecovery),
    ];
    for (source, kind) in cases {
        let mut prompt = QuestionPrompt::default();
        let turn = Some(TurnId::new(81));

        let frame = sync_question_prompt(&mut prompt, &tracer, Some(batch(source)), turn);
        let tick = sync_question_prompt(&mut prompt, &tracer, Some(batch(source)), turn);

        assert_eq!(
            frame.alert,
            Some(AttentionAlert {
                turn: TurnId::new(81),
                kind,
            })
        );
        assert_eq!(tick.alert, None);
    }
}

#[test]
fn a_withdrawn_question_changes_visibility_without_alerting() {
    let tracer = Tracer::disabled();
    let mut prompt = QuestionPrompt::default();
    sync_question_prompt(
        &mut prompt,
        &tracer,
        Some(batch(QuestionPromptSource::AgentQuestion)),
        None,
    );

    let withdrawn = sync_question_prompt(&mut prompt, &tracer, None, None);

    assert!(withdrawn.visibility_changed);
    assert_eq!(withdrawn.alert, None);
}
