use super::super::fixture::{Borrowed, Host, Resume, adopt, child, seed};
use super::*;
use crate::subagent_execution::{
    tool_host_runtime::{
        ChildRunner,
        harness::{Harness, access, preferences, resume, session, store_holding},
        runtime::{Runtime, RuntimeBackend},
    },
    turn_context::TurnUsage,
};
use futures_executor::block_on;
use std::{cell::Cell, rc::Rc};
use trogonai_harness_session::child_store::ChildStoreError;
use trogonai_harness_subagent::authority::persistence::{AuthorityPersistence, NativeAuthorityPersistence};
use trogonai_harness_subagent::communication_store::SaveError;
use trogonai_harness_subagent::create_store::persistence::{NativeReservationPersistence, ReservationTransaction};
use trogonai_harness_subagent::scheduler_persistence::LedgerRecords;
use trogonai_harness_subagent::{
    AdmissionSnapshot, QueuedMessage,
    authority::{HostAuthority, HostAuthorityInput, HostResolveError, HostResolver},
    command::Command,
    execution::{recovery::RunOutcome, services::ServiceError},
    tool_host::options::{CatalogSnapshotResolver, Defaults, ExecuteOptions},
};
use trogonai_harness_subagent::{
    approval_persistence::DurableRegistry,
    approval_registry::PersistedApproval,
    communication::{
        AdmissionGrants, ApprovalInput, ApprovalResponse, ApprovalStatus, ApprovalSubject, DeliveryContent,
        DeliveryPayload, PreparedFingerprint, TerminalState,
    },
    communication_manager,
    execution::{
        services::ControlError,
        work::{WorkOutcome, admit_work, finish_work},
    },
    name::OperationId,
    notification::NotificationPolicy,
    parent_delivery_projector::Projector,
    queue::QueueStatus,
    scheduler_persistence::SchedulerPersistence,
};
use trogonai_harness_subagent::{execution::recovery::ChildResult, manager::Manager};
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::{
    ToolCallId, UserTurn, config::ConversationLanguage, history::AssistantHistoryTurn, time::UnixMillis,
};

struct Forward<'a> {
    native: NativeOrdinaryExecutionPersistence<'a>,
    resumes: Rc<Cell<usize>>,
    ledger_calls: Rc<Cell<usize>>,
    ledger_fault: Rc<Cell<Option<LedgerFault>>>,
}
#[async_trait::async_trait(?Send)]
impl OrdinaryExecutionPersistence for Forward<'_> {
    async fn resume(
        &self,
        id: &SessionId,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
    ) -> Result<Box<dyn OrdinarySessionResource + '_>, WritableResumeError> {
        self.resumes.set(self.resumes.get() + 1);
        self.native.resume(id, access, host).await
    }
    async fn list(&self, host: &SessionHost<'_>) -> Vec<SessionSummary> {
        self.native.list(host).await
    }
    async fn open_subagent_control_read_only(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError> {
        self.native.open_subagent_control_read_only(id).await
    }
    async fn open_subagent_control_writable(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError> {
        self.native.open_subagent_control_writable(id).await
    }
    async fn open_communication(&self, id: &SessionId) -> Result<Box<dyn LedgerScope>, SubagentControlError> {
        Ok(Box::new(ForwardLedger {
            inner: self.native.open_communication(id).await?,
            calls: Rc::clone(&self.ledger_calls),
            fault: Rc::clone(&self.ledger_fault),
        }))
    }
    async fn stop_notifications(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<(), trogonai_harness_subagent::communication_manager::Error> {
        self.native.stop_notifications(host, id).await
    }
}

#[test]
fn per_call_runtime_drives_forwarded_ordinary_queue_and_replays_without_another_turn() {
    forwarded_queue(false, false);
}

#[test]
fn forwarding_issuer_external_busy_recovers_the_original_queue_once() {
    forwarded_queue(true, false);
}

#[test]
fn forwarding_issuer_cancellation_while_external_busy_cannot_replay_work() {
    forwarded_queue(true, true);
}

fn forwarded_queue(external_busy: bool, cancel_while_busy: bool) {
    struct Authority;
    impl HostResolver for Authority {
        fn resolve(&self, root: &SessionId) -> Result<HostAuthority, HostResolveError> {
            assert_eq!(root.as_str(), "parent");
            Ok(HostAuthority::capture(HostAuthorityInput {
                tools: Vec::new(),
                integrations: Vec::new(),
                rules: trogonai_harness_permissions::PermissionRuleSet::new(Vec::new()),
                grants: trogonai_harness_permissions::SessionGrants::new(),
                permission_state: trogonai_harness_permissions::SessionPermissions::new(),
                mcp_view: None,
            }))
        }
    }
    struct Runner(Cell<usize>);
    #[async_trait::async_trait(?Send)]
    impl ChildRunner for Runner {
        async fn run(
            &self,
            turn: &mut TurnContext<'_>,
            message: QueuedMessage,
            admission: AdmissionSnapshot,
            cancel: &trogonai_harness_host::CancelToken,
            _: &mut Option<Box<dyn LedgerScope>>,
        ) -> Result<RunOutcome, ServiceError> {
            assert!(!cancel.is_cancelled());
            assert_eq!(admission.parent_id.as_str(), "parent");
            assert_eq!(message.content, "ordinary child work");
            assert_eq!(admission.model, preferences().model);
            self.0.set(self.0.get() + 1);
            let work = turn.active_work_id().expect("admitted work").clone();
            let reply = trogonai_harness_session::reply_usage::ReplyUsage {
                id: turn.new_reply_usage_id(),
                usage: trogonai_harness_types::ProviderUsage {
                    input_tokens: Some(17),
                    output_tokens: Some(5),
                    ..Default::default()
                },
            };
            for receipt in [reply.clone(), reply] {
                turn.record_reply_usage(receipt)
                    .await
                    .map_err(|_| ServiceError::ProviderFailed)?;
            }
            turn.commit(
                &work,
                AssistantHistoryTurn::new(UserTurn::new(message.content), "ordinary child completed").into(),
                TurnUsage {
                    total_input_tokens: 17,
                    total_output_tokens: 5,
                },
            )
            .await
            .map_err(|_| ServiceError::ProviderFailed)?;
            Ok(RunOutcome::Completed)
        }
    }
    fn command(value: serde_json::Value) -> Command {
        let trogonai_harness_tools::subagent::Call::Command(command) =
            trogonai_harness_tools::subagent::decode_call(&serde_json::json!({"command":value})).expect("command")
        else {
            panic!("ordinary command")
        };
        command
    }
    fn options(invocation: &str) -> ExecuteOptions<'static> {
        let preferences = preferences();
        ExecuteOptions {
            caller_id: session("parent"),
            invocation_id: ToolCallId::new(invocation).expect("invocation"),
            parent_permission_mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
            root_user_intent_context: None,
            root_user_evidence: None,
            defaults: Defaults {
                provider: trogonai_harness_types::ProviderId::Gateway,
                model: preferences.model,
                effort: preferences.effort,
                fast_mode: false,
                service_tier: preferences.service_tier,
                conversation_language: ConversationLanguage::default(),
            },
            max_result_bytes: 16_384,
            timestamp_ms: UnixMillis::new(100),
            relationship_approval_id: None,
            identity_epoch: None,
            progress: None,
            model_override_resolver: Box::new(CatalogSnapshotResolver::none()),
        }
    }

    let harness = Harness::new();
    let sessions = store_holding(&["parent"], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let resumes = Rc::new(Cell::new(0));
    let ledger_calls = Rc::new(Cell::new(0));
    let mut backend = RuntimeBackend::native(&sessions, &start);
    backend.ordinary = Rc::new(Forward {
        native: NativeOrdinaryExecutionPersistence::new(&sessions),
        resumes: Rc::clone(&resumes),
        ledger_calls: Rc::clone(&ledger_calls),
        ledger_fault: Rc::new(Cell::new(None)),
    });
    let runner = Runner(Cell::new(0));
    let runtime = Runtime::with_backend(backend, &host, session("parent"), &Authority);
    let resume = resume();
    let access = access(&resume, &start);
    block_on(async {
        let created = runtime
            .execute_owned(
                &runner,
                &access,
                &mut command(serde_json::json!({
                    "create":{"name":"worker","mode":"persistent"}
                })),
                options("create"),
            )
            .await;
        let created: serde_json::Value = serde_json::from_str(&created).expect("receipt");
        assert_eq!(created["ok"], true, "{created}");
        let child = created["child_id"].as_str().expect("created child");
        let configured = runtime
            .execute_owned(
                &runner,
                &access,
                &mut command(serde_json::json!({
                    "configure":{"id":child,"name":"reviewed-worker","permission_mode":"ask"}
                })),
                options("configure"),
            )
            .await;
        assert!(configured.contains("\"ok\":true"), "{configured}");

        let epoch = runtime
            .issue_operation_identity(
                "send",
                trogonai_harness_subagent::operation::OperationIdentitySource::Model,
            )
            .await
            .expect("identity");
        let mut send_options = options("send");
        send_options.identity_epoch = std::num::NonZeroU64::new(epoch);
        let mut send = command(serde_json::json!({
            "message":{"send":{"id":child,"content":"ordinary child work"}}
        }));
        let child_id = session(child);
        let competing_issuer = NativeOrdinaryExecutionPersistence::new(&sessions);
        let competitor = if external_busy {
            Some(
                competing_issuer
                    .resume(&child_id, &access, &host)
                    .await
                    .expect("competing canonical writer"),
            )
        } else {
            None
        };
        let sent = runtime
            .execute_owned(&runner, &access, &mut send, send_options.clone())
            .await;
        assert!(sent.contains("\"ok\":true"), "{sent}");
        let original = sessions.read_control(&child_id).await.unwrap().unwrap();
        assert_eq!(original.queue.len(), 1);
        let original_work = original.queue[0].id.clone();
        let original_replays = original.operations.clone();
        let reservations = NativeReservationPersistence::new(&sessions);
        let reserved = reservations
            .open(&session("parent"))
            .await
            .unwrap()
            .lock(&host)
            .await
            .unwrap()
            .load_optional()
            .await
            .unwrap()
            .unwrap();
        if external_busy {
            assert_eq!(runner.0.get(), 0, "busy writer prevents provider/tool effects");
            assert_eq!(ledger_calls.get(), 0, "busy resume never borrows a ledger");
            assert_eq!(original.queue[0].status, QueueStatus::Pending);
            let services = runtime.services(&runner);
            let mut owner = runtime.owner_value(&services);
            owner.start(&child_id, false).unwrap();
            assert_eq!(
                owner.join(&child_id, &access, &host).await,
                Ok(ChildResult::ExternalBusy)
            );
            let report = owner
                .recover_tree(&access, &host, &session("parent"), UnixMillis::new(110))
                .await
                .unwrap();
            assert_eq!(report.sessions_external_busy, 1);
            assert_eq!(report.sessions_failed, 0);
            assert!(!report.fully_reconciled());
            assert_eq!(sessions.read_control(&child_id).await.unwrap().unwrap(), original);
            assert!(
                runtime
                    .parent_projector()
                    .prepare(&host, &session("parent"))
                    .await
                    .is_none()
            );
            if cancel_while_busy {
                let mut control = crate::subagent_execution::owner::ControlAccess::without_registry();
                assert_eq!(
                    owner
                        .cancel(
                            &mut control,
                            &host,
                            &child_id,
                            "parent stopped queued work",
                            UnixMillis::new(111)
                        )
                        .await,
                    Ok(1)
                );
                let cancelled = sessions.read_control(&child_id).await.unwrap().unwrap();
                assert_eq!(cancelled.queue[0].status, QueueStatus::Cancelled);
                assert_eq!(cancelled.operations, original_replays);
            }
            drop(owner);
            drop(competitor);
            let mut recovered = runtime.owner_value(&services);
            let report = recovered
                .recover_tree(&access, &host, &session("parent"), UnixMillis::new(112))
                .await
                .unwrap();
            assert!(report.fully_reconciled(), "{report:?}");
            assert_eq!(report.work_interrupted, usize::from(!cancel_while_busy));
            recovered.start(&child_id, true).unwrap();
            assert_eq!(
                recovered.join(&child_id, &access, &host).await,
                Ok(if cancel_while_busy {
                    ChildResult::NoWork
                } else {
                    ChildResult::Idle
                })
            );
            assert!(
                ledger_calls.get() > 0,
                "recovery and execution use the forwarded ledger"
            );
        } else {
            assert_eq!(resumes.get(), 1, "execution uses the injected ordinary issuer");
        }
        let expected_runs = usize::from(!cancel_while_busy);
        assert_eq!(runner.0.get(), expected_runs);
        let completed = sessions.read_control(&child_id).await.unwrap().unwrap();
        assert_eq!(completed.queue.len(), 1);
        assert_eq!(completed.queue[0].id, original_work);
        assert_eq!(
            completed.operations, original_replays,
            "original replay fingerprint is retained"
        );
        assert_eq!(
            completed.queue[0].status,
            if cancel_while_busy {
                QueueStatus::Cancelled
            } else {
                QueueStatus::Completed
            }
        );
        let replay = runtime
            .execute_owned(&runner, &access, &mut send, send_options.clone())
            .await;
        assert!(replay.contains("\"ok\":true"), "{replay}");
        assert_eq!(runner.0.get(), expected_runs, "retired send must not execute again");
        let mut conflicting = command(serde_json::json!({"message":{"send":{"id":child,"content":"different work"}}}));
        let conflict = runtime
            .execute_owned(&runner, &access, &mut conflicting, send_options)
            .await;
        assert!(conflict.contains("\"error_code\":\"operation_conflict\""), "{conflict}");
        assert_eq!(sessions.read_control(&child_id).await.unwrap().unwrap(), completed);
        let after = reservations
            .open(&session("parent"))
            .await
            .unwrap()
            .lock(&host)
            .await
            .unwrap()
            .load_optional()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after, reserved,
            "reservation and identity are not reissued by recovery or replay"
        );
        let native = NativeOrdinaryExecutionPersistence::new(&sessions);
        let writer = native.resume(&child_id, &access, &host).await.unwrap();
        assert_eq!(writer.state().history.turns().len(), expected_runs);
        assert_eq!(writer.state().reply_usage.receipts().len(), expected_runs);
        assert_eq!(
            writer.state().total_input_tokens,
            if cancel_while_busy { 0 } else { 17 }
        );
        assert_eq!(
            writer.state().total_output_tokens,
            if cancel_while_busy { 0 } else { 5 }
        );
        assert_eq!(
            writer.state().last_subagent_work_id.as_ref().map(|id| id.as_str()),
            (!cancel_while_busy).then_some(original_work.as_str())
        );
        drop(writer);
        let projector = runtime.parent_projector();
        if cancel_while_busy {
            assert!(
                projector.prepare(&host, &session("parent")).await.is_none(),
                "never admitted work has no captured notification promise"
            );
            return;
        }
        let delivery = projector
            .prepare(&host, &session("parent"))
            .await
            .expect("terminal delivery after recovery");
        let retry = projector
            .prepare(&host, &session("parent"))
            .await
            .expect("unacknowledged retry");
        assert_eq!(delivery, retry, "failed parent boundary retains the same delivery");
        projector.acknowledge(&host, &delivery.acknowledgements).await;
        projector.acknowledge(&host, &delivery.acknowledgements).await;
        assert!(projector.prepare(&host, &session("parent")).await.is_none());
        let inspected = runtime
            .execute_owned(
                &runner,
                &access,
                &mut command(serde_json::json!({
                    "inspect":{"id":child,"sections":["status","messages"],"wait":{"until":"settled","timeout_ms":5}}
                })),
                options("inspect"),
            )
            .await;
        assert!(!inspected.contains("wait_timed_out"), "{inspected}");
        assert!(inspected.contains("ordinary child completed"), "{inspected}");
        assert!(inspected.contains("\"history_len\":1"), "{inspected}");
    });
}

#[test]
fn injected_local_issuer_resumes_the_canonical_writer_for_execution_and_recovery() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    let manager = Manager::new(&borrowed.store);
    seed(&borrowed, &held, &["parent", "child"]);
    adopt(&manager, &held, "parent", "child");
    let resumes = Rc::new(Cell::new(0));
    let backend = Rc::new(Forward {
        native: NativeOrdinaryExecutionPersistence::new(&borrowed.store),
        resumes: Rc::clone(&resumes),
        ledger_calls: Rc::new(Cell::new(0)),
        ledger_fault: Rc::new(Cell::new(None)),
    });
    let mut owner = super::super::Owner::with_persistence(backend, &manager, &borrowed.services, None);
    owner.start(&child("child"), false).expect("start");
    assert_eq!(
        block_on(owner.join(&child("child"), &resume.as_access(), &held.as_host())),
        Ok(ChildResult::NoWork)
    );
    assert_eq!(resumes.get(), 1);
    let report = block_on(owner.recover(
        &resume.as_access(),
        &held.as_host(),
        trogonai_harness_types::time::UnixMillis::new(9),
    ));
    assert!(report.fully_reconciled());
    assert!(resumes.get() > 1);
}
#[test]
fn injected_control_scopes_preserve_read_only_authority_and_fresh_writes() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let manager = Manager::new(&borrowed.store);
    seed(&borrowed, &held, &["parent", "child"]);
    adopt(&manager, &held, "parent", "child");
    super::super::fixture::queue(&manager, &held, "parent", "child");
    let backend = Forward {
        native: NativeOrdinaryExecutionPersistence::new(&borrowed.store),
        resumes: Rc::new(Cell::new(0)),
        ledger_calls: Rc::new(Cell::new(0)),
        ledger_fault: Rc::new(Cell::new(None)),
    };
    block_on(async {
        let id = child("child");
        let mut read = backend.open_subagent_control_read_only(&id).await.expect("read scope");
        let mut record = read.load().await.expect("attached control");
        assert!(read.save(&record).await.is_err(), "read authority cannot write");
        let mut write = backend.open_subagent_control_writable(&id).await.expect("write scope");
        let host = held.as_host();
        let lock = write
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .expect("canonical lock");
        trogonai_harness_subagent::execution::work::cancel_work(
            &mut record,
            "cancelled",
            trogonai_harness_types::time::UnixMillis::new(9),
        )
        .expect("valid cancellation transition");
        write.save(&record).await.expect("save through typed authority");
        assert_eq!(read.load().await.expect("fresh read").generation, record.generation);
        drop(lock);
    });
}
#[derive(Clone, Copy)]
enum LedgerFault {
    BusyBeforeSave,
    IndeterminateAfterSave,
}

struct ForwardLedger {
    inner: Box<dyn LedgerScope>,
    calls: Rc<Cell<usize>>,
    fault: Rc<Cell<Option<LedgerFault>>>,
}
#[async_trait::async_trait(?Send)]
impl trogonai_harness_subagent::scheduler_persistence::LedgerRecords for ForwardLedger {
    async fn load_optional(
        &mut self,
    ) -> Result<
        Option<trogonai_harness_subagent::communication::Ledger>,
        trogonai_harness_subagent::communication_store::LoadError,
    > {
        self.calls.set(self.calls.get() + 1);
        self.inner.load_optional().await
    }
    async fn load(
        &mut self,
    ) -> Result<
        trogonai_harness_subagent::communication::Ledger,
        trogonai_harness_subagent::communication_store::LoadError,
    > {
        self.calls.set(self.calls.get() + 1);
        self.inner.load().await
    }
    async fn save(
        &mut self,
        ledger: &trogonai_harness_subagent::communication::Ledger,
    ) -> Result<(), trogonai_harness_subagent::communication_store::SaveError> {
        self.calls.set(self.calls.get() + 1);
        let fault = self.fault.get();
        if matches!(fault, Some(LedgerFault::BusyBeforeSave)) {
            return Err(SaveError::Child(ChildStoreError::LockBusy));
        }
        self.inner.save(ledger).await?;
        if matches!(fault, Some(LedgerFault::IndeterminateAfterSave)) {
            return Err(SaveError::Child(ChildStoreError::CommitIndeterminate));
        }
        Ok(())
    }
}
#[async_trait::async_trait(?Send)]
impl LedgerScope for ForwardLedger {
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<
        Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerLock>,
        trogonai_harness_subagent::communication_store::LockError,
    > {
        self.calls.set(self.calls.get() + 1);
        self.inner.acquire_lock(clock, timer, cancel).await
    }
}
#[test]
fn forwarding_issuer_busy_approval_cancellation_recovers_original_authority_and_delivery() {
    cancellation_reconciliation(LedgerFault::BusyBeforeSave);
}

#[test]
fn forwarding_issuer_indeterminate_approval_cleanup_reconciles_without_duplicate_delivery() {
    cancellation_reconciliation(LedgerFault::IndeterminateAfterSave);
}

fn cancellation_reconciliation(fault: LedgerFault) {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let host = held.as_host();
    let resume = Resume::new(&held);
    let access = resume.as_access();
    let manager = Manager::new(&borrowed.store);
    seed(&borrowed, &held, &["parent", "child"]);
    adopt(&manager, &held, "parent", "child");
    super::super::fixture::queue(&manager, &held, "parent", "child");
    let ledger_fault = Rc::new(Cell::new(None));
    let ledger_calls = Rc::new(Cell::new(0));
    let issuer = Rc::new(Forward {
        native: NativeOrdinaryExecutionPersistence::new(&borrowed.store),
        resumes: Rc::new(Cell::new(0)),
        ledger_calls: Rc::clone(&ledger_calls),
        ledger_fault: Rc::clone(&ledger_fault),
    });
    block_on(async {
        let id = child("child");
        let mut scope = issuer.open_subagent_control_writable(&id).await.unwrap();
        let lock = scope
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .unwrap();
        let mut record = scope.load().await.unwrap();
        let work = record.queue[0].id.clone();
        admit_work(&mut record, 0, UnixMillis::new(2)).unwrap();
        finish_work(&mut record, &work, WorkOutcome::AwaitingApproval, UnixMillis::new(3)).unwrap();
        scope.save(&record).await.unwrap();
        drop(lock);
        let approval = ApprovalInput {
            id: OperationId::new("approval").unwrap(),
            child_id: id.clone(),
            root_id: child("parent"),
            subject: ApprovalSubject::Tool {
                work_id: work.clone(),
                command: None,
                repository_git_programs: None,
                file: None,
                grants: AdmissionGrants::new(vec![trogonai_harness_permissions::SessionGrant::new(
                    "read_file",
                    "/projects/trogonai/protected.txt",
                )])
                .unwrap(),
            },
            prepared_fingerprint: PreparedFingerprint::from_hash(ContentHash::from_bytes([9; 32])),
            label: DeliveryContent::new("one protected operation").unwrap(),
            explanation: None,
            created_at_ms: UnixMillis::new(4),
        };
        let registry = DurableRegistry::new(&borrowed.store, &host);
        registry
            .register(PersistedApproval {
                input: &approval,
                operation_identity_admitted: false,
            })
            .await
            .unwrap();
        communication_manager::Manager::new(&borrowed.store)
            .capture_work_policy(
                &host,
                &id,
                &work,
                NotificationPolicy::validated(Default::default()).unwrap(),
                UnixMillis::new(4),
            )
            .await
            .unwrap();
        let original = borrowed.store.read_ledger(&id).await.unwrap();
        let authority = NativeAuthorityPersistence::new(&borrowed.store);
        let original_root = authority.load_authority(&child("parent")).await.unwrap();
        assert_eq!(original.approvals()[0].status(), ApprovalStatus::Pending);
        let competitor = issuer.resume(&id, &access, &host).await.unwrap();
        let control_lock = scope
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .unwrap();
        let mut owner = super::super::Owner::with_persistence(issuer.clone(), &manager, &borrowed.services, None);
        let mut control = crate::subagent_execution::owner::ControlAccess::without_registry();
        assert_eq!(
            registry
                .commit_response(
                    &ApprovalResponse {
                        request_id: approval.id.clone(),
                        child_id: id.clone(),
                        decision: trogonai_harness_permissions::PromptAnswer::Once,
                        timestamp_ms: UnixMillis::new(5),
                    },
                    approval.identity_fingerprint()
                )
                .await,
            Err(trogonai_harness_subagent::approval_persistence::DurableError::LockBusy),
            "a competing canonical control transaction cannot grant authority"
        );
        assert_eq!(
            owner
                .cancel(&mut control, &host, &id, "parent cancelled", UnixMillis::new(5))
                .await,
            Err(ControlError::ControlLockBusy)
        );
        assert_eq!(scope.load().await.unwrap(), record);
        assert_eq!(borrowed.store.read_ledger(&id).await.unwrap(), original);
        drop(control_lock);
        ledger_fault.set(Some(fault));
        assert_eq!(
            owner
                .cancel(&mut control, &host, &id, "parent cancelled", UnixMillis::new(6))
                .await,
            Ok(1)
        );
        let cancelled = scope.load().await.unwrap();
        assert_eq!(cancelled.queue[0].status, QueueStatus::Cancelled);
        assert_eq!(cancelled.queue[0].id, work);
        let interrupted_ledger = borrowed.store.read_ledger(&id).await.unwrap();
        let terminal_count = interrupted_ledger
            .deliveries()
            .iter()
            .filter(|delivery| matches!(delivery.payload, DeliveryPayload::Terminal(TerminalState::Cancelled)))
            .count();
        match fault {
            LedgerFault::BusyBeforeSave => {
                assert_eq!(interrupted_ledger.approvals()[0].status(), ApprovalStatus::Pending);
                assert_eq!(terminal_count, 0, "refused ledger save has no durable effect");
            }
            LedgerFault::IndeterminateAfterSave => {
                assert_eq!(interrupted_ledger.approvals()[0].status(), ApprovalStatus::Cancelled);
                assert_eq!(terminal_count, 1, "lost save result retains its canonical effect");
            }
        }
        let incomplete = owner
            .recover_tree(&access, &host, &child("parent"), UnixMillis::new(7))
            .await
            .unwrap();
        assert_eq!(incomplete.sessions_external_busy, 1);
        assert_eq!(incomplete.sessions_failed, 0);
        assert!(!incomplete.fully_reconciled());
        drop(competitor);
        ledger_fault.set(None);
        drop(owner);
        let mut recovered = super::super::Owner::with_persistence(issuer.clone(), &manager, &borrowed.services, None);
        for timestamp in [8, 9] {
            let report = recovered
                .recover_tree(&access, &host, &child("parent"), UnixMillis::new(timestamp))
                .await
                .unwrap();
            assert!(report.fully_reconciled(), "{report:?}");
            assert_eq!(report.work_completed, 0);
            assert_eq!(report.work_interrupted, 0);
        }
        recovered.start(&id, true).unwrap();
        assert_eq!(recovered.join(&id, &access, &host).await, Ok(ChildResult::NoWork));
        let repaired = borrowed.store.read_ledger(&id).await.unwrap();
        let stored = &repaired.approvals()[0];
        assert_eq!(stored.status(), ApprovalStatus::Cancelled);
        assert_eq!(stored.id, approval.id);
        assert_eq!(stored.prepared_fingerprint, approval.prepared_fingerprint);
        assert_eq!(stored.identity_fingerprint, approval.identity_fingerprint());
        assert_eq!(stored.subject, approval.subject);
        assert_eq!(
            repaired
                .deliveries()
                .iter()
                .filter(|delivery| matches!(delivery.payload, DeliveryPayload::Terminal(TerminalState::Cancelled)))
                .count(),
            1
        );
        assert!(
            registry
                .commit_response(
                    &ApprovalResponse {
                        request_id: approval.id.clone(),
                        child_id: id.clone(),
                        decision: trogonai_harness_permissions::PromptAnswer::Always,
                        timestamp_ms: UnixMillis::new(10),
                    },
                    approval.identity_fingerprint()
                )
                .await
                .is_err(),
            "cancelled authority must not grant approval"
        );
        assert_eq!(borrowed.store.read_ledger(&id).await.unwrap(), repaired);
        let current_root = authority.load_authority(&child("parent")).await.unwrap();
        assert_eq!(current_root.grants, original_root.grants);
        assert_eq!(
            current_root.generation, original_root.generation,
            "late Always answer cannot create a root grant or advance authority generation"
        );
        assert_eq!(scope.load().await.unwrap(), cancelled);
        let writer = issuer.resume(&id, &access, &host).await.unwrap();
        assert!(writer.state().history.turns().is_empty());
        assert_eq!(writer.state().total_input_tokens, 0);
        assert_eq!(writer.state().total_output_tokens, 0);
        assert_eq!(
            writer.state().permission_state,
            trogonai_harness_permissions::SessionPermissions::new()
        );
        drop(writer);
        let projector = Projector::new(&borrowed.store);
        let prepared = projector.prepare(&host, &child("parent")).await.unwrap();
        assert_eq!(projector.prepare(&host, &child("parent")).await.unwrap(), prepared);
        projector.acknowledge(&host, &prepared.acknowledgements).await;
        projector.acknowledge(&host, &prepared.acknowledgements).await;
        assert!(projector.prepare(&host, &child("parent")).await.is_none());
        assert!(ledger_calls.get() > 0);
    });
}

#[test]
fn local_ledger_forwarding_preserves_locked_fresh_load_and_save() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    seed(&borrowed, &held, &["parent", "child"]);
    let calls = Rc::new(Cell::new(0));
    block_on(async {
        let native = NativeOrdinaryExecutionPersistence::new(&borrowed.store);
        let mut ledger = ForwardLedger {
            inner: native.open_communication(&child("child")).await.expect("scope"),
            calls: Rc::clone(&calls),
            fault: Rc::new(Cell::new(None)),
        };
        let host = held.as_host();
        let guard = ledger
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .expect("lock");
        let record = ledger
            .load_optional()
            .await
            .expect("load")
            .unwrap_or_else(|| trogonai_harness_subagent::communication::Ledger::new(child("child")));
        ledger.save(&record).await.expect("save");
        assert_eq!(ledger.load().await.expect("fresh load"), record);
        drop(guard);
    });
    assert_eq!(calls.get(), 4);
}
