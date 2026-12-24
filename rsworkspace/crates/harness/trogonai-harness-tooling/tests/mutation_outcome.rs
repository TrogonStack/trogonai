#![allow(clippy::expect_used, clippy::panic)]

//! What a change to a file may do once the rules have had their say.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    DenialReason, FileMutationTool, PermissionAction, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError,
    ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::auto_review::AutomaticReviewer;
use trogonai_harness_permissions::classification::{
    Action, Decision, Rationale, ReviewOrigin, ReviewRequest, ReviewTurnContext, Risk, Verdict,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::command_admission::{PermissionOutcome, PermissionRequirement, ToolExecutionAuthority};
use trogonai_harness_tooling::{
    AutomaticReview, CallJudgement, CommandHost, FileMutationAdmission, FileMutationRequest, FileMutationVerdict,
    HostSandboxDefault, NoDynamicTools, Registry, ResolvedAdmission, admit_file_mutation, approved_change,
    file_mutation_outcome, prepare_file_mutation_call, prepared_file_mutation_outcome, settle_file_mutation,
};
use trogonai_harness_types::{Message, ModelId, SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

/// The tool whose calls are changes to a file.
struct Writing {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for Writing {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for Writing {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let text = |field: &str| {
            arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{field} is required")))
        };
        Ok(MutationInput::Write {
            path: text("path")?,
            content: text("content")?,
        })
    }
}

/// A reviewer that always answers the same way, noting the change it was shown.
struct Answering {
    decision: Decision,
    shown: Mutex<Option<String>>,
}

#[async_trait]
impl AutomaticReviewer for Answering {
    async fn review<'a>(&self, request: &ReviewRequest<'a>) -> Option<Verdict> {
        if let Action::FileMutation(action) = &request.action {
            *self.shown.lock().expect("the note is never poisoned") = Some(format!(
                "{} {:?} +{}",
                action.display_path,
                action.preimage,
                action.review.additions()
            ));
        }
        Some(Verdict {
            risk: Risk::Low,
            decision: self.decision,
            rationale: Rationale::parse("the person asked for the file").expect("a rationale"),
        })
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Writing {
            spec: ToolSpec {
                name: ToolName::new("write_file").expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::Irreversible,
                permission_target: PermissionTarget::PathCreateParent,
                permission_category: None,
            },
        }) as Arc<dyn Tool>)
        .expect("a distinct name");
    registry
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/ws").expect("an absolute root")
}

fn writing(path: &str, content: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new("write_file").expect("a static tool name"),
        serde_json::json!({ "path": path, "content": content }).to_string(),
    )
}

/// Everything one change is judged against.
struct Setup {
    files: MemoryFileSystem,
    rules: PermissionRuleSet,
    grants: SessionGrants,
    mode: PermissionMode,
    reviewer: Option<Decision>,
    reviewable_turn: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            files: MemoryFileSystem::new().with_file("/ws/note.txt", "before\n"),
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            mode: PermissionMode::Ask,
            reviewer: None,
            reviewable_turn: true,
        }
    }
}

impl Setup {
    fn holding(mut self, path: &str, content: &str) -> Self {
        self.files = self.files.with_file(path, content);
        self
    }

    fn ruled(mut self, permission: &str, pattern: &str, action: PermissionAction) -> Self {
        self.rules = PermissionRuleSet::new(vec![PermissionRule::new(permission, pattern, action)]);
        self
    }

    const fn in_mode(mut self, mode: PermissionMode) -> Self {
        self.mode = mode;
        self
    }

    fn unattended(mut self) -> Self {
        self.mode = PermissionMode::Auto;
        self
    }

    fn reviewed_as(mut self, decision: Decision) -> Self {
        self.reviewer = Some(decision);
        self.mode = PermissionMode::Auto;
        self
    }

    const fn with_no_turn_to_describe(mut self) -> Self {
        self.reviewable_turn = false;
        self
    }

    fn request<'a>(&'a self, root: &'a WorkspaceRoot) -> FileMutationRequest<'a> {
        FileMutationRequest {
            root,
            mode: self.mode,
            rules: &self.rules,
            session_grants: &self.grants,
            local_grants: &self.grants,
            can_prompt: true,
            session_state: None,
            prepare_permission_identity: false,
        }
    }
}

/// What one change came back as, kept apart from the file it borrows.
#[derive(Debug, PartialEq, Eq)]
enum Settled {
    Allowed {
        reviewed: bool,
    },
    Refused {
        denial: DenialReason,
        requirement: Option<PermissionRequirement>,
        reviewed: bool,
    },
}

/// Both halves of one judgement: what was left for a person, and what the
/// change is refused or admitted as when nobody can be asked.
#[derive(Debug, PartialEq, Eq)]
struct Judged {
    prompted: bool,
    outcome: Settled,
}

fn summarize(outcome: &PermissionOutcome<'_>) -> Settled {
    match outcome {
        PermissionOutcome::Admitted {
            authority, auto_review, ..
        } => {
            assert!(
                matches!(authority, ToolExecutionAuthority::FileMutation(_)),
                "a change to a file is admitted as one"
            );
            Settled::Allowed {
                reviewed: auto_review.is_some(),
            }
        }
        PermissionOutcome::Refused {
            denial,
            requirement,
            auto_review,
            ..
        } => Settled::Refused {
            denial: *denial,
            requirement: *requirement,
            reviewed: auto_review.is_some(),
        },
    }
}

/// Judges one change, reporting what `settle_file_mutation` left open and what
/// `file_mutation_outcome` then makes of it.
fn judge(setup: &Setup, call: &ToolCall) -> Judged {
    judge_showing(setup, call).0
}

/// Judges one change, also reporting what the reviewer was shown, if asked.
fn judge_showing(setup: &Setup, call: &ToolCall) -> (Judged, Option<String>) {
    let registry = registry();
    let root = root();
    let request = setup.request(&root);
    let prepared = block_on(prepare_file_mutation_call(
        &registry,
        &FileTargetPreparer::new(Arc::new(setup.files.clone())),
        &root,
        call,
    ))
    .expect("the call is a change to a file");

    let change;
    let preflight = match admit_file_mutation(call, prepared, &request).expect("an admissible call") {
        FileMutationAdmission::Decided(preflight) => preflight,
        FileMutationAdmission::Pending(pending) => {
            change = block_on(approved_change(&setup.files, pending.input(), pending.policy_targets()))
                .expect("the file can be read");
            pending.settle(&change, &request).expect("the change can be shown")
        }
    };

    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(setup.files.clone())));
    let resolver = PathResolver::new(Arc::new(setup.files.clone()));
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(setup.files.clone()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: setup.mode,
        workspace_roots: vec![PathBuf::from("/ws")],
        home: None,
        tool_result_store: None,
    };
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &host,
        dynamic: &NoDynamicTools,
    };
    let tracer = Tracer::disabled();
    let answering = setup.reviewer.map(|decision| Answering {
        decision,
        shown: Mutex::new(None),
    });
    let review = AutomaticReview {
        reviewer: answering.as_ref().map(|value| value as &dyn AutomaticReviewer),
        tracer: &tracer,
    };
    let scope = AccessScope::primary_only(WorkspaceRoot::new("/ws").expect("an absolute root"));
    let admission = ResolvedAdmission {
        judgement: &judgement,
        rules: &setup.rules,
        scope: &scope,
        grants: &setup.grants,
        state: None,
        answered_now: None,
        review: &review,
        sandbox_default: HostSandboxDefault::None,
        mode: setup.mode,
    };
    let pending_assistant = Message::assistant(None, Vec::new());
    let model = ModelId::new("openai/gpt-5").expect("a static model");
    let id = ToolCallId::new("c1").expect("a static call id");
    let review_turn = setup.reviewable_turn.then_some(ReviewTurnContext {
        model: &model,
        pending_assistant: &pending_assistant,
        target_call_id: &id,
        origin: ReviewOrigin::Root,
        review_attempt_available: true,
        trusted_root_context: "",
        current_turn_untrusted_messages: &[],
        current_root_request: "Write the note.",
        calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
    });

    let verdict = block_on(settle_file_mutation(preflight, &admission, call, review_turn));
    let prompted = matches!(verdict, FileMutationVerdict::Prompt(_));
    let judged = Judged {
        prompted,
        outcome: summarize(&file_mutation_outcome(verdict)),
    };
    let shown = answering.and_then(|answering| answering.shown.into_inner().expect("the note is never poisoned"));
    (judged, shown)
}

fn refused(denial: DenialReason, requirement: Option<PermissionRequirement>) -> Judged {
    Judged {
        prompted: false,
        outcome: Settled::Refused {
            denial,
            requirement,
            reviewed: false,
        },
    }
}

#[test]
fn a_change_a_rule_refuses_is_the_whole_answer() {
    let setup = Setup::default().ruled("write_file", "note.txt", PermissionAction::Deny);

    let judged = judge(&setup, &writing("note.txt", "after\n"));

    assert_eq!(judged, refused(DenialReason::PolicyDenied, None));
}

#[test]
fn a_change_a_rule_allows_may_go_ahead_as_itself() {
    let setup = Setup::default().ruled("write_file", "**", PermissionAction::Allow);

    let judged = judge(&setup, &writing("note.txt", "after\n"));

    assert_eq!(
        judged,
        Judged {
            prompted: false,
            outcome: Settled::Allowed { reviewed: false },
        }
    );
}

#[test]
fn a_change_nobody_ruled_on_is_left_for_the_person_to_answer() {
    let setup = Setup::default();

    let judged = judge(&setup, &writing("note.txt", "after\n"));

    assert!(judged.prompted, "somebody has to answer for it");
    assert_eq!(
        judged.outcome,
        Settled::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ApprovalRequired),
            reviewed: false,
        }
    );
}

#[test]
fn a_change_the_user_asked_to_be_asked_about_says_the_rule_is_what_asks() {
    let setup = Setup::default().ruled("write_file", "note.txt", PermissionAction::Ask);

    let judged = judge(&setup, &writing("note.txt", "after\n"));

    assert!(judged.prompted, "the rule asks");
    assert_eq!(
        judged.outcome,
        Settled::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ConfiguredRule),
            reviewed: false,
        }
    );
}

#[test]
fn an_ordinary_write_needs_nobody_when_nobody_is_watching() {
    let setup = Setup::default().unattended();

    let judged = judge(&setup, &writing("note.txt", "after\n"));

    assert_eq!(
        judged,
        Judged {
            prompted: false,
            outcome: Settled::Allowed { reviewed: false },
        }
    );
}

#[test]
fn a_write_that_decides_what_runs_next_is_put_to_a_reviewer() {
    let setup = Setup::default()
        .holding("/ws/.git/hooks/pre-commit", "old\n")
        .reviewed_as(Decision::Clear);

    let judged = judge(&setup, &writing(".git/hooks/pre-commit", "new\n"));

    assert_eq!(
        judged,
        Judged {
            prompted: false,
            outcome: Settled::Allowed { reviewed: true },
        }
    );
}

#[test]
fn a_reviewer_is_shown_the_prepared_change_and_not_the_arguments() {
    let setup = Setup::default()
        .holding("/ws/.git/hooks/pre-commit", "old\n")
        .reviewed_as(Decision::Clear);

    let (_, shown) = judge_showing(&setup, &writing(".git/hooks/pre-commit", "old\nnew\n"));

    assert_eq!(shown.as_deref(), Some(".git/hooks/pre-commit Present +1"));
}

#[test]
fn a_reviewer_that_wants_a_person_asked_leaves_the_change_for_a_person() {
    let setup = Setup::default()
        .holding("/ws/.git/hooks/pre-commit", "old\n")
        .reviewed_as(Decision::Caution);

    let judged = judge(&setup, &writing(".git/hooks/pre-commit", "new\n"));

    assert_eq!(
        judged,
        Judged {
            prompted: true,
            outcome: Settled::Refused {
                denial: DenialReason::PermissionRequired,
                requirement: Some(PermissionRequirement::ApprovalRequired),
                reviewed: false,
            },
        }
    );
}

#[test]
fn an_unattended_session_with_no_reviewer_refuses_the_change() {
    let setup = Setup::default()
        .holding("/ws/.git/hooks/pre-commit", "old\n")
        .unattended();

    let judged = judge(&setup, &writing(".git/hooks/pre-commit", "new\n"));

    assert_eq!(judged, refused(DenialReason::AutoDenied, None));
}

#[test]
fn an_unattended_session_with_no_turn_to_describe_refuses_the_change() {
    let setup = Setup::default()
        .holding("/ws/.git/hooks/pre-commit", "old\n")
        .reviewed_as(Decision::Clear)
        .with_no_turn_to_describe();

    let judged = judge(&setup, &writing(".git/hooks/pre-commit", "new\n"));

    assert_eq!(judged, refused(DenialReason::AutoDenied, None));
}

#[test]
fn telling_the_model_what_a_file_holds_is_a_persons_answer_even_unwatched() {
    let setup = Setup::default()
        .ruled("read_file", "note.txt", PermissionAction::Deny)
        .in_mode(PermissionMode::Auto);

    let judged = judge(&setup, &writing("note.txt", "before\n"));

    assert!(judged.prompted, "no reviewer stands in for a disclosure");
    assert_eq!(
        judged.outcome,
        Settled::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ApprovalRequired),
            reviewed: false,
        }
    );
}

#[test]
fn the_whole_ladder_run_at_once_ends_where_its_halves_do() {
    let setup = Setup::default();
    let call = writing("note.txt", "after\n");
    let registry = registry();
    let root = root();
    let request = setup.request(&root);
    let prepared = block_on(prepare_file_mutation_call(
        &registry,
        &FileTargetPreparer::new(Arc::new(setup.files.clone())),
        &root,
        &call,
    ))
    .expect("the call is a change to a file");
    let FileMutationAdmission::Pending(pending) =
        admit_file_mutation(&call, prepared, &request).expect("an admissible call")
    else {
        panic!("an unruled write waits on the file")
    };
    let change = block_on(approved_change(&setup.files, pending.input(), pending.policy_targets()))
        .expect("the file can be read");
    let preflight = pending.settle(&change, &request).expect("the change can be shown");

    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(setup.files.clone())));
    let resolver = PathResolver::new(Arc::new(setup.files.clone()));
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(setup.files.clone()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: setup.mode,
        workspace_roots: vec![PathBuf::from("/ws")],
        home: None,
        tool_result_store: None,
    };
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &host,
        dynamic: &NoDynamicTools,
    };
    let tracer = Tracer::disabled();
    let review = AutomaticReview {
        reviewer: None,
        tracer: &tracer,
    };
    let scope = AccessScope::primary_only(WorkspaceRoot::new("/ws").expect("an absolute root"));
    let admission = ResolvedAdmission {
        judgement: &judgement,
        rules: &setup.rules,
        scope: &scope,
        grants: &setup.grants,
        state: None,
        answered_now: None,
        review: &review,
        sandbox_default: HostSandboxDefault::None,
        mode: setup.mode,
    };

    let outcome = block_on(prepared_file_mutation_outcome(preflight, &admission, &call, None));

    assert_eq!(
        summarize(&outcome),
        Settled::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ApprovalRequired),
            reviewed: false,
        }
    );
}
