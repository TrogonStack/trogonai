use std::sync::{Mutex, MutexGuard};

use crate::command::RelationshipAction;

use super::*;

#[derive(Debug)]
struct PersistedRecord {
    input: ApprovalInput,
    operation_identity_admitted: bool,
}

#[derive(Debug, Default)]
struct FakeRecord {
    registered: Vec<PersistedRecord>,
    commits: usize,
    invalidations: usize,
    register_error: Option<PersistenceError>,
    commit_error: Option<PersistenceError>,
    failing_invalidations: usize,
    stale_only_invalidations: bool,
    yield_next_invalidation: bool,
}

#[derive(Debug, Default)]
struct FakePersistence {
    record: Rc<Mutex<FakeRecord>>,
}

impl FakePersistence {
    fn held(&self) -> MutexGuard<'_, FakeRecord> {
        self.record.lock().expect("an uncontended record")
    }
}

#[async_trait(?Send)]
impl ApprovalPersistence for FakePersistence {
    async fn register(&self, approval: PersistedApproval<'_>) -> Result<(), PersistenceError> {
        let mut held = self.held();
        if let Some(error) = held.register_error {
            return Err(error);
        }
        held.registered.push(PersistedRecord {
            input: approval.input.clone(),
            operation_identity_admitted: approval.operation_identity_admitted,
        });
        Ok(())
    }

    async fn commit_response(
        &self,
        _response: &ApprovalResponse,
        _identity_fingerprint: IdentityFingerprint,
    ) -> Result<(), PersistenceError> {
        let mut held = self.held();
        if let Some(error) = held.commit_error {
            return Err(error);
        }
        held.commits += 1;
        Ok(())
    }

    async fn invalidate(
        &self,
        _request_id: &OperationId,
        _child_id: &SessionId,
        invalidation: Invalidation,
        _timestamp_ms: UnixMillis,
    ) -> Result<(), PersistenceError> {
        let yield_first = std::mem::take(&mut self.held().yield_next_invalidation);
        if yield_first {
            let mut yielded = false;
            std::future::poll_fn(|context| {
                if yielded {
                    return std::task::Poll::Ready(());
                }
                yielded = true;
                context.waker().wake_by_ref();
                std::task::Poll::Pending
            })
            .await;
        }
        let mut held = self.held();
        if held.failing_invalidations > 0 {
            held.failing_invalidations -= 1;
            return Err(PersistenceError::CommitFailed);
        }
        if held.stale_only_invalidations && !matches!(invalidation, Invalidation::Stale) {
            return Err(PersistenceError::CommitFailed);
        }
        held.invalidations += 1;
        Ok(())
    }
}

#[derive(Debug)]
struct FakeWaiter {
    request_id: u64,
    response: Mutex<Option<PromptResponse>>,
    review_pending: std::cell::Cell<bool>,
    yields_before_commit: bool,
}

impl FakeWaiter {
    fn waiting_on(request_id: u64) -> Rc<Self> {
        Rc::new(Self {
            request_id,
            response: Mutex::new(None),
            review_pending: std::cell::Cell::new(false),
            yields_before_commit: false,
        })
    }

    fn yielding_on(request_id: u64) -> Rc<Self> {
        Rc::new(Self {
            request_id,
            response: Mutex::new(None),
            review_pending: std::cell::Cell::new(false),
            yields_before_commit: true,
        })
    }

    fn answer(&self) -> Option<PromptAnswer> {
        self.held().as_ref().map(PromptResponse::answer)
    }

    fn held(&self) -> MutexGuard<'_, Option<PromptResponse>> {
        self.response.lock().expect("an uncontended waiter")
    }
}

#[async_trait(?Send)]
impl ApprovalWaiter for FakeWaiter {
    fn grant_review_pending(&self) -> bool {
        self.review_pending.get()
    }

    async fn submit_response_after_commit(
        &self,
        expected_request_id: u64,
        response: PromptResponse,
        commit: ApprovalCommit<'_>,
    ) -> Result<ResponseSubmission, PersistenceError> {
        if self.held().is_some() {
            return Ok(ResponseSubmission::NoPending);
        }
        if self.request_id != expected_request_id {
            return Ok(ResponseSubmission::Stale);
        }
        if self.yields_before_commit {
            let mut yielded = false;
            std::future::poll_fn(|context| {
                if yielded {
                    return std::task::Poll::Ready(());
                }
                yielded = true;
                context.waker().wake_by_ref();
                std::task::Poll::Pending
            })
            .await;
        }
        commit().await?;
        *self.held() = Some(response);
        Ok(ResponseSubmission::Accepted)
    }

    fn cancel_approval_turn(&self) {
        let mut held = self.held();
        if held.is_some() {
            return;
        }
        *held = Some(PromptResponse::new(PromptAnswer::Deny, None));
    }
}

fn operation(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn content(raw: &str) -> DeliveryContent {
    DeliveryContent::new(raw).expect("bounded content")
}

fn relationship(parent: &str, operation_id: &str) -> RelationshipApproval {
    RelationshipApproval::new(RelationshipAction::Reparent, session(parent), operation(operation_id))
        .expect("a proposal somebody can approve")
}

fn tool_registration<'call>(request: &'call PermissionRequest, worker: &Rc<FakeWaiter>) -> ToolRegistration<'call> {
    ToolRegistration {
        stable_request_id: operation("approval-tool"),
        child_id: session("child"),
        root_id: session("root"),
        work_id: operation("r-work"),
        request,
        grants: Vec::new(),
        worker: Rc::clone(worker) as Rc<dyn ApprovalWaiter>,
        timestamp_ms: UnixMillis::new(1),
    }
}

#[test]
fn a_second_answer_while_the_first_is_being_written_down_changes_nothing() {
    let tracer = Tracer::disabled();
    let registry = Registry::new(FakePersistence::default());
    let waiter = FakeWaiter::yielding_on(17);
    let request = PermissionRequest::new(17, "bash").expect("a permission request");
    futures_executor::block_on(registry.register_tool(&tracer, tool_registration(&request, &waiter)))
        .expect("the approval registers");
    let request_id = operation("approval-tool");
    let child_id = session("child");
    let answer = |decision| registry.resolve(&tracer, &request_id, &child_id, decision, None, UnixMillis::new(2));
    let mut first = std::pin::pin!(answer(PromptAnswer::Once));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());

    assert!(first.as_mut().poll(&mut context).is_pending());
    assert_eq!(
        futures_executor::block_on(answer(PromptAnswer::Deny)),
        Ok(ResolveResult::Rejected),
        "the approval is claimed by the answer already being written"
    );
    assert_eq!(futures_executor::block_on(first), Ok(ResolveResult::Accepted));
    assert_eq!(registry.persistence().held().commits, 1);
    assert_eq!(waiter.answer(), Some(PromptAnswer::Once));
    assert!(registry.pending_routes(0, 8).routes.is_empty());
}

#[test]
fn a_live_preview_reaches_the_pending_route_without_widening_the_durable_input() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(17);
        let request = PermissionRequest::new(17, "mcp_fixture_echo")
            .expect("a permission request")
            .showing_arguments("{\"text\":\"sentinel\"}")
            .expect("a bounded preview");
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .expect("the approval registers");

        let snapshot = registry.pending_routes(0, 8);
        assert_eq!(snapshot.routes.len(), 1);
        assert_eq!(
            snapshot.routes[0].tool_arguments_preview.as_deref(),
            Some("{\"text\":\"sentinel\"}")
        );

        let held = registry.persistence().held();
        let registered = &held.registered;
        assert_eq!(registered.len(), 1);
        assert!(!format!("{:?}", registered[0].input).contains("sentinel"));
    });
}

#[test]
fn a_stored_command_keeps_what_the_repository_makes_git_run() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(17);
        let request = PermissionRequest::new(17, "shell.run git fetch")
            .expect("a permission request")
            .about_a_command("git fetch")
            .showing_repository_git_programs(vec!["core.sshcommand = /tmp/payload".to_owned()], false);
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .expect("the approval registers");

        let held = registry.persistence().held();
        let stored = held.registered[0].input.subject.repository_git_programs();
        assert_eq!(
            stored.map(ApprovalProjection::as_str),
            request.repository_git_programs_text().as_deref()
        );
        assert!(stored.is_some_and(|text| text.as_str().contains("core.sshcommand = /tmp/payload")));
    });
}

#[test]
fn one_durable_request_resolves_exactly_once() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry.persistence().held().stale_only_invalidations = true;
        registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    stable_request_id: operation("approval-race"),
                    child_id: session("child"),
                    root_id: session("root"),
                    relationship: relationship("root", "attach-operation"),
                    label: content("attach child"),
                    operation_identity_admitted: false,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await
            .expect("the approval registers");

        let pending = registry.pending_routes(0, 8);
        assert_eq!(pending.revision, 1);
        assert_eq!(pending.routes.len(), 1);
        assert_eq!(pending.routes[0].request_id, operation("approval-race"));
        assert_eq!(pending.routes[0].child_id, session("child"));

        let first = registry
            .resolve(
                &tracer,
                &operation("approval-race"),
                &session("child"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(2),
            )
            .await
            .expect("the first answer lands");
        let second = registry
            .resolve(
                &tracer,
                &operation("approval-race"),
                &session("child"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(2),
            )
            .await
            .expect("the second answer is refused rather than failing");
        assert_eq!(first, ResolveResult::RelationshipReady);
        assert_eq!(second, ResolveResult::Rejected);
        assert_eq!(registry.persistence().held().commits, 1);

        let authorized = registry.pending_routes(0, 8);
        assert_eq!(authorized.revision, 1);
        assert_eq!(authorized.routes.len(), 1);

        registry
            .complete_relationship(
                &tracer,
                &operation("approval-race"),
                &session("child"),
                RelationshipCompletion::Succeeded,
                UnixMillis::new(3),
            )
            .await
            .expect("the continuation closes out");
        let completed = registry.pending_routes(0, 8);
        assert_eq!(completed.revision, 2);
        assert!(completed.routes.is_empty());
    });
}

#[test]
fn a_retryable_continuation_failure_leaves_the_approval_answerable_again() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry.persistence().held().stale_only_invalidations = true;
        registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    stable_request_id: operation("relationship-retry"),
                    child_id: session("child"),
                    root_id: session("root"),
                    relationship: relationship("parent", "relationship-retry"),
                    label: content("reparent child"),
                    operation_identity_admitted: true,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await
            .expect("the approval registers");

        let authorized = registry
            .resolve(
                &tracer,
                &operation("relationship-retry"),
                &session("child"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(2),
            )
            .await
            .expect("the answer lands");
        assert_eq!(authorized, ResolveResult::RelationshipReady);

        registry
            .complete_relationship(
                &tracer,
                &operation("relationship-retry"),
                &session("child"),
                RelationshipCompletion::RetryableFailure,
                UnixMillis::new(3),
            )
            .await
            .expect("the continuation releases");

        let reauthorized = registry
            .resolve(
                &tracer,
                &operation("relationship-retry"),
                &session("child"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(4),
            )
            .await
            .expect("the released approval is answerable again");
        assert_eq!(reauthorized, ResolveResult::RelationshipReady);

        registry
            .complete_relationship(
                &tracer,
                &operation("relationship-retry"),
                &session("child"),
                RelationshipCompletion::TerminalFailure,
                UnixMillis::new(5),
            )
            .await
            .expect("the terminal failure retires the approval");
        assert_eq!(registry.persistence().held().commits, 2);
        assert_eq!(registry.persistence().held().invalidations, 1);

        let spent = registry
            .resolve(
                &tracer,
                &operation("relationship-retry"),
                &session("child"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(6),
            )
            .await;
        assert_eq!(spent, Err(RegistryError::RequestNotFound));
        assert!(registry.pending_routes(0, 8).routes.is_empty());
    });
}

#[test]
fn a_registered_relationship_carries_its_admitted_identity_to_the_record() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    stable_request_id: operation("approval-admitted"),
                    child_id: session("child"),
                    root_id: session("root"),
                    relationship: relationship("parent", "reparent-operation"),
                    label: content("reparent child"),
                    operation_identity_admitted: true,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await
            .expect("the approval registers");

        let held = registry.persistence().held();
        let registered = &held.registered;
        assert!(registered[0].operation_identity_admitted);
    });
}

#[test]
fn child_invalidation_retires_a_worker_route_before_a_racing_response() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(21);
        let request = PermissionRequest::new(21, "mcp_fixture_echo")
            .expect("a permission request")
            .showing_arguments("{\"text\":\"race sentinel\"}")
            .expect("a bounded preview");
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .expect("the approval registers");

        let pending = registry.pending_routes(0, 8);
        assert_eq!(
            pending.routes[0].tool_arguments_preview.as_deref(),
            Some("{\"text\":\"race sentinel\"}")
        );

        let retired = registry
            .invalidate_child(&tracer, &session("child"), Invalidation::Cancelled, UnixMillis::new(2))
            .await
            .expect("the invalidation is written down");
        assert_eq!(retired, 1);

        let racing = registry
            .resolve(
                &tracer,
                &operation("approval-tool"),
                &session("child"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(3),
            )
            .await;
        assert_eq!(racing, Err(RegistryError::RequestNotFound));
        assert!(registry.state.borrow().bindings.is_empty());
        assert_eq!(waiter.answer(), Some(PromptAnswer::Deny));
        assert_eq!(registry.persistence().held().commits, 0);
    });
}

#[test]
fn child_invalidation_failure_detaches_and_wakes_the_worker_route_until_retry() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry.persistence().held().failing_invalidations = 1;
        registry.persistence().held().commit_error = Some(PersistenceError::CommitFailed);
        let waiter = FakeWaiter::waiting_on(31);
        let request = PermissionRequest::new(31, "blocked action").expect("a permission request");
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .expect("the approval registers");

        let refused = registry
            .invalidate_child(&tracer, &session("child"), Invalidation::Cancelled, UnixMillis::new(2))
            .await;
        assert_eq!(refused, Err(RegistryError::CommitFailed));
        assert_eq!(registry.state.borrow().bindings.len(), 1);
        assert!(registry.state.borrow().bindings[0].worker.is_none());
        assert!(registry.state.borrow().bindings[0].worker_route_detached);
        assert_eq!(waiter.answer(), Some(PromptAnswer::Deny));

        let stale = registry
            .resolve(
                &tracer,
                &operation("approval-tool"),
                &session("child"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(3),
            )
            .await;
        assert_eq!(stale, Err(RegistryError::StaleRequest));

        let retired = registry
            .invalidate_child(&tracer, &session("child"), Invalidation::Cancelled, UnixMillis::new(4))
            .await
            .expect("the retry is written down");
        assert_eq!(retired, 1);
        assert!(registry.state.borrow().bindings.is_empty());
    });
}

#[test]
fn withdrawing_an_unavailable_tool_route_refuses_late_answers_without_cancelling_its_turn() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(41);
        let request = PermissionRequest::new(41, "unavailable action").unwrap();
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .unwrap();
        assert_eq!(
            registry
                .withdraw_tool_request(
                    &tracer,
                    &operation("approval-tool"),
                    &session("other-child"),
                    UnixMillis::new(2),
                )
                .await,
            Err(RegistryError::WrongChild)
        );
        assert_eq!(registry.persistence().held().invalidations, 0);
        registry
            .withdraw_tool_request(
                &tracer,
                &operation("approval-tool"),
                &session("child"),
                UnixMillis::new(2),
            )
            .await
            .unwrap();
        assert!(waiter.answer().is_none());
        assert!(registry.pending_routes(0, 8).routes.is_empty());
        assert_eq!(registry.persistence().held().invalidations, 1);
        assert_eq!(
            registry
                .resolve(
                    &tracer,
                    &operation("approval-tool"),
                    &session("child"),
                    PromptAnswer::Always,
                    None,
                    UnixMillis::new(3),
                )
                .await,
            Err(RegistryError::RequestNotFound)
        );
        assert_eq!(registry.persistence().held().commits, 0);
    });
}

#[test]
fn tool_withdrawal_cannot_retire_a_relationship_approval() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    stable_request_id: operation("approval-relationship"),
                    child_id: session("child"),
                    root_id: session("root"),
                    relationship: relationship("parent", "reparent-operation"),
                    label: content("reparent child"),
                    operation_identity_admitted: true,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            registry
                .withdraw_tool_request(
                    &tracer,
                    &operation("approval-relationship"),
                    &session("child"),
                    UnixMillis::new(2),
                )
                .await,
            Err(RegistryError::StaleRequest)
        );
        assert_eq!(registry.pending_routes(0, 8).total, 1);
        assert_eq!(registry.persistence().held().invalidations, 0);
    });
}

#[test]
fn failed_tool_withdrawal_keeps_a_detached_stale_route_without_cancelling_its_turn() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry.persistence().held().failing_invalidations = 1;
        let waiter = FakeWaiter::waiting_on(42);
        let request = PermissionRequest::new(42, "unavailable action").unwrap();
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .unwrap();
        assert_eq!(
            registry
                .withdraw_tool_request(
                    &tracer,
                    &operation("approval-tool"),
                    &session("child"),
                    UnixMillis::new(2),
                )
                .await,
            Err(RegistryError::CommitFailed)
        );
        assert!(waiter.answer().is_none());
        assert!(registry.state.borrow().bindings[0].worker.is_none());
        assert!(registry.state.borrow().bindings[0].worker_route_detached);
        assert_eq!(
            registry
                .resolve(
                    &tracer,
                    &operation("approval-tool"),
                    &session("child"),
                    PromptAnswer::Always,
                    None,
                    UnixMillis::new(3),
                )
                .await,
            Err(RegistryError::StaleRequest)
        );
        assert_eq!(registry.persistence().held().commits, 0);
        registry
            .invalidate_child(&tracer, &session("child"), Invalidation::Cancelled, UnixMillis::new(4))
            .await
            .unwrap();
        assert!(registry.state.borrow().bindings.is_empty());
    });
}

#[test]
fn real_child_cancellation_still_reaches_a_withdrawing_tool_waiter() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(43);
        let request = PermissionRequest::new(43, "unavailable action").unwrap();
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .unwrap();
        registry.persistence().held().yield_next_invalidation = true;
        let request_id = operation("approval-tool");
        let child_id = session("child");
        let mut withdrawal =
            Box::pin(registry.withdraw_tool_request(&tracer, &request_id, &child_id, UnixMillis::new(2)));
        std::future::poll_fn(|context| {
            assert!(withdrawal.as_mut().poll(context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert!(waiter.answer().is_none());
        registry
            .invalidate_child(&tracer, &child_id, Invalidation::Cancelled, UnixMillis::new(3))
            .await
            .unwrap();
        assert_eq!(waiter.answer(), Some(PromptAnswer::Deny));
        withdrawal.await.unwrap();
        assert!(registry.state.borrow().bindings.is_empty());
        assert_eq!(registry.persistence().held().commits, 0);
    });
}

#[test]
fn capacity_rejection_publishes_no_pending_approval_route() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry.persistence().held().register_error = Some(PersistenceError::CapacityExceeded);

        let refused = registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    stable_request_id: operation("capacity-approval"),
                    child_id: session("child"),
                    root_id: session("root"),
                    relationship: relationship("parent", "capacity-operation"),
                    label: content("reparent child"),
                    operation_identity_admitted: false,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await;
        assert_eq!(refused, Err(RegistryError::CapacityExceeded));
        assert!(registry.state.borrow().bindings.is_empty());
        assert_eq!(registry.pending_revision(), 0);

        let snapshot = registry.pending_routes(0, 8);
        assert_eq!(snapshot.total, 0);
        assert!(snapshot.routes.is_empty());
    });
}

#[test]
fn bounded_pending_route_pages_reach_every_request_beyond_eight_and_clamp_after_resolution() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        for index in 0..10 {
            let request_id = format!("approval-{index:02}");
            let child_id = format!("child-{index:02}");
            registry
                .register_relationship(
                    &tracer,
                    RelationshipRegistration {
                        stable_request_id: operation(&request_id),
                        child_id: session(&child_id),
                        root_id: session("root"),
                        relationship: relationship("parent", &request_id),
                        label: content("reparent child"),
                        operation_identity_admitted: false,
                        timestamp_ms: UnixMillis::new(1),
                    },
                )
                .await
                .expect("the approval registers");
        }

        let first = registry.pending_routes(0, 8);
        assert_eq!(first.total, 10);
        assert_eq!(first.offset, 0);
        assert_eq!(first.previous_offset, None);
        assert_eq!(first.next_offset, Some(8));
        assert_eq!(first.routes.len(), 8);
        assert_eq!(first.routes[0].request_id, operation("approval-00"));
        assert_eq!(first.routes[7].request_id, operation("approval-07"));

        let second = registry.pending_routes(8, 8);
        assert_eq!(second.total, 10);
        assert_eq!(second.offset, 8);
        assert_eq!(second.previous_offset, Some(0));
        assert_eq!(second.next_offset, None);
        assert_eq!(second.routes.len(), 2);
        assert_eq!(second.routes[0].request_id, operation("approval-08"));
        assert_eq!(second.routes[1].request_id, operation("approval-09"));

        let resolved = registry
            .resolve(
                &tracer,
                &operation("approval-08"),
                &session("child-08"),
                PromptAnswer::Deny,
                None,
                UnixMillis::new(11),
            )
            .await
            .expect("the answer lands");
        assert_eq!(resolved, ResolveResult::Accepted);

        let shrunk = registry.pending_routes(8, 8);
        assert_eq!(shrunk.total, 9);
        assert_eq!(shrunk.offset, 8);
        assert_eq!(shrunk.routes.len(), 1);
        assert_eq!(shrunk.routes[0].request_id, operation("approval-09"));

        let last = registry
            .resolve(
                &tracer,
                &operation("approval-09"),
                &session("child-09"),
                PromptAnswer::Deny,
                None,
                UnixMillis::new(12),
            )
            .await
            .expect("the answer lands");
        assert_eq!(last, ResolveResult::Accepted);

        let clamped = registry.pending_routes(8, 8);
        assert_eq!(clamped.total, 8);
        assert_eq!(clamped.offset, 0);
        assert_eq!(clamped.previous_offset, None);
        assert_eq!(clamped.next_offset, None);
        assert_eq!(clamped.routes[0].request_id, operation("approval-00"));
    });
}

#[test]
fn an_answer_naming_another_child_is_refused_before_anything_is_written_down() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    stable_request_id: operation("approval-owned"),
                    child_id: session("child"),
                    root_id: session("root"),
                    relationship: relationship("parent", "owned-operation"),
                    label: content("reparent child"),
                    operation_identity_admitted: false,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await
            .expect("the approval registers");

        let refused = registry
            .resolve(
                &tracer,
                &operation("approval-owned"),
                &session("stranger"),
                PromptAnswer::Once,
                None,
                UnixMillis::new(2),
            )
            .await;
        assert_eq!(refused, Err(RegistryError::WrongChild));
        assert_eq!(registry.persistence().held().commits, 0);
    });
}

#[test]
fn a_repeated_registration_is_a_replay_and_a_reused_id_is_a_conflict() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let registration = || RelationshipRegistration {
            stable_request_id: operation("approval-replay"),
            child_id: session("child"),
            root_id: session("root"),
            relationship: relationship("parent", "replay-operation"),
            label: content("reparent child"),
            operation_identity_admitted: false,
            timestamp_ms: UnixMillis::new(1),
        };
        registry
            .register_relationship(&tracer, registration())
            .await
            .expect("the approval registers");
        registry
            .register_relationship(&tracer, registration())
            .await
            .expect("the replay changes nothing");
        assert_eq!(registry.pending_revision(), 1);
        assert_eq!(registry.persistence().held().registered.len(), 1);

        let conflict = registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    label: content("something else entirely"),
                    ..registration()
                },
            )
            .await;
        assert_eq!(conflict, Err(RegistryError::RequestConflict));
        assert_eq!(registry.pending_revision(), 1);
    });
}

#[test]
fn detaching_worker_routes_retires_them_and_refuses_the_next_one() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(41);
        let request = PermissionRequest::new(41, "mcp_fixture_echo").expect("a permission request");
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .expect("the approval registers");
        registry
            .register_relationship(
                &tracer,
                RelationshipRegistration {
                    stable_request_id: operation("approval-kept"),
                    child_id: session("child"),
                    root_id: session("root"),
                    relationship: relationship("parent", "kept-operation"),
                    label: content("reparent child"),
                    operation_identity_admitted: false,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await
            .expect("the approval registers");

        registry.detach_worker_routes(&tracer);
        let remaining = registry.pending_routes(0, 8);
        assert_eq!(remaining.routes.len(), 1);
        assert_eq!(remaining.routes[0].request_id, operation("approval-kept"));
        assert_eq!(waiter.answer(), None);

        let refused = registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await;
        assert_eq!(refused, Err(RegistryError::RegistryClosed));
    });
}

#[test]
fn an_oversized_grant_offer_cannot_register_a_pending_review() {
    let registry = Registry::new(FakePersistence::default());
    let waiter = FakeWaiter::waiting_on(51);
    waiter.review_pending.set(true);
    let request = PermissionRequest::new(51, "write_file").unwrap();
    let mut registration = tool_registration(&request, &waiter);
    registration.grants = vec![SessionGrant::new("write_file", "/w/note.txt"); AdmissionGrants::MAX_ITEMS + 1];
    let result = futures_executor::block_on(registry.register_tool(&Tracer::disabled(), registration));
    assert_eq!(result, Err(RegistryError::CommitFailed));
    assert!(registry.persistence().held().registered.is_empty());
    assert!(registry.pending_routes(0, 8).routes.is_empty());
}

#[test]
fn a_pending_grant_review_rejects_always_without_consuming_the_route() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(51);
        waiter.review_pending.set(true);
        let request = PermissionRequest::new(51, "write_file").unwrap();
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .unwrap();
        let id = operation("approval-tool");
        let child = session("child");
        let answer = || registry.resolve(&tracer, &id, &child, PromptAnswer::Always, None, UnixMillis::new(2));
        assert_eq!(answer().await.unwrap(), ResolveResult::Rejected);
        assert_eq!(registry.persistence().held().commits, 0);
        assert_eq!(waiter.answer(), None);
        assert_eq!(registry.pending_revision(), 1);

        waiter.review_pending.set(false);
        assert_eq!(answer().await.unwrap(), ResolveResult::Accepted);
        assert_eq!(registry.persistence().held().commits, 1);
        assert_eq!(waiter.answer(), Some(PromptAnswer::Always));
    });
}

#[test]
fn a_worker_route_wakes_only_after_the_answer_is_written_down() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(51);
        let request = PermissionRequest::new(51, "mcp_fixture_echo").expect("a permission request");
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .expect("the approval registers");

        let resolved = registry
            .resolve(
                &tracer,
                &operation("approval-tool"),
                &session("child"),
                PromptAnswer::Always,
                Some("go ahead".to_owned()),
                UnixMillis::new(2),
            )
            .await
            .expect("the answer lands");
        assert_eq!(resolved, ResolveResult::Accepted);
        assert_eq!(registry.persistence().held().commits, 1);
        assert_eq!(waiter.answer(), Some(PromptAnswer::Always));
        assert_eq!(registry.pending_revision(), 2);
        assert!(registry.pending_routes(0, 8).routes.is_empty());
    });
}

#[test]
fn a_refused_commit_leaves_the_worker_route_blocked_and_still_pending() {
    futures_executor::block_on(async {
        let tracer = Tracer::disabled();
        let registry = Registry::new(FakePersistence::default());
        let waiter = FakeWaiter::waiting_on(61);
        let request = PermissionRequest::new(61, "mcp_fixture_echo").expect("a permission request");
        registry
            .register_tool(&tracer, tool_registration(&request, &waiter))
            .await
            .expect("the approval registers");
        registry.persistence().held().commit_error = Some(PersistenceError::CapacityExceeded);

        let refused = registry
            .resolve(
                &tracer,
                &operation("approval-tool"),
                &session("child"),
                PromptAnswer::Always,
                None,
                UnixMillis::new(2),
            )
            .await;
        assert_eq!(refused, Err(RegistryError::CapacityExceeded));
        assert_eq!(waiter.answer(), None);
        assert_eq!(registry.pending_routes(0, 8).routes.len(), 1);
        assert_eq!(registry.pending_revision(), 1);
    });
}

#[test]
fn a_trace_identifier_is_cut_on_a_character_boundary() {
    assert_eq!(trace_id("short"), "short");
    let ascii = "a".repeat(80);
    assert_eq!(trace_id(&ascii).len(), TRACE_ID_BYTES);
    let wide = "\u{4e16}".repeat(40);
    assert_eq!(trace_id(&wide), "\u{4e16}".repeat(21));
}

#[test]
fn a_page_offset_lands_on_a_page_boundary_and_never_past_the_last_page() {
    assert_eq!(pending_route_page_offset(0, 40, 8), 0);
    assert_eq!(pending_route_page_offset(10, 40, 0), 0);
    assert_eq!(pending_route_page_offset(10, 5, 8), 0);
    assert_eq!(pending_route_page_offset(10, 9, 8), 8);
    assert_eq!(pending_route_page_offset(10, 40, 8), 8);
    assert_eq!(pending_route_page_offset(16, 40, 8), 8);
}
