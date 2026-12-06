use std::collections::VecDeque;

use futures_executor::block_on;
use trogonai_harness_host::Tracer;
use trogonai_harness_permissions::approval::{AmendmentPolicy, DraftEdit};
use trogonai_harness_permissions::{
    ConfirmedDecision, DisplayIdentity, PermissionRequest, RuleIdentity, RuleKey, RuleKind, SetRule,
};
use trogonai_harness_text::{CursorMove, Deletion};

use super::*;

struct Handler {
    tracer: Tracer,
    prompt: ApprovalPrompt<'static>,
    frames: usize,
    vertical_resets: usize,
    limit_clears: usize,
    screen_clears: usize,
    wheel_state: Option<ApprovalWheelState>,
    scroll: i32,
    ready: bool,
    claim: bool,
    claim_releases: usize,
    worker_submission: PermissionSubmission,
    submitted: Vec<(u64, PromptResponse)>,
    rule_status: ApplyStatus,
    notices: Vec<SemanticNotice>,
    binding: Option<SubagentApprovalBinding>,
    resolutions: VecDeque<SubagentResolution>,
    resolved: Vec<(SubagentApprovalBinding, PromptResponse)>,
    presented: bool,
    projection_refreshes: usize,
    dismissed: bool,
    cancelled: bool,
    queued: usize,
    interrupt_traces: usize,
    queue_pauses: usize,
    stream: bool,
    pacer_clears: usize,
    stream_stops: usize,
    events: Vec<&'static str>,
}

impl Default for Handler {
    fn default() -> Self {
        Self {
            tracer: Tracer::disabled(),
            prompt: ApprovalPrompt::new(),
            frames: 0,
            vertical_resets: 0,
            limit_clears: 0,
            screen_clears: 0,
            wheel_state: None,
            scroll: 0,
            ready: true,
            claim: true,
            claim_releases: 0,
            worker_submission: PermissionSubmission::Accepted,
            submitted: Vec::new(),
            rule_status: ApplyStatus::Applied,
            notices: Vec::new(),
            binding: None,
            resolutions: VecDeque::new(),
            resolved: Vec::new(),
            presented: false,
            projection_refreshes: 0,
            dismissed: false,
            cancelled: false,
            queued: 0,
            interrupt_traces: 0,
            queue_pauses: 0,
            stream: false,
            pacer_clears: 0,
            stream_stops: 0,
            events: Vec::new(),
        }
    }
}

impl Handler {
    fn ask(&mut self, id: u64) {
        assert!(self.prompt.sync_request(
            &self.tracer,
            Some(PermissionRequest::new(id, "run command").expect("request")),
        ));
    }
}

impl ApprovalFrameRequester for Handler {
    fn request_approval_frame(&mut self) {
        self.frames += 1;
        self.events.push("frame");
    }
}

#[async_trait(?Send)]
impl ApprovalRuntimeHandler for Handler {
    type Error = ();

    fn approval_prompt(&self) -> &ApprovalPrompt<'_> {
        &self.prompt
    }

    fn apply_decision_action(&mut self, action: DecisionAction, max_len: Option<usize>) -> DecisionEvent {
        let policy = self.prompt.amendment_policy();
        self.prompt.decision_mut().apply(&self.tracer, action, policy, max_len)
    }

    fn clear_approval_prompt(&mut self, reason: &str) {
        self.prompt.clear_with_reason(&self.tracer, reason);
    }

    fn clear_approval_prompt_after_submission(&mut self) {
        self.prompt.clear_after_accepted_submission(&self.tracer);
    }

    fn reset_vertical_navigation(&mut self) {
        self.vertical_resets += 1;
    }

    fn clear_input_limit_rejection(&mut self) {
        self.limit_clears += 1;
        self.events.push("clear_limit");
    }

    fn clear_approval_screen(&mut self) {
        self.screen_clears += 1;
        self.events.push("clear_screen");
    }

    fn approval_wheel_state(&self) -> Option<ApprovalWheelState> {
        self.wheel_state
    }

    fn scroll_approval_document(&mut self, direction: MouseWheel) {
        self.scroll += match direction {
            MouseWheel::Up => 3,
            MouseWheel::Down => -3,
        };
    }

    fn file_approval_affirmative_ready(&self) -> bool {
        self.ready
    }

    fn before_approval_affirmative_claim(&mut self) {
        self.events.push("before_claim");
    }

    fn claim_approval_affirmative(&mut self) -> bool {
        self.events.push("claim");
        self.claim
    }

    fn release_approval_affirmative(&mut self) {
        self.claim_releases += 1;
        self.events.push("release");
    }

    fn submit_permission_response(&mut self, request_id: u64, response: PromptResponse) -> PermissionSubmission {
        self.events.push("submit");
        self.submitted.push((request_id, response));
        self.worker_submission
    }

    fn commit_rule_management(&mut self, _event: &ConfirmedRuleEvent) -> Result<ApplyStatus, Self::Error> {
        self.events.push("commit_rule");
        Ok(self.rule_status)
    }

    fn write_domain_notice(&mut self, notice: SemanticNotice, _persist: bool) -> Result<(), Self::Error> {
        self.notices.push(notice);
        self.events.push("notice");
        Ok(())
    }

    fn subagent_approval_binding(&self, prompt_id: u64) -> Option<SubagentApprovalBinding> {
        (prompt_id == 77).then(|| self.binding.clone()).flatten()
    }

    async fn resolve_subagent_approval(
        &mut self,
        binding: &SubagentApprovalBinding,
        response: PromptResponse,
    ) -> SubagentResolution {
        self.events.push("resolve_child");
        self.resolved.push((binding.clone(), response));
        self.resolutions.pop_front().unwrap_or(SubagentResolution::Failed)
    }

    fn mark_main_approval_presented(&mut self, presented: bool) {
        self.presented = presented;
    }

    fn refresh_subagent_manager_projection(&mut self) -> Result<(), Self::Error> {
        self.projection_refreshes += 1;
        self.events.push("refresh");
        Ok(())
    }

    fn dismiss_main_approval(&mut self) {
        self.dismissed = true;
    }

    fn is_cancel_requested(&self) -> bool {
        self.cancelled
    }

    fn queued_prompt_count(&self) -> usize {
        self.queued
    }

    fn trace_approval_interrupt_requested(&mut self) {
        self.interrupt_traces += 1;
    }

    fn pause_queue_after_modal_cancel(&mut self) -> Result<(), Self::Error> {
        self.queue_pauses += 1;
        self.events.push("pause_queue");
        Ok(())
    }

    fn cancel_approval_turn(&mut self) {
        self.cancelled = true;
        self.events.push("cancel_turn");
    }

    fn stream_active(&self) -> bool {
        self.stream
    }

    fn clear_pacer(&mut self) {
        self.pacer_clears += 1;
    }

    fn stop_stream(&mut self) {
        self.stream_stops += 1;
    }
}

fn rule_event() -> ConfirmedRuleEvent {
    ConfirmedRuleEvent::Set(SetRule {
        key: RuleKey::new(
            RuleKind::FileMutation,
            RuleIdentity::new(b"file_mutation\0note.txt").expect("identity"),
        ),
        display_identity: DisplayIdentity::new(b"note.txt").expect("display"),
        decision: ConfirmedDecision::Allow,
        expected_generation: None,
    })
}

#[test]
fn approval_input_requests_the_injected_active_surface() {
    let mut handler = Handler::default();
    request_active_surface_frame(&mut handler);
    assert_eq!(handler.frames, 1);
}

#[test]
fn decision_events_preserve_ignored_redraw_limit_and_submission_outcomes() {
    let mut handler = Handler::default();
    assert_eq!(
        block_on(ApprovalRuntime::handle_permission_action_bounded(
            &mut handler,
            DecisionAction::Tab,
            None,
        )),
        Ok(ApprovalInputOutcome::Ignored)
    );
    handler.ask(12);
    assert_eq!(
        block_on(ApprovalRuntime::handle_permission_action_bounded(
            &mut handler,
            DecisionAction::Tab,
            None,
        )),
        Ok(ApprovalInputOutcome::Consumed)
    );
    assert_eq!(
        block_on(ApprovalRuntime::handle_permission_action_bounded(
            &mut handler,
            DecisionAction::InsertAscii(b'x'),
            Some(0),
        )),
        Ok(ApprovalInputOutcome::LimitExceeded)
    );
    assert!(handler.prompt.is_active());
    assert_eq!(
        block_on(ApprovalRuntime::handle_permission_action(
            &mut handler,
            DecisionAction::Submit,
        )),
        Ok(true)
    );
    assert!(!handler.prompt.is_active());
    assert_eq!(handler.submitted[0].0, 12);
}

#[test]
fn escape_arrows_edit_an_active_amendment_and_otherwise_move_choices() {
    let mut handler = Handler::default();
    handler.ask(1);
    let policy = handler.prompt.amendment_policy();
    handler
        .prompt
        .decision_mut()
        .apply(&handler.tracer, DecisionAction::Tab, policy, None);
    handler.prompt.decision_mut().apply(
        &handler.tracer,
        DecisionAction::InsertAscii(b'a'),
        AmendmentPolicy::Allowed,
        None,
    );

    ApprovalRuntime::route_approval_escape_action(&mut handler, InputAction::CursorLeft, None);
    assert_eq!(handler.prompt.decision().button(), 0);
    assert_eq!(handler.prompt.decision().selected_note(), "a");
    ApprovalRuntime::route_approval_escape_action(
        &mut handler,
        InputAction::CursorLeft,
        Some(DraftEdit::Move(CursorMove::Left)),
    );
    ApprovalRuntime::route_approval_escape_action(
        &mut handler,
        InputAction::DeleteNext,
        Some(DraftEdit::Delete(Deletion::Forward)),
    );
    assert_eq!(handler.prompt.decision().selected_note(), "");
    assert_eq!(handler.vertical_resets, 3);
    assert_eq!(handler.limit_clears, 3);
}

#[test]
fn wheel_scrolls_only_the_matching_committed_overflowing_screen() {
    let mut handler = Handler {
        wheel_state: Some(ApprovalWheelState {
            request_id: 41,
            committed_request_id: 41,
            needs_screen: true,
            document_scrollable: true,
        }),
        ..Handler::default()
    };
    ApprovalRuntime::route_approval_escape_action(&mut handler, InputAction::MouseWheel(MouseWheel::Up), None);
    assert_eq!(handler.scroll, 3);
    assert_eq!(handler.frames, 1);

    handler.wheel_state = Some(ApprovalWheelState {
        document_scrollable: false,
        ..handler.wheel_state.expect("state")
    });
    ApprovalRuntime::route_approval_escape_action(&mut handler, InputAction::MouseWheel(MouseWheel::Down), None);
    assert_eq!(handler.scroll, 3);
    assert_eq!(handler.frames, 1);
}

#[test]
fn file_affirmative_waits_for_settled_geometry_and_the_resize_claim() {
    let mut handler = Handler::default();
    let request = PermissionRequest::new(9, "write file")
        .expect("request")
        .about_a_file(trogonai_harness_permissions::request::FileApprovalRequest::new(
            trogonai_harness_contracts::MutationOperation::Write,
            trogonai_harness_contracts::FileApprovalIntent::Mutation,
            trogonai_harness_text::FileChangePreview::new(
                trogonai_harness_text::PreviewPath::new("note.txt".to_owned(), 0, false).expect("path"),
                vec![trogonai_harness_text::PreviewRow::Addition {
                    new_line: Some(1),
                    text: "after".to_owned(),
                }],
                trogonai_harness_text::PreviewSummary {
                    additions: 1,
                    deletions: 0,
                    truncated: false,
                },
            )
            .expect("preview"),
            trogonai_harness_contracts::FileApprovalScope::WorkspaceFiles,
        ))
        .expect("file request");
    handler.prompt.sync_request(&handler.tracer, Some(request));
    handler.ready = false;
    block_on(ApprovalRuntime::handle_permission_action(
        &mut handler,
        DecisionAction::Submit,
    ))
    .expect("routing");
    assert!(handler.submitted.is_empty());
    assert!(handler.prompt.is_active());

    handler.ready = true;
    handler.claim = false;
    block_on(ApprovalRuntime::handle_permission_action(
        &mut handler,
        DecisionAction::Submit,
    ))
    .expect("routing");
    assert!(handler.submitted.is_empty());

    handler.claim = true;
    block_on(ApprovalRuntime::handle_permission_action(
        &mut handler,
        DecisionAction::Submit,
    ))
    .expect("routing");
    assert_eq!(handler.submitted.len(), 1);
    assert_eq!(handler.claim_releases, 1);
    assert_eq!(
        handler.events[handler.events.len() - 7..],
        [
            "before_claim",
            "claim",
            "submit",
            "release",
            "clear_screen",
            "clear_limit",
            "frame"
        ]
    );
}

#[test]
fn saved_rule_outcomes_clear_the_prompt_and_publish_exact_notices() {
    for (status, tone, body) in [
        (
            ApplyStatus::Applied,
            NoticeTone::Neutral,
            "saved-session permission rule updated",
        ),
        (
            ApplyStatus::Stale,
            NoticeTone::Warning,
            "saved-session permission rule changed before confirmation",
        ),
        (
            ApplyStatus::Full,
            NoticeTone::Warning,
            "saved-session permission rule capacity reached",
        ),
        (
            ApplyStatus::Invalid,
            NoticeTone::Error,
            "saved-session permission rule is invalid",
        ),
    ] {
        let mut handler = Handler {
            rule_status: status,
            ..Handler::default()
        };
        handler
            .prompt
            .sync_rule_management(
                &handler.tracer,
                PermissionRequest::new(4, "update rule")
                    .expect("request")
                    .confirming_only(),
                rule_event(),
            )
            .expect("rule prompt");
        block_on(ApprovalRuntime::handle_permission_action(
            &mut handler,
            DecisionAction::Submit,
        ))
        .expect("rule submission");
        assert!(!handler.prompt.is_active());
        assert_eq!(handler.notices[0].tone, tone);
        assert_eq!(handler.notices[0].body, body);
        assert_eq!(handler.frames, 1);
    }
}

#[test]
fn child_resolution_keeps_exact_identity_and_first_winner_behavior() {
    let binding = SubagentApprovalBinding {
        child_id: "child-1".to_owned(),
        approval_id: "approval-7".to_owned(),
    };
    for resolution in [
        SubagentResolution::Accepted,
        SubagentResolution::Rejected,
        SubagentResolution::Stale,
    ] {
        let mut handler = Handler {
            binding: Some(binding.clone()),
            resolutions: [resolution].into(),
            presented: true,
            ..Handler::default()
        };
        handler.ask(77);
        block_on(ApprovalRuntime::handle_permission_action(
            &mut handler,
            DecisionAction::Number(0),
        ))
        .expect("child resolution");
        assert_eq!(handler.resolved[0].0, binding);
        assert_eq!(handler.resolved[0].1.answer(), PromptAnswer::Once);
        assert!(!handler.prompt.is_active());
        assert!(!handler.presented);
        assert_eq!(
            handler.projection_refreshes,
            usize::from(resolution != SubagentResolution::Rejected)
        );
    }
}

#[test]
fn a_failed_child_commit_leaves_the_prompt_open_for_retry() {
    let mut handler = Handler {
        binding: Some(SubagentApprovalBinding {
            child_id: "child-1".to_owned(),
            approval_id: "approval-7".to_owned(),
        }),
        resolutions: [SubagentResolution::Failed].into(),
        presented: true,
        ..Handler::default()
    };
    handler.ask(77);
    block_on(ApprovalRuntime::handle_permission_action(
        &mut handler,
        DecisionAction::Number(2),
    ))
    .expect("child routing");
    assert!(handler.prompt.is_active());
    assert!(handler.presented);
    assert_eq!(handler.frames, 0);
}

#[test]
fn child_cancel_dismisses_without_cancelling_the_root_worker() {
    let mut handler = Handler {
        binding: Some(SubagentApprovalBinding {
            child_id: "child-1".to_owned(),
            approval_id: "approval-7".to_owned(),
        }),
        ..Handler::default()
    };
    handler.ask(77);
    ApprovalRuntime::cancel_approval_operation(&mut handler).expect("dismissal");
    assert!(handler.dismissed);
    assert!(!handler.cancelled);
    assert_eq!(handler.queue_pauses, 0);
    assert!(!handler.prompt.is_active());
}

#[test]
fn ordinary_cancel_pauses_queue_denies_the_turn_and_stops_one_live_stream() {
    let mut handler = Handler {
        stream: true,
        queued: 2,
        ..Handler::default()
    };
    handler.ask(8);
    ApprovalRuntime::cancel_approval_operation(&mut handler).expect("cancel");
    assert!(handler.cancelled);
    assert_eq!(handler.interrupt_traces, 1);
    assert_eq!(handler.queue_pauses, 1);
    assert_eq!(handler.pacer_clears, 1);
    assert_eq!(handler.stream_stops, 1);
    assert!(!handler.prompt.is_active());
    assert_eq!(
        handler.events,
        ["pause_queue", "cancel_turn", "clear_screen", "clear_limit", "frame"]
    );
}
