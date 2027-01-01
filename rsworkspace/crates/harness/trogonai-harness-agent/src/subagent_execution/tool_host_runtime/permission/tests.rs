use super::*;
use crate::permission_ladder::TurnCallPermission;
use crate::step_run::{CallChange, CallPermission};
use crate::subagent_adapter::tools::UnpropagatedGrants;
use crate::subagent_execution::tool_host_runtime::harness::{Harness, defaults, session, store_holding};
use crate::subagent_execution::tool_host_runtime::managed::{
    ManagedChildStart, ManagedExecutionPersistence, NativeManagedExecutionPersistence,
};
use crate::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, RuntimeBackend};
use crate::tool_preparation::NoClassification;
use crate::tool_preparation::tests::{call, configured, workspace};
use std::future::Future as _;
use std::task::{Context, Poll, Waker};
use trogonai_harness_contracts::{DenialReason, PermissionMode};
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_permissions::approval_policy::{ApprovalContext, ApprovalDecisionPolicy, ApprovalPolicyDecision};
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrants};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::approval_persistence::{DurableError, DurableRegistry};
use trogonai_harness_subagent::approval_registry::{PendingRoute, Registry};
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput, HostResolveError, HostResolver};
use trogonai_harness_subagent::communication::ApprovalStatus;
use trogonai_harness_subagent::communication::Ledger;
use trogonai_harness_subagent::lifecycle::State;
use trogonai_harness_subagent::scheduler_persistence::{SchedulerPersistence, SchedulerTransaction};
use trogonai_harness_subagent::{EventKind, QueueStatus};
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, ToolExecutionAuthority};
use trogonai_harness_tooling::mutation_apply::ApplyResult;
use trogonai_harness_tooling::mutation_commit::{ApplyEnvironment, apply};
use trogonai_harness_tooling::{AutomaticReview, HostSandboxDefault, prepare_file_mutation_call};
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::AccessScope;

struct Authority;
impl HostResolver for Authority {
    fn resolve(&self, _: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(HostAuthority::capture(HostAuthorityInput {
            tools: vec![
                ToolName::new("read_file").unwrap(),
                ToolName::new("write_file").unwrap(),
            ],
            integrations: Vec::new(),
            rules: trogonai_harness_permissions::PermissionRuleSet::new(Vec::new()),
            grants: trogonai_harness_permissions::SessionGrants::new(),
            permission_state: trogonai_harness_permissions::SessionPermissions::new(),
            mcp_view: None,
        }))
    }
}

struct ForwardScheduler<'a> {
    sessions: &'a SessionStore,
    locks: Cell<usize>,
}
#[async_trait(?Send)]
impl SchedulerPersistence for ForwardScheduler<'_> {
    async fn read_control(
        &self,
        id: &SessionId,
    ) -> Result<
        Option<trogonai_harness_subagent::control_store::Record>,
        trogonai_harness_subagent::communication_manager::Error,
    > {
        self.sessions.read_control(id).await
    }
    async fn read_ledger(
        &self,
        id: &SessionId,
    ) -> Result<
        trogonai_harness_subagent::communication::Ledger,
        trogonai_harness_subagent::scheduler_persistence::RoutingReadError,
    > {
        self.sessions.read_ledger(id).await
    }
    async fn lock<'a>(
        &'a self,
        host: &trogonai_harness_session::writable::SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + 'a>, trogonai_harness_subagent::communication_manager::Error> {
        self.locks.set(self.locks.get() + 1);
        self.sessions.lock(host, id).await
    }
}

impl ForwardScheduler<'_> {
    async fn assert_child_work(&self, state: State, status: QueueStatus, prompts: usize) {
        let record = self.read_control(&session("child")).await.unwrap().unwrap();
        assert_eq!(record.state, state);
        let work = record.queue.iter().find(|item| item.id.as_str() == "work").unwrap();
        assert_eq!(work.status, status);
        let waits = record.events.iter().filter(|event| {
            matches!(
                &event.kind,
                EventKind::WorkTransition {
                    work_item_id,
                    current: QueueStatus::AwaitingApproval,
                    ..
                } if work_item_id == &work.id
            )
        });
        assert_eq!(waits.count(), prompts, "each prompt must start a new wait");
    }
}

struct Parent<'a> {
    scheduler: &'a ForwardScheduler<'a>,
    precommit: Option<&'a trogonai_harness_session::writable::SessionHost<'a>>,
    expected_call: &'a str,
    calls: Cell<usize>,
    answers: &'a [PromptAnswer],
    cancel: &'a CancelToken,
}
#[async_trait(?Send)]
impl Prompter for Parent<'_> {
    async fn request(
        &self,
        _: PermissionRequest,
        call: &ToolCall,
        _: Option<&FileReview<'_>>,
        _: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        let index = self.calls.get();
        self.calls.set(index + 1);
        assert_eq!(call.id.as_str(), self.expected_call);
        self.scheduler
            .assert_child_work(State::AwaitingApproval, QueueStatus::AwaitingApproval, index + 1)
            .await;
        let ledger = self.scheduler.read_ledger(&session("child")).await.unwrap();
        assert_eq!(ledger.approvals().len(), index + 1);
        let approval = &ledger.approvals()[index];
        assert_eq!(approval.status(), ApprovalStatus::Pending);
        match self.answers.get(index).copied() {
            Some(answer) => {
                if let Some(host) = self.precommit {
                    let registry = DurableRegistry::new(self.scheduler, host);
                    let response = trogonai_harness_subagent::communication::ApprovalResponse {
                        request_id: approval.id.clone(),
                        child_id: approval.child_id.clone(),
                        decision: answer,
                        timestamp_ms: UnixMillis::new(3),
                    };
                    registry
                        .prepare_application_response(&response, approval.identity_fingerprint)
                        .await
                        .expect("the client must be able to forward this answer");
                    if index == 0 && answer == PromptAnswer::Always && approval.subject.file().is_some() {
                        let root = self.scheduler.read_ledger(&session("root")).await.unwrap();
                        assert!(root.authority_grants().grants().is_empty());
                        assert_eq!(root.authority_generation(), 0);
                        assert_eq!(
                            registry.commit_response(&response, approval.identity_fingerprint).await,
                            Err(DurableError::InvalidRequest)
                        );
                        assert!(approval.subject.requires_grant_review());
                        let child = self.scheduler.read_ledger(&session("child")).await.unwrap();
                        assert_eq!(child.approvals()[index].status(), ApprovalStatus::Pending);
                    } else {
                        assert_eq!(
                            registry
                                .prepare_application_response(&response, approval.identity_fingerprint)
                                .await,
                            Err(DurableError::RequestResolved)
                        );
                    }
                }
                Ok(PromptResponse::new(answer, None))
            }
            None if index > 0 => Err(PromptFailed::Unavailable),
            None => {
                self.cancel.cancel();
                futures_util::future::pending().await
            }
        }
    }
}

#[test]
fn forwarding_child_approvals_commit_before_allow_deny_and_cancel_without_reasking() {
    forwarding_answers(false);
}

#[test]
fn host_precommitted_child_answers_continue_once_without_reasking() {
    forwarding_answers(true);
}

#[test]
fn cancellation_during_grant_review_leaves_no_pending_child_approval() {
    let harness = Harness::new();
    let sessions = store_holding(&["root"], &harness);
    futures_executor::block_on(async {
        let host = harness.host();
        let start = harness.child_session_start();
        let scheduler = running_child(&sessions, &host, &start).await;
        let mut backend = RuntimeBackend::native(&sessions, &start);
        backend.scheduler = &scheduler;
        let runtime = Runtime::with_backend(backend, &host, session("root"), &Authority);
        let cancel = CancelToken::new();
        let parent = Parent {
            scheduler: &scheduler,
            precommit: None,
            expected_call: "write",
            calls: Cell::new(0),
            answers: &[PromptAnswer::Always],
            cancel: &cancel,
        };
        let prompter = runtime.permission_prompter(&parent, session("child"), WorkId::new("work").unwrap(), &cancel);
        let call = ToolCall::local(
            trogonai_harness_types::ToolCallId::new("write").unwrap(),
            ToolName::new("write_file").unwrap(),
            "{}".into(),
        );
        let request = PermissionRequest::new(7, "write file").unwrap();
        let reviewed = Cell::new(false);
        let response = prompter
            .request_with_grant_check(request, &call, None, &[], &|| {
                assert_eq!(parent.calls.get(), 1);
                assert!(!cancel.is_cancelled());
                cancel.cancel();
                reviewed.set(true);
                true
            })
            .await;
        assert!(reviewed.get());
        assert!(cancel.is_cancelled());
        assert!(matches!(response, Err(PromptFailed::Unavailable)));
        let ledger = scheduler.read_ledger(&session("child")).await.unwrap();
        assert_eq!(ledger.approvals()[0].status(), ApprovalStatus::Cancelled);
        assert!(runtime.approvals.pending_routes(0, 8).routes.is_empty());
    });
}

#[test]
fn withdrawing_one_question_keeps_the_other_question_waiting_for_the_same_work() {
    struct Unavailable;

    #[async_trait(?Send)]
    impl Prompter for Unavailable {
        async fn request(
            &self,
            _: PermissionRequest,
            _: &ToolCall,
            _: Option<&FileReview<'_>>,
            _: &[SessionGrant],
        ) -> Result<PromptResponse, PromptFailed> {
            Err(PromptFailed::Unavailable)
        }
    }

    let harness = Harness::new();
    let sessions = store_holding(&["root"], &harness);
    futures_executor::block_on(async {
        let host = harness.host();
        let start = harness.child_session_start();
        let scheduler = running_child(&sessions, &host, &start).await;
        let mut backend = RuntimeBackend::native(&sessions, &start);
        backend.scheduler = &scheduler;
        let runtime = Runtime::with_backend(backend, &host, session("root"), &Authority);
        let child = session("child");
        let first = OperationId::new("first").unwrap();
        runtime
            .approvals
            .register_tool(
                host.tracer,
                ToolRegistration {
                    stable_request_id: first.clone(),
                    child_id: child.clone(),
                    root_id: session("root"),
                    work_id: OperationId::new("work").unwrap(),
                    request: &PermissionRequest::new(1, "first question").unwrap(),
                    grants: vec![SessionGrant::new("read_file", "/w/first")],
                    worker: Rc::new(ForwardedAnswer {
                        grant_review_pending: Cell::new(false),
                        request_id: 1,
                        response: RefCell::new(None),
                        cancelled: Cell::new(false),
                        cancel: host.cancel.clone(),
                    }),
                    timestamp_ms: UnixMillis::new(3),
                },
            )
            .await
            .unwrap();
        let prompter =
            runtime.permission_prompter(&Unavailable, child.clone(), WorkId::new("work").unwrap(), host.cancel);
        prompter
            .transition_work(
                &OperationId::new("work").unwrap(),
                ApprovalWorkMove::ToAwaitingApproval,
                UnixMillis::new(3),
            )
            .await
            .unwrap();
        let read = call("read_file", &serde_json::json!({"path": "/w/second"}));
        let second = PermissionRequest::new(2, "second question").unwrap();
        assert!(matches!(
            prompter.request(second, &read, None, &[]).await,
            Err(PromptFailed::Unavailable)
        ));
        scheduler
            .assert_child_work(State::AwaitingApproval, QueueStatus::AwaitingApproval, 1)
            .await;
        let result = runtime
            .approvals
            .resolve(
                host.tracer,
                &first,
                &child,
                PromptAnswer::Once,
                None,
                UnixMillis::new(4),
            )
            .await
            .unwrap();
        assert_eq!(result, ResolveResult::Accepted);
        scheduler
            .assert_child_work(State::Running, QueueStatus::Running, 1)
            .await;
    });
}

#[test]
fn stale_and_cancelled_approval_transitions_leave_the_child_record_unchanged() {
    let harness = Harness::new();
    let sessions = store_holding(&["root"], &harness);
    futures_executor::block_on(async {
        let host = harness.host();
        let start = harness.child_session_start();
        let scheduler = running_child(&sessions, &host, &start).await;
        let mut backend = RuntimeBackend::native(&sessions, &start);
        backend.scheduler = &scheduler;
        let runtime = Runtime::with_backend(backend, &host, session("root"), &Authority);
        let cancel = CancelToken::new();
        let parent = Parent {
            scheduler: &scheduler,
            precommit: None,
            expected_call: "write",
            calls: Cell::new(0),
            answers: &[],
            cancel: &cancel,
        };
        let prompter = runtime.permission_prompter(&parent, session("child"), WorkId::new("work").unwrap(), &cancel);
        let before = scheduler.read_control(&session("child")).await.unwrap().unwrap();
        let wait = |work| prompter.transition_work(work, ApprovalWorkMove::ToAwaitingApproval, UnixMillis::new(3));
        let stale = OperationId::new("stale").unwrap();
        let work = OperationId::new("work").unwrap();
        assert!(matches!(wait(&stale).await, Err(PromptFailed::Unavailable)));
        cancel.cancel();
        assert!(matches!(wait(&work).await, Err(PromptFailed::Unavailable)));
        let after = scheduler.read_control(&session("child")).await.unwrap().unwrap();
        assert_eq!(after, before);
    });
}

async fn running_child<'a>(
    sessions: &'a SessionStore,
    host: &SessionHost<'_>,
    start: &ChildSessionStart,
) -> ForwardScheduler<'a> {
    let defaults = defaults();
    let request = trogonai_harness_subagent::model_contract::ModelRequest::Run {
        task: "use one approved file".to_owned(),
        model: None,
        effort: None,
        access: trogonai_harness_subagent::ChildAccess::Full,
        isolation: trogonai_harness_subagent::ChildIsolation::Shared,
    };
    NativeManagedExecutionPersistence::new(sessions, start)
        .ensure_child(
            host,
            ManagedChildStart {
                root_id: &session("root"),
                child_id: &session("child"),
                work_id: "work",
                defaults: &defaults,
                timestamp_ms: UnixMillis::new(1),
                request: &request,
                permission_mode: trogonai_harness_contracts::PermissionMode::Ask,
                worktree: None,
            },
        )
        .await
        .unwrap();
    let scheduler = ForwardScheduler {
        sessions,
        locks: Cell::new(0),
    };
    {
        let mut held = scheduler.lock(host, &session("child")).await.unwrap();
        let mut record = held.control().load().await.unwrap();
        trogonai_harness_subagent::execution::work::admit_work(&mut record, 0, UnixMillis::new(2)).unwrap();
        held.control().save(&record).await.unwrap();
    }

    scheduler
}

struct FixedPolicy(ApprovalPolicyDecision);

impl ApprovalDecisionPolicy for FixedPolicy {
    fn decide(&self, _: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        self.0
    }
}

#[test]
fn escalated_ask_child_write_commits_once_with_one_durable_approval() {
    escalated_child_write(&[PromptAnswer::Once]);
}

#[test]
fn escalated_child_always_requires_a_distinct_answer_before_writing() {
    escalated_child_write(&[PromptAnswer::Always, PromptAnswer::Once]);
    escalated_child_write(&[PromptAnswer::Always, PromptAnswer::Deny]);
    escalated_child_write(&[PromptAnswer::Always, PromptAnswer::Always]);
}

#[test]
fn unavailable_fresh_approval_resumes_child_work_without_authorizing_the_write() {
    escalated_child_write(&[PromptAnswer::Always]);
}

#[test]
fn a_changed_live_generation_can_recheck_the_escalated_child_write() {
    escalated_child_write(&[PromptAnswer::Always, PromptAnswer::Always, PromptAnswer::Always]);
}

#[test]
fn native_precommit_cannot_publish_an_escalated_child_grant_before_fresh_consent() {
    for fresh in [PromptAnswer::Once, PromptAnswer::Deny, PromptAnswer::Always] {
        reviewed_child_write(&[PromptAnswer::Always, fresh], true, ApprovalPolicyDecision::Escalate);
    }
}

#[test]
fn accepted_child_grant_commits_once_after_host_review() {
    reviewed_child_write(&[PromptAnswer::Always], true, ApprovalPolicyDecision::Accept);
}

#[test]
fn revalidated_child_grant_commits_once_after_host_review() {
    reviewed_child_write(&[PromptAnswer::Always], true, ApprovalPolicyDecision::Revalidate);
}

fn escalated_child_write(answers: &[PromptAnswer]) {
    reviewed_child_write(answers, false, ApprovalPolicyDecision::Escalate);
}

fn reviewed_child_write(answers: &[PromptAnswer], precommit: bool, decision: ApprovalPolicyDecision) {
    let harness = Harness::new();
    let sessions = store_holding(&["root"], &harness);
    let host = harness.host();
    let files = workspace();
    let write = call(
        "write_file",
        &serde_json::json!({"path": "/w/note.txt", "content": "after"}),
    );
    configured(&files, &[], &NoClassification, host.cancel, |preparation| {
        futures_executor::block_on(async {
            let start = harness.child_session_start();
            let scheduler = running_child(&sessions, &host, &start).await;
            scheduler
                .lock(&host, &session("root"))
                .await
                .unwrap()
                .ledger()
                .save(&Ledger::new(session("root")))
                .await
                .unwrap();
            let mut backend = RuntimeBackend::native(&sessions, &start);
            backend.scheduler = &scheduler;
            let runtime = Runtime::with_backend(backend, &host, session("root"), &Authority);
            let parent = Parent {
                scheduler: &scheduler,
                precommit: precommit.then_some(&host),
                expected_call: write.id.as_str(),
                calls: Cell::new(0),
                answers,
                cancel: host.cancel,
            };
            let prompter =
                runtime.permission_prompter(&parent, session("child"), WorkId::new("work").unwrap(), host.cancel);
            let judgement = preparation.judgement;
            let root = judgement.command.workspace_root;
            let prepared = prepare_file_mutation_call(judgement.registry, preparation.mutations, root, &write)
                .await
                .unwrap();
            let change = CallChange::of(Some(Box::new(prepared)));
            let rules = PermissionRuleSet::new(Vec::new());
            let scope = AccessScope::primary_only(root.clone());
            let review = AutomaticReview {
                reviewer: None,
                tracer: host.tracer,
            };
            let policy = FixedPolicy(decision);
            let inner = TurnCallPermission::new(
                judgement,
                &rules,
                &scope,
                None,
                &review,
                HostSandboxDefault::None,
                PermissionMode::Ask,
                SessionGrants::new(),
                &UnpropagatedGrants,
                host.tracer,
                TraceContext::default(),
            )
            .with_approval_policy(&policy);
            let permission = ChildCallPermission {
                inner: &inner,
                judgement,
                prompter: Some(&prompter),
                next_request: Cell::new(1),
            };
            let outcome = permission.decide(&write, &change, None, None, None).await.unwrap();
            let outcome = if answers.len() == 3 {
                let trogonai_harness_tooling::command_admission::PermissionOutcome::Admitted {
                    authority,
                    human_approval,
                    ..
                } = outcome
                else {
                    panic!("fresh Always must authorize the change");
                };
                let previous = crate::tool_contracts::LivePermissionRevalidation::Action {
                    authority,
                    human_approval,
                };
                let root = scheduler.read_ledger(&session("root")).await.unwrap();
                assert_eq!(root.authority_generation(), 1);
                let mut authority = crate::tool_contracts::LiveToolAuthority::new(
                    root.authority_generation(),
                    "root",
                    PermissionMode::Ask,
                );
                authority.grants = root.authority_grants().clone();
                authority.tools.push("write_file".into());
                let live = crate::runtime_deps::ResolvedLiveToolAuthority {
                    authority,
                    decision: crate::runtime_deps::LiveToolAuthorityDecision::Allow,
                };
                permission
                    .decide(&write, &change, Some(&live), Some(&previous), None)
                    .await
                    .unwrap()
            } else {
                outcome
            };
            let unavailable = decision == ApprovalPolicyDecision::Escalate && answers == [PromptAnswer::Always];
            let prompts = answers.len() + usize::from(unavailable);
            assert_eq!(parent.calls.get(), prompts, "escalation must reach the parent");
            scheduler
                .assert_child_work(State::Running, QueueStatus::Running, prompts)
                .await;
            let replay = permission.decide(&write, &change, None, None, None).await.unwrap();
            assert_eq!(
                replay.execution_authority().is_some(),
                decision != ApprovalPolicyDecision::Escalate && answers.last() == Some(&PromptAnswer::Always),
                "only an accepted persistent grant may authorize the next write"
            );
            assert_eq!(parent.calls.get(), prompts);
            let ledger = scheduler.read_ledger(&session("child")).await.unwrap();
            let approvals = ledger.approvals();
            assert_eq!(approvals.len(), prompts);
            if let [initial, fresh, ..] = approvals {
                assert_ne!(initial.id, fresh.id);
                assert_eq!(initial.status(), ApprovalStatus::Cancelled);
                assert_eq!(initial.subject.file(), fresh.subject.file());
                assert!(fresh.explanation.is_some());
                if let [_, _, rechecked] = approvals {
                    assert_ne!(fresh.id, rechecked.id);
                    assert_eq!(fresh.subject.file(), rechecked.subject.file());
                }
            }
            let root = scheduler.read_ledger(&session("root")).await.unwrap();
            let remembered = !unavailable && answers.last() == Some(&PromptAnswer::Always);
            assert_eq!(root.authority_generation(), u64::from(remembered));
            assert_eq!(!inner.kept_grants().grants().is_empty(), remembered);
            assert_eq!(root.authority_grants().grants(), inner.kept_grants().grants());
            let final_status = approvals.last().unwrap().status();
            if unavailable {
                assert_eq!(final_status, ApprovalStatus::Cancelled);
                assert_eq!(outcome.denial_reason(), Some(DenialReason::PermissionRequired));
                assert!(outcome.execution_authority().is_none());
                assert_eq!(files.snapshot("/w/note.txt").as_deref(), Some("before"));
                return;
            }
            if answers.last() == Some(&PromptAnswer::Deny) {
                assert_eq!(final_status, ApprovalStatus::Denied);
                assert_eq!(outcome.denial_reason(), Some(DenialReason::UserDenied));
                assert!(outcome.execution_authority().is_none());
                assert_eq!(files.snapshot("/w/note.txt").as_deref(), Some("before"));
                return;
            }
            if remembered {
                assert_eq!(final_status, ApprovalStatus::AllowedAlways);
                assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
            } else {
                assert_eq!(final_status, ApprovalStatus::AllowedOnce);
                assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
            }
            let Some(ToolExecutionAuthority::FileMutation(authorization)) = outcome.execution_authority() else {
                panic!("the child's approved write must retain its exact authority");
            };
            let environment = ApplyEnvironment {
                directories: &files,
                entropy: host.entropy,
                clock: host.clock.as_ref(),
                cancel: host.cancel,
            };
            assert!(matches!(
                apply(&environment, &write, authorization).await.unwrap(),
                ApplyResult::Committed(_)
            ));
            assert_eq!(files.snapshot("/w/note.txt").as_deref(), Some("after"));
            assert!(apply(&environment, &write, authorization).await.is_err());
        });
    });
}

fn forwarding_answers(precommit: bool) {
    for answer in [
        Some(PromptAnswer::Once),
        Some(PromptAnswer::Always),
        Some(PromptAnswer::Deny),
        None,
    ] {
        let harness = Harness::new();
        let sessions = store_holding(&["root"], &harness);
        futures_executor::block_on(async {
            let host = harness.host();
            let start = harness.child_session_start();
            let scheduler = running_child(&sessions, &host, &start).await;
            let mut backend = RuntimeBackend::native(&sessions, &start);
            backend.scheduler = &scheduler;
            let runtime = Runtime::with_backend(backend, &host, session("root"), &Authority);
            let cancel = CancelToken::new();
            let parent = Parent {
                scheduler: &scheduler,
                precommit: precommit.then_some(&host),
                expected_call: "sensitive-read",
                calls: Cell::new(0),
                answers: answer.as_slice(),
                cancel: &cancel,
            };
            let prompter =
                runtime.permission_prompter(&parent, session("child"), WorkId::new("work").unwrap(), &cancel);
            let call = ToolCall::local(
                trogonai_harness_types::ToolCallId::new("sensitive-read").unwrap(),
                ToolName::new("read_file").unwrap(),
                "{}".into(),
            );
            let question = || PermissionRequest::new(7, "read an approved file").unwrap();
            let response = prompter.request(question(), &call, None, &[]).await;
            let ledger = scheduler.read_ledger(&session("child")).await.unwrap();
            let status = ledger.approvals()[0].status();
            match answer {
                Some(answer) => {
                    assert_eq!(response.unwrap().answer(), answer);
                    assert_eq!(
                        status,
                        match answer {
                            PromptAnswer::Once => ApprovalStatus::AllowedOnce,
                            PromptAnswer::Always => ApprovalStatus::AllowedAlways,
                            PromptAnswer::Deny => ApprovalStatus::Denied,
                        }
                    );
                    assert!(
                        prompter.request(question(), &call, None, &[]).await.is_err(),
                        "an answered durable question must not ask the parent twice"
                    );
                }
                None => {
                    assert!(response.is_err());
                    assert_eq!(status, ApprovalStatus::Cancelled);
                }
            }
            assert_eq!(parent.calls.get(), 1);
            assert!(runtime.approvals.pending_routes(0, 8).routes.is_empty());
            assert!(
                scheduler.locks.get() >= 5,
                "registration and response use forwarded canonical locks"
            );
        });
    }
}

#[test]
fn an_old_native_withdrawal_cannot_retire_a_reused_request_for_another_child() {
    struct PausedWithdrawal<'a> {
        inner: &'a ForwardScheduler<'a>,
        armed: Cell<bool>,
        entered: Cell<bool>,
        released: Cell<bool>,
    }

    #[async_trait(?Send)]
    impl SchedulerPersistence for PausedWithdrawal<'_> {
        async fn read_control(
            &self,
            id: &SessionId,
        ) -> Result<
            Option<trogonai_harness_subagent::control_store::Record>,
            trogonai_harness_subagent::communication_manager::Error,
        > {
            self.inner.read_control(id).await
        }

        async fn read_ledger(
            &self,
            id: &SessionId,
        ) -> Result<Ledger, trogonai_harness_subagent::scheduler_persistence::RoutingReadError> {
            self.inner.read_ledger(id).await
        }

        async fn lock<'a>(
            &'a self,
            host: &trogonai_harness_session::writable::SessionHost<'_>,
            id: &SessionId,
        ) -> Result<Box<dyn SchedulerTransaction + 'a>, trogonai_harness_subagent::communication_manager::Error>
        {
            if id == &session("child-a") && self.armed.replace(false) {
                self.entered.set(true);
                std::future::poll_fn(|_| {
                    if self.released.get() {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
            }
            self.inner.lock(host, id).await
        }
    }

    let harness = Harness::new();
    let sessions = store_holding(&["root"], &harness);
    futures_executor::block_on(async {
        let host = harness.host();
        let start = harness.child_session_start();
        let defaults = defaults();
        let scheduler = ForwardScheduler {
            sessions: &sessions,
            locks: Cell::new(0),
        };
        let paused = PausedWithdrawal {
            inner: &scheduler,
            armed: Cell::new(false),
            entered: Cell::new(false),
            released: Cell::new(false),
        };
        for (child, work) in [("child-a", "work-a"), ("child-b", "work-b")] {
            NativeManagedExecutionPersistence::new(&sessions, &start)
                .ensure_child(
                    &host,
                    ManagedChildStart {
                        root_id: &session("root"),
                        child_id: &session(child),
                        work_id: work,
                        defaults: &defaults,
                        timestamp_ms: UnixMillis::new(1),
                        request: &trogonai_harness_subagent::model_contract::ModelRequest::Run {
                            task: "read one approved file".to_owned(),
                            model: None,
                            effort: None,
                            access: trogonai_harness_subagent::ChildAccess::Full,
                            isolation: trogonai_harness_subagent::ChildIsolation::Shared,
                        },
                        permission_mode: trogonai_harness_contracts::PermissionMode::Ask,
                        worktree: None,
                    },
                )
                .await
                .unwrap();
            let mut held = scheduler.lock(&host, &session(child)).await.unwrap();
            let mut record = held.control().load().await.unwrap();
            trogonai_harness_subagent::execution::work::admit_work(&mut record, 0, UnixMillis::new(2)).unwrap();
            held.control().save(&record).await.unwrap();
        }
        {
            let mut held = scheduler.lock(&host, &session("root")).await.unwrap();
            held.ledger().save(&Ledger::new(session("root"))).await.unwrap();
        }
        let registry = Registry::new(DurableRegistry::new(&paused, &host));
        let reused_id = OperationId::new("reused-approval").unwrap();
        let child_a = session("child-a");
        let child_b = session("child-b");
        let cancel_a = CancelToken::new();
        let cancel_b = CancelToken::new();
        let waiter_a = Rc::new(ForwardedAnswer {
            grant_review_pending: Cell::new(false),
            request_id: 11,
            response: RefCell::new(None),
            cancelled: Cell::new(false),
            cancel: cancel_a.clone(),
        });
        let waiter_b = Rc::new(ForwardedAnswer {
            grant_review_pending: Cell::new(false),
            request_id: 12,
            response: RefCell::new(None),
            cancelled: Cell::new(false),
            cancel: cancel_b.clone(),
        });
        let question_a = PermissionRequest::new(11, "read child A file")
            .unwrap()
            .showing_arguments(r#"{"path":"/records/child-a"}"#)
            .unwrap();
        let question_b = PermissionRequest::new(12, "read child B file")
            .unwrap()
            .showing_arguments(r#"{"path":"/records/child-b"}"#)
            .unwrap();
        let grant_a = SessionGrant::new("read_file", "/records/child-a");
        let grant_b = SessionGrant::new("read_file", "/records/child-b");
        registry
            .register_tool(
                host.tracer,
                ToolRegistration {
                    stable_request_id: reused_id.clone(),
                    child_id: child_a.clone(),
                    root_id: session("root"),
                    work_id: OperationId::new("work-a").unwrap(),
                    request: &question_a,
                    grants: vec![grant_a.clone()],
                    worker: waiter_a.clone(),
                    timestamp_ms: UnixMillis::new(3),
                },
            )
            .await
            .unwrap();
        paused.armed.set(true);
        let mut withdrawing =
            Box::pin(registry.withdraw_tool_request(host.tracer, &reused_id, &child_a, UnixMillis::new(4)));
        assert!(
            withdrawing
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        assert!(paused.entered.get());
        registry
            .invalidate_child(host.tracer, &child_a, Invalidation::Cancelled, UnixMillis::new(5))
            .await
            .unwrap();
        assert!(cancel_a.is_cancelled());
        let a_cancelled = scheduler.read_ledger(&child_a).await.unwrap().approvals()[0].clone();
        assert_eq!(a_cancelled.id, reused_id);
        assert_eq!(a_cancelled.child_id, child_a);
        assert_eq!(a_cancelled.root_id, session("root"));
        assert_eq!(a_cancelled.status(), ApprovalStatus::Cancelled);
        registry
            .register_tool(
                host.tracer,
                ToolRegistration {
                    stable_request_id: reused_id.clone(),
                    child_id: child_b.clone(),
                    root_id: session("root"),
                    work_id: OperationId::new("work-b").unwrap(),
                    request: &question_b,
                    grants: vec![grant_b.clone()],
                    worker: waiter_b.clone(),
                    timestamp_ms: UnixMillis::new(6),
                },
            )
            .await
            .unwrap();
        let b_pending = registry.pending_routes(0, 8);
        assert_eq!(
            b_pending.routes,
            vec![PendingRoute {
                request_id: reused_id.clone(),
                child_id: child_b.clone(),
                tool_arguments_preview: Some(r#"{"path":"/records/child-b"}"#.to_owned()),
            }]
        );
        let b_approval = scheduler.read_ledger(&child_b).await.unwrap().approvals()[0].clone();
        assert_eq!(b_approval.id, reused_id);
        assert_eq!(b_approval.child_id, child_b);
        assert_eq!(b_approval.root_id, session("root"));
        assert_eq!(b_approval.subject.work_id(), Some(&OperationId::new("work-b").unwrap()));
        assert_eq!(
            b_approval.prepared_fingerprint,
            PreparedFingerprint::of_request(&question_b)
        );
        assert_eq!(b_approval.status(), ApprovalStatus::Pending);
        paused.released.set(true);
        withdrawing.await.unwrap();
        assert_eq!(
            scheduler.read_ledger(&child_a).await.unwrap().approvals(),
            &[a_cancelled]
        );
        assert_eq!(
            scheduler.read_ledger(&child_b).await.unwrap().approvals(),
            &[b_approval]
        );
        assert!(
            scheduler
                .read_ledger(&session("root"))
                .await
                .unwrap()
                .authority_grants()
                .grants()
                .is_empty()
        );
        assert!(!cancel_b.is_cancelled());
        assert!(waiter_b.response.borrow().is_none());
        assert_eq!(
            registry.pending_routes(0, 8),
            b_pending,
            "an old child-A withdrawal must preserve the exact child-B route and revision after approval-ID reuse"
        );
        assert_eq!(
            registry
                .resolve(
                    host.tracer,
                    &reused_id,
                    &child_b,
                    PromptAnswer::Always,
                    None,
                    UnixMillis::new(7)
                )
                .await
                .unwrap(),
            ResolveResult::Accepted
        );
        assert_eq!(
            waiter_b.response.borrow().as_ref().unwrap().answer(),
            PromptAnswer::Always
        );
        assert!(!cancel_b.is_cancelled());
        assert!(registry.pending_routes(0, 8).routes.is_empty());
        assert_eq!(
            scheduler.read_ledger(&child_b).await.unwrap().approvals()[0].status(),
            ApprovalStatus::AllowedAlways
        );
        let root = scheduler.read_ledger(&session("root")).await.unwrap();
        assert_eq!(root.authority_grants().grants(), &[grant_b]);
        assert!(!root.authority_grants().grants().contains(&grant_a));
    });
}
