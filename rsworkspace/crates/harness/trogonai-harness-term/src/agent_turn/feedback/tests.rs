use std::time::{Duration, SystemTime};

use futures_util::FutureExt;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_render::transcript_blocks::{RawEntryClass, TranscriptEntry};
use trogonai_harness_types::{
    FinishedTool, RouteRecoveryKind, StartedTool, ToolActivityKind, ToolCallId, ToolName, ToolOutcome, ToolOutcomeKind,
    TurnId,
};

use super::*;

struct Fixture {
    rendering: RefCell<Rendering>,
    clock: FixedClock,
    cancel: CancelToken,
    mailbox: Arc<Mailbox>,
}

impl Fixture {
    fn new() -> Self {
        let mut rendering = Rendering::default();
        rendering.initialize(40, 100, "test").expect("rendering");
        let clock = FixedClock::new();
        rendering.begin_turn(TurnId::new(1), now(&clock));
        Self {
            rendering: RefCell::new(rendering),
            clock,
            cancel: CancelToken::new(),
            mailbox: Arc::default(),
        }
    }

    fn feedback(&self) -> TurnFeedback<'_> {
        TurnFeedback::new(
            &self.rendering,
            &self.clock,
            self.cancel.clone(),
            Arc::clone(&self.mailbox),
        )
    }

    fn notices(&self) -> Vec<(String, String)> {
        self.rendering
            .borrow()
            .transcript
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                TranscriptEntry::SemanticNotice { topic, body, .. } => Some((topic.clone(), body.clone())),
                _ => None,
            })
            .collect()
    }

    fn classes(&self) -> Vec<RawEntryClass> {
        self.rendering
            .borrow()
            .transcript
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                TranscriptEntry::RawBytes { class, .. } => Some(*class),
                _ => None,
            })
            .collect()
    }
}

fn ready<T>(future: impl Future<Output = T>) -> T {
    future.now_or_never().expect("feedback never waits")
}

fn id() -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("call").expect("call"))
}

fn diff() -> DiffEntryPayload {
    DiffEntryPayload {
        preview: b"  | 1 + added\n".to_vec(),
        additions: 1,
        deletions: 0,
        full: None,
    }
}

fn run_command(feedback: &TurnFeedback<'_>, on_started: impl FnOnce()) {
    feedback
        .push(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("workspace_execute").expect("tool"),
            activity_kind: ToolActivityKind::Command,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("start");
    on_started();
    feedback.ran_command(id());
    feedback
        .push(ToolLifecycleEvent::Terminal(FinishedTool {
            id: id(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Completed"),
            result: Some("command-output".to_owned()),
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("finish");
    ready(feedback.complete(id())).expect("complete");
}

#[test]
fn tool_feedback_arrives_in_the_order_the_turn_reports_it() {
    let fixture = Fixture::new();
    let feedback = fixture.feedback();

    run_command(&feedback, || {});
    ready(feedback.push_diff_block(&diff()));
    ready(feedback.push_interactive(&SemanticNotice::new("tool", NoticeTone::Warning, "careful")));
    ready(feedback.push_user_feedback("looks right"));
    ready(feedback.push_context("one rule"));
    ready(feedback.push_system("done"));

    let classes = fixture.classes();
    let output = classes.iter().position(|class| *class == RawEntryClass::CommandOutput);
    let diff = classes.iter().position(|class| *class == RawEntryClass::DiffBlock);
    assert!(output.expect("output") < diff.expect("diff"), "{classes:?}");
    let topics: Vec<_> = fixture.notices().into_iter().map(|(topic, _)| topic).collect();
    assert_eq!(topics, ["tool", "feedback", "context", "system"]);
}

#[test]
fn a_cancelled_turn_draws_no_further_feedback() {
    let fixture = Fixture::new();
    let feedback = fixture.feedback();
    let before = fixture.rendering.borrow().transcript.entries().len();
    fixture.cancel.cancel();

    feedback.assistant("late answer");
    feedback.operational("late note");
    ready(feedback.push_diff_block(&diff()));
    ready(feedback.push_interactive(&SemanticNotice::new("tool", NoticeTone::Warning, "late")));
    ready(feedback.push_system("late"));
    ready(feedback.push_http_error(HttpStatus::new(500), "late", None));
    ready(
        feedback.show(RouteRecoveryStatus::new(RouteRecoveryKind::ContentFilter {
            diagnostic: None,
        })),
    );
    ready(feedback.push_full_detail_record(SemanticNotice::new("network", NoticeTone::Neutral, "late")));

    let rendering = fixture.rendering.borrow();
    assert_eq!(rendering.transcript.entries().len(), before);
    assert_eq!(rendering.transcript.worker_status.projection(), None);
}

#[test]
fn an_http_failure_shows_its_masked_detail() {
    let fixture = Fixture::new();
    let feedback = fixture.feedback();

    ready(feedback.push_http_error(HttpStatus::new(401), "bad API_KEY=abcdefghijklmnop", None));
    ready(feedback.push_http_error(HttpStatus::new(503), "", None));

    let notices = fixture.notices();
    assert!(notices[0].1.starts_with("request failed: HTTP 401: bad"), "{notices:?}");
    assert!(!notices[0].1.contains("abcdefghijklmnop"));
    assert_eq!(notices[1].1, "request failed: HTTP 503");
}

#[test]
fn side_network_calls_are_recorded_once_beside_the_agent_records() {
    let fixture = Fixture::new();
    let feedback = fixture.feedback();
    let call = || {
        TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(7),
        )
    };

    feedback.mailbox().record(call().serving(ModelPurpose::Agent));
    feedback
        .mailbox()
        .record(call().serving(ModelPurpose::PermissionReview).asking("reviewer"));
    ready(feedback.push_full_detail_record(SemanticNotice::new("network", NoticeTone::Neutral, "agent call")));
    fixture.rendering.borrow_mut().end_turn(false);

    let bodies: Vec<_> = fixture.notices().into_iter().map(|(_, body)| body).collect();
    assert_eq!(bodies, ["permission_review · 7ms · model: reviewer", "agent call"]);
}

#[test]
fn live_output_is_visible_before_exit_and_the_final_result_does_not_open_a_second_block() {
    let fixture = Fixture::new();
    run_command(&fixture.feedback(), || {
        fixture
            .rendering
            .borrow_mut()
            .stream_command_output(&id(), trogonai_harness_tooling::Stream::Stdout, b"live output\n")
            .expect("stream");
        assert_eq!(
            fixture.rendering.borrow().transcript.open_command_output_lifecycle_id(),
            Some(&id())
        );
        assert!(fixture.classes().contains(&RawEntryClass::CommandOutput));
    });
    assert!(
        fixture
            .rendering
            .borrow()
            .transcript
            .open_command_output_lifecycle_id()
            .is_none()
    );
    assert_eq!(
        fixture
            .classes()
            .iter()
            .filter(|class| **class == RawEntryClass::CommandOutput)
            .count(),
        1
    );
}
