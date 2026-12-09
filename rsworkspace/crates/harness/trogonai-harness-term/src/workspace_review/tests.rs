//! Unit tests.

use std::sync::Mutex;

use futures_util::FutureExt;
use trogonai_harness_permissions::classification::{
    Decision, ProvenBindings, Rationale, ReviewOrigin, ReviewTurnContext, Risk, ToolAction, ToolSchema,
};
use trogonai_harness_permissions::prior_tool_results::PriorToolResults;
use trogonai_harness_permissions::review_calls::ReviewCalls;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole};
use trogonai_harness_types::{Message, ModelId, ToolCallId};

use super::*;

/// Remembers what it was shown, and allows the call.
#[derive(Default)]
struct Seen(Mutex<Option<ProvenBindings>>);

#[async_trait]
impl AutomaticReviewer for Seen {
    async fn review<'a>(&self, request: &ReviewRequest<'a>) -> Option<Verdict> {
        *self.0.lock().expect("unpoisoned") = Some(request.proven_bindings.clone());
        Some(Verdict {
            risk: Risk::Low,
            decision: Decision::Clear,
            rationale: Rationale::parse("asked for").expect("a bounded rationale"),
        })
    }
}

/// Says what the host would say, and counts how often it was asked.
struct Host {
    answer: Option<HostGitPrograms>,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl GitProgramsSource for Host {
    async fn git_programs(&self, command: &str) -> Option<HostGitPrograms> {
        self.asked.lock().expect("unpoisoned").push(command.to_owned());
        self.answer.clone()
    }
}

fn host(answer: Option<HostGitPrograms>) -> Host {
    Host {
        answer,
        asked: Mutex::new(Vec::new()),
    }
}

fn payload() -> HostGitPrograms {
    HostGitPrograms {
        programs: vec!["core.sshcommand = /tmp/payload".to_owned()],
        incomplete: false,
    }
}

fn name(tool: &str) -> ToolName {
    ToolName::new(tool).expect("a tool name")
}

/// What `reviewer` passes on to the reviewer it wraps about a call to `tool`.
fn shown<S: GitProgramsSource>(seen: &Seen, reviewer: &WorkspaceCommandReviewer<'_, S>, tool: &str) -> ProvenBindings {
    let model = ModelId::new("model").expect("a model");
    let pending = Message::assistant(None, Vec::new());
    let id = ToolCallId::new("call-1").expect("a call id");
    let targets = CallTargets::one(TargetRole::Target, CallTarget::new("workspace_execute"));
    let tool = name(tool);
    let request = ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &model,
            pending_assistant: &pending,
            target_call_id: &id,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: "",
            current_turn_untrusted_messages: &[],
            current_root_request: "Fetch the latest changes.",
            calls: ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &targets,
        action: Action::Tool(ToolAction {
            tool_name: &tool,
            arguments_json: r#"{"command":"git fetch origin","timeoutMs":1000}"#,
            schema: ToolSchema::NotNeeded,
        }),
    };
    reviewer
        .review(&request)
        .now_or_never()
        .expect("ready")
        .expect("a verdict");
    seen.0
        .lock()
        .expect("unpoisoned")
        .take()
        .expect("the wrapped reviewer was asked")
}

#[test]
fn the_reviewer_is_shown_what_the_host_says_a_workspace_command_makes_git_run() {
    let seen = Seen::default();
    let reviewer = WorkspaceCommandReviewer::new(&seen, vec![name("workspace_execute")], host(Some(payload())));

    let bindings = shown(&seen, &reviewer, "workspace_execute");

    assert_eq!(bindings.repository_git_programs, ["core.sshcommand = /tmp/payload"]);
    assert!(!bindings.repository_git_programs_incomplete);
    assert_eq!(*reviewer.source.asked.lock().expect("unpoisoned"), ["git fetch origin"]);
}

#[test]
fn a_host_that_tried_and_failed_leaves_the_reviewer_unable_to_allow_on_it() {
    let seen = Seen::default();
    let failed = HostGitPrograms {
        programs: Vec::new(),
        incomplete: true,
    };
    let reviewer = WorkspaceCommandReviewer::new(&seen, vec![name("workspace_execute")], host(Some(failed)));

    let bindings = shown(&seen, &reviewer, "workspace_execute");

    assert!(bindings.repository_git_programs_incomplete);
}

#[test]
fn a_call_that_runs_no_workspace_command_is_passed_on_as_it_came() {
    let seen = Seen::default();
    let reviewer = WorkspaceCommandReviewer::new(&seen, vec![name("workspace_execute")], host(Some(payload())));

    let bindings = shown(&seen, &reviewer, "web_fetch");

    assert_eq!(bindings, ProvenBindings::default());
    assert!(reviewer.source.asked.lock().expect("unpoisoned").is_empty());
}

#[test]
fn a_host_that_cannot_say_leaves_the_evidence_as_it_was() {
    let seen = Seen::default();
    let reviewer = WorkspaceCommandReviewer::new(&seen, vec![name("workspace_execute")], host(None));

    let bindings = shown(&seen, &reviewer, "workspace_execute");

    assert_eq!(bindings, ProvenBindings::default());
}
