use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestError {}

struct FakeApp {
    stream: StreamState,
    cancel_requested: bool,
    pause_requested: bool,
    connectivity_wait_active: bool,
    queued: usize,
    tool_status_count: usize,
    pacer_cleared: bool,
    sound_played: bool,
    notice: Option<SemanticNotice>,
    footer_requested: bool,
    approval_active: bool,
    question_active: bool,
    open_queue_review: bool,
    tracer: Tracer,
}

impl FakeApp {
    fn active() -> Self {
        Self {
            stream: StreamState {
                active: true,
                ..StreamState::default()
            },
            cancel_requested: false,
            pause_requested: false,
            connectivity_wait_active: false,
            queued: 0,
            tool_status_count: 0,
            pacer_cleared: false,
            sound_played: false,
            notice: None,
            footer_requested: false,
            approval_active: false,
            question_active: false,
            open_queue_review: false,
            tracer: Tracer::disabled(),
        }
    }
}

impl InterruptTarget for FakeApp {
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
        self.queued
    }

    fn request_cancel(&mut self) {
        self.cancel_requested = true;
    }

    fn request_cancel_opening_queue(&mut self) -> Result<bool, Self::Error> {
        self.request_cancel();
        Ok(self.open_queue_review)
    }

    fn is_connectivity_wait_active(&self) -> bool {
        self.connectivity_wait_active
    }

    fn request_recovery_pause(&mut self) {
        self.pause_requested = true;
    }

    fn active_tool_activity_count(&self) -> usize {
        self.tool_status_count
    }

    fn clear_pacer(&mut self) {
        self.pacer_cleared = true;
    }

    fn play_cancel_sound(&mut self) {
        self.sound_played = true;
    }

    fn write_domain_notice(&mut self, notice: SemanticNotice, persist: bool) -> Result<(), Self::Error> {
        assert!(persist);
        self.notice = Some(notice);
        Ok(())
    }

    fn request_footer(&mut self) {
        self.footer_requested = true;
    }

    fn approval_prompt_active(&self) -> bool {
        self.approval_active
    }

    fn question_prompt_active(&self) -> bool {
        self.question_active
    }
}

#[test]
fn cancellation_target_distinguishes_agent_turns_and_manual_compaction() {
    assert_eq!(
        cancellation_target(false, ContextCompactionStatus::Idle),
        CancellationTarget::None
    );
    assert_eq!(
        cancellation_target(true, ContextCompactionStatus::Idle),
        CancellationTarget::AgentTurn
    );
    assert_eq!(
        cancellation_target(false, ContextCompactionStatus::Queued),
        CancellationTarget::ContextCompaction
    );
    assert_eq!(
        cancellation_target(false, ContextCompactionStatus::Running),
        CancellationTarget::ContextCompaction
    );
    assert_eq!(
        cancellation_target(true, ContextCompactionStatus::Running),
        CancellationTarget::AgentTurn
    );
}

#[test]
fn interactive_connectivity_wait_maps_try_later_to_recovery_pause() {
    let mut app = FakeApp::active();
    app.connectivity_wait_active = true;
    assert!(pause_active_recovery(&mut app));
    assert!(app.pause_requested);

    app.pause_requested = false;
    app.connectivity_wait_active = false;
    assert!(!pause_active_recovery(&mut app));
    assert!(!app.pause_requested);
}

#[test]
fn a_second_cancel_is_ignored_once_the_worker_is_already_cancelled() {
    let mut app = FakeApp::active();
    app.cancel_requested = true;
    assert_eq!(cancel_active_operation(&mut app), Ok(()));
    assert!(!app.pacer_cleared);
    assert!(app.notice.is_none());
    assert!(app.stream.active);
}

#[test]
fn cancelling_a_text_stream_writes_the_cancelled_notice_and_clears_the_stream() {
    let mut app = FakeApp::active();
    assert_eq!(cancel_active_operation(&mut app), Ok(()));
    assert!(app.cancel_requested);
    assert!(app.pacer_cleared);
    assert!(app.sound_played);
    assert_eq!(
        app.notice,
        Some(interrupted_turn_notice(InterruptedTerminalReason::Cancelled))
    );
    assert!(!app.stream.active);
    assert!(app.footer_requested);
}

#[test]
fn a_running_tool_keeps_the_stream_unless_queue_review_opened() {
    let mut app = FakeApp::active();
    app.tool_status_count = 1;
    assert_eq!(cancel_active_operation(&mut app), Ok(()));
    assert!(app.cancel_requested);
    assert!(app.pacer_cleared);
    assert!(app.notice.is_none());
    assert!(app.stream.active);
    assert!(!app.footer_requested);

    let mut app = FakeApp::active();
    app.tool_status_count = 1;
    app.open_queue_review = true;
    assert_eq!(cancel_active_operation(&mut app), Ok(()));
    assert!(app.notice.is_none());
    assert!(!app.stream.active);
    assert!(app.footer_requested);
}
