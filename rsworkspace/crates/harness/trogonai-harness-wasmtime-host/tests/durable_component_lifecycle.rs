//! Public built-guest durable lifecycle contract, with the existing real dispatcher.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

mod support;

#[path = "support/durable_unbound_suspension.rs"]
mod unbound_suspension_red_tests;

#[path = "support/durable_unbound_upgrade.rs"]
mod unbound_upgrade_red_tests;

#[path = "support/durable_bound_lifecycle.rs"]
mod durable_bound_lifecycle;

#[path = "support/residency_lifecycle.rs"]
mod residency_lifecycle_tests;

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use std::os::unix::fs::DirBuilderExt;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{
    DeliveryId, DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalOperationId,
    ExternalTransport, ExternalTransportError, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalToolResult};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::{JournalId, JournalStore, LoadBounds};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock, open_private_dir};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{
    ContentHash, FinishReason, ModelId, PersistedToolStatus, ProviderCompletion, SessionId, ToolCall, ToolCallId,
    ToolName, UnixMillis,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    config_store, host_tools, prompt_history, result_store, session_store, workspace,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types as tool_types;
use trogonai_harness_wasmtime_host::durable_embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, PermissionChoice, SessionEvent,
};
use trogonai_harness_wasmtime_host::durable_embed::exports::trogonstack::trogonai::durable_worker_v1::{
    LifecycleError, Restoration,
};
use trogonai_harness_wasmtime_host::durable_embed::trogonstack::trogonai::durable_journal_v1 as journal;
use trogonai_harness_wasmtime_host::durable_journal::JournalGrant;
use trogonai_harness_wasmtime_host::{
    Capability, HostPolicy, HostProviderBackend, HostState, StoreScope, durable_embed, durable_embed_linker, engine,
    store,
};
use wasmtime::StoreContextMut;
use wasmtime::component::Resource;
use wasmtime::component::{Component, ResourceAny, Source, StreamConsumer, StreamResult};

const OPEN: &[u8] = br#"{"defaultModel":"rust/test1"}"#;
const ARGUMENTS: &str = r#"{"request":"exact read-only request"}"#;
const RESULT: &str = "external result applied once";

fn journal_id() -> JournalId {
    JournalId::new("durable-component").unwrap()
}
fn producer() -> ProducerId {
    ProducerId::new("controlled-read-service").unwrap()
}
fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("pending-read-1").unwrap(),
        call: ToolCall::local(
            ToolCallId::new("call-read-1").unwrap(),
            ToolName::new("remote_read").unwrap(),
            ARGUMENTS.to_owned(),
        ),
        request_digest: ContentHash::of(b"controlled-read-service/exact read-only request"),
    }
}
fn result() -> JournalToolResult {
    JournalToolResult::new(
        operation().call.id,
        operation().call.name,
        PersistedToolStatus::Success,
        RESULT.to_owned(),
        Vec::new(),
    )
}
#[derive(Clone)]
struct StoreFixture {
    store: Arc<DurableJournalStore>,
    clock: Arc<SystemClock>,
    timer: Arc<BlockingTimer>,
}

impl StoreFixture {
    fn new(private: PrivateStore) -> Self {
        let clock = Arc::new(SystemClock::new());
        let timer = Arc::new(BlockingTimer);
        let store = Arc::new(
            DurableJournalStore::new(
                private,
                clock.clone(),
                timer.clone(),
                CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .unwrap(),
        );
        Self { store, clock, timer }
    }
}

impl std::ops::Deref for StoreFixture {
    type Target = Arc<DurableJournalStore>;
    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

fn native_store(path: &Path) -> StoreFixture {
    StoreFixture::new(PrivateStore::new(open_private_dir(path).unwrap()))
}
async fn claim(
    storage: &dyn HandoffStore,
    predecessor: Option<trogonai_harness_host::journal::JournalEpoch>,
    worker: &str,
) -> WorkerClaim {
    storage
        .claim(ClaimRequest {
            journal_id: journal_id(),
            worker: WorkerId::new(worker).unwrap(),
            predecessor,
            deadline: UnixMillis::from_system_time(SystemClock::new().now() + Duration::from_secs(120)).unwrap(),
            recovery_limit: RecoveryLimit::new(4).unwrap(),
        })
        .await
        .unwrap()
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let path = base.join(format!(
                "trogonai-durable-component-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("private component fixture directory: {error}"),
            }
        }
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[derive(Default)]
struct Activity {
    deny_session: AtomicBool,
    requests: Mutex<Vec<ProviderRequest>>,
    calls: Mutex<Vec<host_tools::ToolCall>>,
    token: Mutex<Option<CancelToken>>,
    live: AtomicUsize,
    dropped: AtomicUsize,
    remote_dispatches: AtomicUsize,
    admitted: AtomicUsize,
    streams: AtomicUsize,
    inbox_failures: Mutex<Vec<String>>,
}
impl Activity {
    /// Keeps what the guest cannot be told, so a failed wait can name it.
    fn inbox_failed(&self, step: &str, error: &dyn std::error::Error) -> host_tools::ToolError {
        self.inbox_failures.lock().unwrap().push(format!("{step}: {error}"));
        host_tools::ToolError::Failed
    }
}
struct Pending(Arc<Activity>);
impl Drop for Pending {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}
struct ToolHost {
    activity: Arc<Activity>,
    registration: Option<(Arc<DurableJournalStore>, WorkerClaim)>,
}
impl HostPolicy for ToolHost {
    fn config_access(&self) -> Result<(), config_store::ConfigError> {
        Ok(())
    }
    fn session_access(&self) -> Result<(), session_store::SessionError> {
        if self.activity.deny_session.load(Ordering::SeqCst) {
            return Err(session_store::SessionError::NotFound);
        }
        Ok(())
    }
    fn history_access(&self) -> Result<(), prompt_history::HistoryError> {
        Ok(())
    }
    fn result_store_access(&self) -> Result<(), result_store::ResultStoreError> {
        Ok(())
    }
    fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
        Ok(Some(workspace::WorkspaceInfo {
            root: "/workspace".into(),
            cwd: "/workspace".into(),
            home: "/home/test".into(),
            git_available: false,
            ephemeral: true,
            permission: workspace::CommandPermission::Prompt,
        }))
    }
    fn list_tools(&self) -> Result<Vec<host_tools::Definition>, host_tools::ToolError> {
        Ok(vec![host_tools::Definition {
            name: "remote_read".into(),
            description: "Read controlled external work".into(),
            input_schema_json: r#"{"type":"object","properties":{"request":{"type":"string"}},"required":["request"]}"#
                .into(),
            risk: tool_types::Risk::ReadOnly,
            approval_policy: tool_types::ApprovalPolicy::Standard,
            permission_target: tool_types::PermissionTarget::ToolName,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: None,
            advertised: false,
            guidance: None,
            presentation: tool_types::Presentation {
                activity: tool_types::ActivityKind::Read,
                action_label: "Reading".into(),
                completed_action_label: "Read".into(),
                label_arg_kind: tool_types::LabelArgKind::None,
                label_arg_default: String::new(),
            },
            file_mutation: None,
        }])
    }
    fn call_tool_admitted(
        &self,
        request: host_tools::ToolCall,
        context: trogonai_harness_wasmtime_host::HostToolCallContext,
    ) -> BoxFuture<'_, Result<host_tools::ToolResult, host_tools::ToolError>> {
        assert_eq!(request.id, operation().call.id.as_str());
        assert_eq!(request.name, operation().call.name.as_str());
        assert_eq!(request.input_json, ARGUMENTS);
        self.activity.calls.lock().unwrap().push(request);
        *self.activity.token.lock().unwrap() = Some(context.cancel);
        self.activity.live.fetch_add(1, Ordering::SeqCst);
        let pending = Pending(self.activity.clone());
        Box::pin(async move {
            let _pending = pending;
            if let Some((storage, claim)) = &self.registration {
                let storage = storage.clone();
                let claim = claim.clone();
                let activity = self.activity.clone();
                tokio::task::spawn_blocking(move || {
                    futures_executor::block_on(async move {
                        let inbox = ExternalInbox::new(storage, journal_id(), producer());
                        inbox
                            .register(&claim, operation())
                            .await
                            .map_err(|error| activity.inbox_failed("register", &error))?;
                        let service = RemoteService {
                            activity: activity.clone(),
                            producer: producer(),
                        };
                        let accepted = inbox
                            .dispatch(&claim, &operation().id, &service)
                            .await
                            .map_err(|error| activity.inbox_failed("dispatch", &error))?;
                        assert!(matches!(accepted, DispatchState::Accepted(_)));
                        activity.admitted.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, host_tools::ToolError>(())
                    })
                })
                .await
                .map_err(|_| host_tools::ToolError::Failed)??;
            }
            futures_util::future::pending().await
        })
    }
}
struct RemoteService {
    activity: Arc<Activity>,
    producer: ProducerId,
}
#[async_trait(?Send)]
impl ExternalTransport for RemoteService {
    fn producer(&self) -> &ProducerId {
        &self.producer
    }
    async fn dispatch(&self, registered: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        assert_eq!(registered, &operation());
        self.activity.remote_dispatches.fetch_add(1, Ordering::SeqCst);
        Ok(ExternalAcceptance {
            producer: self.producer.clone(),
            operation: registered.id.clone(),
            request_digest: registered.request_digest,
            id: ExternalAcceptanceId::new("accepted-read-1").unwrap(),
        })
    }
    async fn lookup(&self, _registered: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        panic!("an acknowledged dispatch must not require reconciliation")
    }
}

struct Provider(Arc<Activity>);
#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        // Auto mode puts the call to the reviewer through this same provider.
        // A cautious verdict leaves it for the person, as these tests expect,
        // and the review is not one of the turns they count.
        if support::automatic_review::is_review(&request) {
            return Ok(support::automatic_review::cautious_verdict());
        }
        let completed = request.messages.iter().any(|message| matches!(message, trogonai_harness_types::chat::Message::ToolResult { content, .. } if support::runtime_note::without_note(content) == RESULT));
        self.0.requests.lock().unwrap().push(request);
        let completion = if completed {
            ProviderCompletion {
                content: Some("done".into()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }
        } else {
            ProviderCompletion {
                tool_calls: vec![operation().call],
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }
        };
        let mut events = Vec::new();
        if completed {
            events.push(StreamEvent::Content("done".into()));
        } else {
            let call = operation().call;
            events.push(StreamEvent::ToolCallStarted {
                id: call.id,
                name: call.name,
            });
        }
        events.push(StreamEvent::Finished(Box::new(completion)));
        Ok(Box::pin(futures_util::stream::iter(events.into_iter().map(Ok))))
    }
}
fn component() -> &'static (wasmtime::Engine, Component) {
    static COMPONENT: OnceLock<(wasmtime::Engine, Component)> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        let path = support::required_component("trogonai-durable-embed.wasm");
        let engine = engine().unwrap();
        let component = Component::from_file(&engine, path).unwrap();
        (engine, component)
    })
}
struct Harness {
    store: wasmtime::Store<HostState>,
    instance: durable_embed::DurableEmbed,
    activity: Arc<Activity>,
    scope: StoreScope,
    events: Option<tokio::sync::mpsc::UnboundedReceiver<SessionEvent>>,
    tool_started: bool,
    leave_permission_pending: bool,
}
impl Harness {
    async fn new(registration: Option<(Arc<DurableJournalStore>, WorkerClaim)>, approval: bool) -> Self {
        let (engine, component) = component();
        let activity = Arc::new(Activity::default());
        let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
        let host = HostState::with_policy(ToolHost {
            activity: activity.clone(),
            registration,
        })
        .with_store_scope(scope.clone())
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::SessionStore,
            Capability::PromptHistory,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::ToolCall,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(support::host_provider_service(Arc::new(Provider(activity.clone()))));
        let mut store = store(engine, host);
        let instance = durable_embed::DurableEmbed::instantiate_async(
            &mut store,
            component,
            &durable_embed_linker(engine).unwrap(),
        )
        .await
        .unwrap();
        Self {
            store,
            instance,
            activity,
            scope,
            events: None,
            tool_started: false,
            leave_permission_pending: approval,
        }
    }
    async fn with_shared_stores(
        registration: Option<(Arc<DurableJournalStore>, WorkerClaim)>,
        stores: trogonai_harness_wasmtime_host::HostStores,
        scope: StoreScope,
    ) -> Self {
        let (engine, component) = component();
        let activity = Arc::new(Activity::default());
        let host = HostState::with_stores(
            ToolHost {
                activity: activity.clone(),
                registration,
            },
            stores,
        )
        .with_store_scope(scope.clone())
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::SessionStore,
            Capability::PromptHistory,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::ToolCall,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(support::host_provider_service(Arc::new(Provider(activity.clone()))));
        let mut store = store(engine, host);
        let instance = durable_embed::DurableEmbed::instantiate_async(
            &mut store,
            component,
            &durable_embed_linker(engine).unwrap(),
        )
        .await
        .unwrap();
        Self {
            store,
            instance,
            activity,
            scope,
            events: None,
            tool_started: false,
            leave_permission_pending: false,
        }
    }
    async fn open(&mut self) -> (ResourceAny, SessionId) {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self
            .store
            .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let id = self
            .store
            .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
            .await
            .unwrap()
            .unwrap();
        (session, SessionId::new(id).unwrap())
    }
    fn grant(&mut self, storage: StoreFixture, id: SessionId, claim: WorkerClaim) {
        let grant = JournalGrant::new(storage.store, self.scope.clone(), id, journal_id(), claim)
            .unwrap()
            .with_wait_context(storage.clock, storage.timer);
        self.store.data_mut().grant_durable_journal(grant).unwrap();
    }
    async fn prompt(&mut self, session: ResourceAny) {
        let agent = self.instance.trogonstack_trogonai_agent();
        let receipt = self
            .store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_prompt(accessor, session, "turn".into(), "read remote work".into(), Vec::new())
                    .await
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Pending);
        self.observe(session).await;
    }
    async fn observe(&mut self, session: ResourceAny) {
        assert!(self.events.is_none(), "one tracked live reader per fixture session");
        let agent = self.instance.trogonstack_trogonai_agent();
        let stream = self
            .store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let (send, receive) = tokio::sync::mpsc::unbounded_channel();
        self.activity.streams.fetch_add(1, Ordering::SeqCst);
        stream
            .pipe(&mut self.store, Forward(send, Some(self.activity.clone())))
            .unwrap();
        self.events = Some(receive);
    }
    async fn wait_for_activity(&mut self, session: ResourceAny, ready: impl Fn(&Activity) -> bool) {
        assert!(
            !self.leave_permission_pending,
            "pending-approval controls must not answer permission"
        );
        let agent = self.instance.trogonstack_trogonai_agent();
        let activity = self.activity.clone();
        let events = self.events.as_mut().expect("actual guest observation reader");
        let mut tool_started = self.tool_started;
        let mut permission_answered = false;
        tokio::time::timeout(
            support::HANG_GUARD,
            self.store.run_concurrent(async |accessor| {
                loop {
                    let status = agent.session().call_command_status(accessor, session, "turn".into()).await.unwrap();
                    if status.disposition != Disposition::Pending {
                        let observed: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
                        panic!("pending tool ended: status={status:?}; source_tool_started={tool_started}; host_calls={:?}; live={}; dropped={}; admitted={}; provider_request_count={}; inbox_failures={:?}; observations={observed:?}", activity.calls.lock().unwrap(), activity.live.load(Ordering::SeqCst), activity.dropped.load(Ordering::SeqCst), activity.admitted.load(Ordering::SeqCst), activity.requests.lock().unwrap().len(), activity.inbox_failures.lock().unwrap());
                    }
                    if tool_started && ready(&activity) { break; }
                    tokio::select! {
                        event = events.recv() => {
                            let event = event.expect("active tool retains its source stream");
                            match event.event {
                                Observation::PermissionRequested(permission) => {
                                    assert!(!permission_answered, "the original call asks once");
                                    assert_eq!(permission.call_id, operation().call.id.as_str());
                                    assert_eq!(permission.tool_name, operation().call.name.as_str());
                                    assert_eq!(permission.arguments_json, ARGUMENTS);
                                    assert!(activity.calls.lock().unwrap().is_empty(), "the host tool cannot run before real approval");
                                    assert_eq!(activity.live.load(Ordering::SeqCst), 0);
                                    let receipt = agent.session().call_respond_permission(accessor, session, "allow-original".into(), permission.request_id, PermissionChoice::AllowOnce).await.unwrap();
                                    assert_eq!(receipt.disposition, Disposition::Accepted);
                                    permission_answered = true;
                                }
                                Observation::ToolStarted(call) => {
                                    assert_eq!(call.call_id, operation().call.id.as_str());
                                    assert_eq!(call.tool_name, operation().call.name.as_str());
                                    tool_started = true;
                                }
                                Observation::TurnFinished(outcome) => panic!("tool ended before expected host activity: {outcome:?}"),
                                _ => {}
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(1)) => {}
                    }
                }
            }),
        ).await.unwrap().unwrap();
        self.tool_started = tool_started;
    }
    async fn pending(&mut self, session: ResourceAny) {
        self.wait_for_activity(session, |activity| !activity.calls.lock().unwrap().is_empty())
            .await;
        assert_eq!(self.activity.calls.lock().unwrap().len(), 1);
        assert_eq!(self.activity.requests.lock().unwrap().len(), 1);
        assert_eq!(self.activity.live.load(Ordering::SeqCst), 1);
    }
    async fn released(&mut self) {
        let events = self.events.as_mut().expect("tracked cleanup reader");
        let activity = self.activity.clone();
        tokio::time::timeout(
            Duration::from_millis(20),
            self.store.run_concurrent(async |_accessor| {
                while events.recv().await.is_some() {}
                while activity.live.load(Ordering::SeqCst) != 0
                    || activity.streams.load(Ordering::SeqCst) != 0
                    || !activity
                        .token
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(CancelToken::is_cancelled)
                {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(self.activity.streams.load(Ordering::SeqCst), 0);
    }
    async fn reopen(&mut self, id: &str) -> Result<Restoration, LifecycleError> {
        let lifecycle = self.instance.trogonstack_trogonai_durable_worker_v1();
        self.store
            .run_concurrent(async |accessor| {
                lifecycle
                    .call_reopen(accessor, id.to_owned(), Some(OPEN.to_vec()))
                    .await
            })
            .await
            .unwrap()
            .unwrap()
    }
    async fn activate(&mut self, worker: ResourceAny, request: &str) -> Disposition {
        let lifecycle = self.instance.trogonstack_trogonai_durable_worker_v1();
        let receipt = self
            .store
            .run_concurrent(async |accessor| {
                lifecycle
                    .worker()
                    .call_activate(accessor, worker, request.to_owned())
                    .await
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.request_id, request);
        receipt.disposition
    }
    async fn refuse_direct_resume(&mut self, session: ResourceAny) {
        let agent = self.instance.trogonstack_trogonai_agent();
        let receipt = self
            .store
            .run_concurrent(async |accessor| agent.session().call_resume(accessor, session, "continue".into()).await)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Rejected);
        assert!(self.activity.requests.lock().unwrap().is_empty());
        assert!(self.activity.calls.lock().unwrap().is_empty());
    }

    async fn queue_follow_up(&mut self, session: ResourceAny) {
        let agent = self.instance.trogonstack_trogonai_agent();
        let receipt = self
            .store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_follow_up(
                        accessor,
                        session,
                        "queued".into(),
                        "read remote work".into(),
                        Vec::new(),
                    )
                    .await
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    }

    async fn run_pending(&mut self, session: ResourceAny, request: &str, input: &str) -> Disposition {
        let agent = self.instance.trogonstack_trogonai_agent();
        self.store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_run_pending(accessor, session, request.into(), input.into())
                    .await
            })
            .await
            .unwrap()
            .unwrap()
            .disposition
    }

    async fn attach(&mut self, session: ResourceAny) -> Result<ResourceAny, LifecycleError> {
        let lifecycle = self.instance.trogonstack_trogonai_durable_worker_v1();
        self.store
            .run_concurrent(async |accessor| lifecycle.call_attach(accessor, session).await)
            .await
            .unwrap()
            .unwrap()
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn ordinary_session_drop_still_cancels_real_admitted_pending_tool() {
    let mut harness = Harness::new(None, false).await;
    let (session, _) = harness.open().await;
    harness.prompt(session).await;
    harness.pending(session).await;
    session.resource_drop_async(&mut harness.store).await.unwrap();
    harness.released().await;
    assert!(harness.activity.token.lock().unwrap().as_ref().unwrap().is_cancelled());
    assert_eq!(harness.activity.live.load(Ordering::SeqCst), 0);
    assert_eq!(harness.activity.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(harness.activity.calls.lock().unwrap().len(), 1);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn ordinary_cancel_still_cancels_real_admitted_pending_tool() {
    let mut harness = Harness::new(None, false).await;
    let (session, _) = harness.open().await;
    harness.prompt(session).await;
    harness.pending(session).await;
    let agent = harness.instance.trogonstack_trogonai_agent();
    let result = harness
        .store
        .run_concurrent(async |accessor| agent.session().call_cancel(accessor, session, "cancel".into()).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.disposition, Disposition::Accepted);
    harness.released().await;
    assert!(harness.activity.token.lock().unwrap().as_ref().unwrap().is_cancelled());
    assert_eq!(harness.activity.live.load(Ordering::SeqCst), 0);
    assert_eq!(harness.activity.calls.lock().unwrap().len(), 1);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn guest_session_name_alone_cannot_mint_journal_authority() {
    let mut harness = Harness::new(None, false).await;
    let (session, _) = harness.open().await;
    assert!(matches!(harness.attach(session).await, Err(LifecycleError::Denied)));
    assert!(harness.activity.requests.lock().unwrap().is_empty());
    assert!(harness.activity.calls.lock().unwrap().is_empty());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn grant_for_another_actual_session_cannot_attach() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = Harness::new(None, false).await;
    let (_, original) = harness.open().await;
    let (other, _) = harness.open().await;
    harness.grant(storage, original, first);
    assert!(matches!(harness.attach(other).await, Err(LifecycleError::Denied)));
    assert!(harness.activity.requests.lock().unwrap().is_empty());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn retained_guest_grant_is_stale_after_successor_claim() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = Harness::new(None, false).await;
    let (session, id) = harness.open().await;
    harness.grant(storage.clone(), id, first.clone());
    let _successor = claim(storage.as_ref(), Some(first.epoch()), "successor").await;
    let before = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    assert!(matches!(harness.attach(session).await, Err(LifecycleError::Stale)));
    let after = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    assert_eq!(before.cursor, after.cursor);
    assert!(harness.activity.requests.lock().unwrap().is_empty());
    assert!(harness.activity.calls.lock().unwrap().is_empty());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn durable_grant_rejects_an_unrelated_actual_store_and_store_scope() {
    let first_directory = Directory::new();
    let second_directory = Directory::new();
    let first_store = native_store(&first_directory.0).store;
    let second_store = native_store(&second_directory.0).store;
    let first = claim(first_store.as_ref(), None, "first").await;
    let mut harness = Harness::new(None, false).await;
    let (_, id) = harness.open().await;
    assert!(
        JournalGrant::new(
            second_store,
            harness.scope.clone(),
            id.clone(),
            journal_id(),
            first.clone()
        )
        .is_err()
    );
    assert!(
        JournalGrant::new(
            first_store.clone(),
            harness.scope.clone(),
            id.clone(),
            JournalId::new("wrong-journal").unwrap(),
            first.clone()
        )
        .is_err()
    );
    let guessed = WorkerClaim::confirmed(
        ClaimRequest {
            journal_id: journal_id(),
            worker: WorkerId::new("guessed-worker").unwrap(),
            predecessor: None,
            deadline: first.deadline(),
            recovery_limit: RecoveryLimit::new(4).unwrap(),
        },
        first.epoch(),
    );
    assert!(
        JournalGrant::new(
            first_store.clone(),
            harness.scope.clone(),
            id.clone(),
            journal_id(),
            guessed
        )
        .is_err()
    );
    let other_scope = harness.scope.new_session();
    let grant = JournalGrant::new(first_store, other_scope, id, journal_id(), first).unwrap();
    assert!(harness.store.data_mut().grant_durable_journal(grant).is_err());
    assert!(harness.activity.requests.lock().unwrap().is_empty());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn cancelled_session_cannot_be_reclassified_as_suspended() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = Harness::new(None, false).await;
    let (session, id) = harness.open().await;
    harness.grant(storage, id, first);
    harness.prompt(session).await;
    harness.pending(session).await;
    let agent = harness.instance.trogonstack_trogonai_agent();
    harness
        .store
        .run_concurrent(async |accessor| agent.session().call_cancel(accessor, session, "cancel".into()).await)
        .await
        .unwrap()
        .unwrap();
    let attached = harness.attach(session).await;
    assert!(
        matches!(attached, Err(LifecycleError::Cancelled)),
        "cancelled execution must not transfer pending ownership: {attached:?}"
    );
}

struct Forward(tokio::sync::mpsc::UnboundedSender<SessionEvent>, Option<Arc<Activity>>);
impl Drop for Forward {
    fn drop(&mut self) {
        if let Some(activity) = &self.1 {
            activity.streams.fetch_sub(1, Ordering::SeqCst);
        }
    }
}
impl StreamConsumer<HostState> for Forward {
    type Item = SessionEvent;
    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, SessionEvent>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn pending_approval_explicitly_refuses_suspension_without_dispatch() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = Harness::new(None, true).await;
    let (session, id) = harness.open().await;
    harness.grant(storage, id, first);
    harness.prompt(session).await;
    let agent = harness.instance.trogonstack_trogonai_agent();
    let receive = harness.events.as_mut().expect("tracked pending permission reader");
    tokio::time::timeout(
        support::HANG_GUARD,
        harness.store.run_concurrent(async |accessor| {
            while let Some(event) = receive.recv().await {
                let status = agent
                    .session()
                    .call_command_status(accessor, session, "turn".into())
                    .await
                    .unwrap();
                assert_eq!(status.disposition, Disposition::Pending);
                if matches!(event.event, Observation::PermissionRequested(_)) {
                    return;
                }
            }
            panic!("real permission gate was not reached");
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(harness.activity.calls.lock().unwrap().is_empty());
    let attached = harness.attach(session).await;
    assert!(
        matches!(attached, Err(LifecycleError::PendingApproval)),
        "permission ownership must be refused explicitly: {attached:?}"
    );
}

#[test]
#[ignore = "subprocess helper requires an admitted existing operation"]
fn callback_accepting_process() {
    let Some(path) = std::env::var_os("HYD_COMPONENT_CALLBACK_DIRECTORY") else {
        return;
    };
    let storage = native_store(Path::new(&path));
    futures_executor::block_on(async {
        ExternalInbox::new(storage.store, journal_id(), producer())
            .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
            .await
            .unwrap();
    });
    println!("HYD_CALLBACK_DURABLE_ACK");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

fn accept_then_kill(path: &Path) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "callback_accepting_process", "--ignored", "--nocapture"])
        .env("HYD_COMPONENT_CALLBACK_DIRECTORY", path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(output).lines() {
            if line.unwrap().contains("HYD_CALLBACK_DURABLE_ACK") {
                let _ = send.send(());
                return;
            }
        }
    });
    let ack = receive.recv_timeout(support::HANG_GUARD);
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    ack.expect("accepting process must ACK durable result before SIGKILL");
}

async fn assert_continuation(fresh: &mut Harness, session: ResourceAny, worker: ResourceAny) {
    fresh.refuse_direct_resume(session).await;
    assert_eq!(fresh.activate(worker, "continue").await, Disposition::Pending);
    fresh.observe(session).await;
    let agent = fresh.instance.trogonstack_trogonai_agent();
    tokio::time::timeout(
        support::HANG_GUARD,
        fresh.store.run_concurrent(async |accessor| {
            loop {
                let status = agent
                    .session()
                    .call_command_status(accessor, session, "continue".into())
                    .await
                    .unwrap();
                if status.disposition == Disposition::Accepted {
                    assert!(status.message.is_none());
                    break;
                }
                assert_eq!(status.disposition, Disposition::Pending);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fresh.activate(worker, "continue").await, Disposition::Accepted);
    assert_eq!(fresh.activate(worker, "turn").await, Disposition::Rejected);
    assert_eq!(fresh.activate(worker, "other").await, Disposition::Rejected);
    assert!(
        fresh.activity.calls.lock().unwrap().is_empty(),
        "restoration cannot redispatch remote work"
    );
    {
        let requests = fresh.activity.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].messages.iter().filter(|message| matches!(message, trogonai_harness_types::chat::Message::ToolResult { content, .. } if support::runtime_note::without_note(content) == RESULT)).count(), 1);
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn pending_follow_up_requires_current_execution_and_starts_once_after_reopen() {
    let artifact = support::required_component(durable_bound_lifecycle::ARTIFACT);
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "queued").await;
    let mut original = Harness::new_bound(None, false, &artifact).await;
    let (session, id) = original.open().await;
    original.grant(storage.clone(), id.clone(), first.clone());
    let _worker = original.attach(session).await.unwrap();
    original.queue_follow_up(session).await;
    original.refuse_direct_resume(session).await;
    assert_eq!(
        original.run_pending(session, "turn", "follow_up/missing").await,
        Disposition::Rejected
    );
    storage
        .start(&first)
        .await
        .expect("invalid inputs must not consume the host start");
    assert_eq!(
        original.run_pending(session, "turn", "follow_up/queued").await,
        Disposition::Rejected
    );
    let second = claim(storage.as_ref(), Some(first.epoch()), "next").await;
    let before = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    assert_eq!(
        original.run_pending(session, "turn", "follow_up/queued").await,
        Disposition::Rejected
    );
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        before
    );
    assert!(original.activity.requests.lock().unwrap().is_empty());
    assert!(original.activity.calls.lock().unwrap().is_empty());
    drop(original);

    let mut fresh = Harness::new_bound(None, false, &artifact).await;
    fresh.grant(storage.clone(), id.clone(), second.clone());
    let restored = fresh.reopen(id.as_str()).await.unwrap();
    fresh.activity.deny_session.store(true, Ordering::SeqCst);
    assert_eq!(
        fresh.run_pending(restored.session, "turn", "follow_up/queued").await,
        Disposition::Rejected
    );
    fresh.activity.deny_session.store(false, Ordering::SeqCst);
    assert_eq!(
        fresh.run_pending(restored.session, "turn", "follow_up/queued").await,
        Disposition::Pending
    );
    fresh.observe(restored.session).await;
    fresh.pending(restored.session).await;
    assert!(matches!(
        storage.start(&second).await,
        Err(trogonai_harness_host::handoff::HandoffError::AlreadyRunning)
    ));
    assert_eq!(
        fresh.run_pending(restored.session, "turn", "follow_up/queued").await,
        Disposition::Rejected
    );
    assert_eq!(fresh.activate(restored.worker, "continue").await, Disposition::Rejected);
    assert_eq!(fresh.activity.requests.lock().unwrap().len(), 1);
    assert_eq!(fresh.activity.calls.lock().unwrap().len(), 1);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn interrupted_worker_requires_a_recorded_result_before_continuing_once() {
    let artifact = support::required_component(durable_bound_lifecycle::ARTIFACT);
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "original").await;
    let mut original = Harness::new_bound(None, false, &artifact).await;
    let (session, id) = original.open().await;
    original.grant(storage.clone(), id.clone(), first.clone());
    let worker = original.attach(session).await.unwrap();
    original.prompt(session).await;
    original.pending(session).await;
    assert_eq!(original.activate(worker, "turn").await, Disposition::Rejected);
    drop(original);

    let second = claim(storage.as_ref(), Some(first.epoch()), "reconcile").await;
    let mut uncertain = Harness::new_bound(None, false, &artifact).await;
    uncertain.grant(storage.clone(), id.clone(), second.clone());
    let restored = uncertain.reopen(id.as_str()).await.unwrap();
    uncertain.queue_follow_up(restored.session).await;
    let before = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    uncertain.refuse_direct_resume(restored.session).await;
    assert_eq!(
        uncertain
            .run_pending(restored.session, "drain", "follow_up/queued")
            .await,
        Disposition::Rejected
    );
    assert_eq!(
        uncertain.activate(restored.worker, "continue").await,
        Disposition::Rejected
    );
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        before
    );
    assert!(uncertain.activity.calls.lock().unwrap().is_empty());
    assert!(uncertain.activity.requests.lock().unwrap().is_empty());
    drop(uncertain);

    storage
        .start(&second)
        .await
        .expect("refusal did not consume execution admission");
    let authority =
        trogonai_harness_acp::worker_handoff::WorkerAuthority::new(storage.store.clone(), second.clone()).unwrap();
    let mut journal = Journal::open(Arc::new(authority), journal_id()).await.unwrap();
    assert!(!journal.state().open_turn().unwrap().is_yielded());
    journal.append(JournalEvent::ToolResult(result())).await.unwrap();
    drop(journal);
    let third = claim(storage.as_ref(), Some(second.epoch()), "recover").await;
    let mut fresh = Harness::new_bound(None, false, &artifact).await;
    fresh.grant(storage.clone(), id.clone(), third.clone());
    assert!(matches!(
        fresh.reopen("other-session").await,
        Err(LifecycleError::Denied)
    ));
    let restored = fresh.reopen(id.as_str()).await.unwrap();
    fresh.activity.deny_session.store(true, Ordering::SeqCst);
    assert_eq!(fresh.activate(restored.worker, "continue").await, Disposition::Rejected);
    fresh.activity.deny_session.store(false, Ordering::SeqCst);
    assert!(fresh.activity.requests.lock().unwrap().is_empty());
    assert_continuation(&mut fresh, restored.session, restored.worker).await;
    let _successor = claim(storage.as_ref(), Some(third.epoch()), "replacement").await;
    let before = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    assert_eq!(fresh.activate(restored.worker, "continue").await, Disposition::Rejected);
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        before
    );
    assert_eq!(fresh.activity.requests.lock().unwrap().len(), 1);
    assert!(fresh.activity.calls.lock().unwrap().is_empty());
}

async fn assert_live_resource_blocks_transfer(
    harness: &mut Harness,
    id: &SessionId,
    worker: ResourceAny,
    storage: &StoreFixture,
    claim: &WorkerClaim,
) {
    use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::guest_journal;
    use trogonai_harness_wasmtime_host::guest_journal::JournalAuthority;
    use wasmtime::component::HasSelf;

    let authority = JournalAuthority::new(harness.scope.clone(), id.clone(), storage.store.clone(), journal_id())
        .await
        .unwrap();
    harness.store.data_mut().grant_journal_authority(authority);
    let resource = harness
        .store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as guest_journal::HostWithStore<HostState>>::open(accessor, id.as_str().into()).await
        })
        .await
        .unwrap()
        .unwrap();
    let before = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    let lifecycle = harness.instance.trogonstack_trogonai_durable_worker_v1();
    let refused = harness
        .store
        .run_concurrent(async |accessor| lifecycle.worker().call_suspend(accessor, worker).await)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(refused, Err(LifecycleError::Denied)));
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        before
    );
    assert_eq!(storage.settlement(claim).await.unwrap(), None);
    assert_eq!(harness.activity.live.load(Ordering::SeqCst), 1);
    assert_eq!(harness.activity.remote_dispatches.load(Ordering::SeqCst), 1);
    guest_journal::HostHostJournal::drop(harness.store.data_mut(), resource).unwrap();
}

async fn durable_remote_lifecycle(kill_acceptor: bool, artifact: &Path) {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = Harness::new_bound(Some((storage.store.clone(), first.clone())), false, artifact).await;
    let (session, id) = harness.open().await;
    harness.grant(storage.clone(), id.clone(), first.clone());
    let worker = harness
        .attach(session)
        .await
        .expect("HYD RED: a host-admitted fresh session must attach for durable external ownership");
    harness.prompt(session).await;
    harness.pending(session).await;
    harness
        .wait_for_activity(session, |activity| activity.admitted.load(Ordering::SeqCst) == 1)
        .await;
    assert_eq!(harness.activity.remote_dispatches.load(Ordering::SeqCst), 1);
    let captured_authority = Journal::open(storage.store.clone(), journal_id())
        .await
        .unwrap()
        .state()
        .open_turn()
        .expect("admitted work keeps an open turn")
        .checkpoint()
        .authority
        .clone();
    durable_bound_lifecycle::assert_captured_registration(&captured_authority);
    assert_live_resource_blocks_transfer(&mut harness, &id, worker, &storage, &first).await;
    let lifecycle = harness.instance.trogonstack_trogonai_durable_worker_v1();
    let suspension = harness
        .store
        .run_concurrent(async |accessor| lifecycle.worker().call_suspend(accessor, worker).await)
        .await
        .unwrap()
        .unwrap()
        .expect("explicit suspension must transfer remote ownership");
    let suspended_authority = Journal::open(storage.store.clone(), journal_id())
        .await
        .unwrap()
        .state()
        .open_turn()
        .expect("suspension retains the captured turn")
        .checkpoint()
        .authority
        .clone();
    assert_eq!(suspended_authority, captured_authority);
    assert_eq!(suspension.session_id, id.as_str());
    assert_eq!(suspension.journal_id, journal_id().as_str());
    assert_eq!(suspension.pending.len(), 1);
    let pending = &suspension.pending[0];
    assert_eq!(pending.producer_id, producer().as_str());
    assert_eq!(pending.operation_id, operation().id.as_str());
    assert_eq!(pending.call_id, operation().call.id.as_str());
    assert_eq!(pending.request_digest, operation().request_digest.to_string());
    let activity = harness.activity.clone();
    worker.resource_drop_async(&mut harness.store).await.unwrap();
    session.resource_drop_async(&mut harness.store).await.unwrap();
    drop(harness);
    assert_eq!(
        activity.live.load(Ordering::SeqCst),
        0,
        "no tool future survives guest/store teardown"
    );
    assert_eq!(activity.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(
        activity.streams.load(Ordering::SeqCst),
        0,
        "all live stream consumers are released"
    );
    assert_eq!(activity.remote_dispatches.load(Ordering::SeqCst), 1);
    assert!(
        storage.check(&first).is_err(),
        "old execution claim must be fenced on suspension"
    );
    drop(storage);
    if kill_acceptor {
        accept_then_kill(&directory.0);
    }
    let reopened = native_store(&directory.0);
    let inbox = ExternalInbox::new(reopened.store.clone(), journal_id(), producer());
    let next = claim(reopened.as_ref(), Some(first.epoch()), "fresh-worker").await;
    let persisted = reopened.store.clone();
    let mut fresh = Harness::new_bound(Some((reopened.store.clone(), next.clone())), false, artifact).await;
    fresh.grant(reopened, id.clone(), next);
    let restored = fresh
        .reopen(id.as_str())
        .await
        .expect("fresh canonical runtime restoration");
    if !kill_acceptor {
        assert!(inbox.pending().await.unwrap().is_empty());
        let before = persisted.load(&journal_id(), LoadBounds::default()).await.unwrap();
        fresh.refuse_direct_resume(restored.session).await;
        assert_eq!(fresh.activate(restored.worker, "continue").await, Disposition::Rejected);
        assert_eq!(
            persisted.load(&journal_id(), LoadBounds::default()).await.unwrap(),
            before
        );
        inbox
            .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
            .await
            .unwrap();
    }
    let pending = inbox.pending().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].result, result());
    let receipt = inbox
        .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
        .await
        .unwrap();
    assert_eq!(pending[0].receipt, receipt);
    let restored_authority = Journal::open(persisted, journal_id())
        .await
        .unwrap()
        .state()
        .open_turn()
        .expect("reopen keeps the captured turn")
        .checkpoint()
        .authority
        .clone();
    assert_eq!(restored_authority, captured_authority);
    for invalid in ["", "invalid request", "turn"] {
        assert_eq!(fresh.activate(restored.worker, invalid).await, Disposition::Rejected);
        assert_eq!(
            inbox.pending().await.unwrap(),
            pending,
            "refusal consumed an accepted result"
        );
    }
    assert!(fresh.activity.requests.lock().unwrap().is_empty());
    assert!(fresh.activity.calls.lock().unwrap().is_empty());
    assert_continuation(&mut fresh, restored.session, restored.worker).await;
    assert!(
        inbox.pending().await.unwrap().is_empty(),
        "one logical result application"
    );
    assert_eq!(
        inbox
            .accept(&operation().id, DeliveryId::new("delivery-1").unwrap(), result())
            .await
            .unwrap(),
        receipt
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn suspended_remote_work_survives_no_guest_callback_ack_and_acceptor_process_loss() {
    let artifact = support::required_component(durable_bound_lifecycle::ARTIFACT);
    durable_remote_lifecycle(true, &artifact).await;
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn suspended_remote_work_without_process_loss_has_the_same_once_only_outcome() {
    let artifact = support::required_component(durable_bound_lifecycle::ARTIFACT);
    durable_remote_lifecycle(false, &artifact).await;
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn dropped_session_resource_cannot_attach_or_revive_execution() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = Harness::new(None, false).await;
    let (session, id) = harness.open().await;
    harness.grant(storage, id, first);
    session.resource_drop_async(&mut harness.store).await.unwrap();
    let lifecycle = harness.instance.trogonstack_trogonai_durable_worker_v1();
    let result = harness
        .store
        .run_concurrent(async |accessor| lifecycle.call_attach(accessor, session).await)
        .await;
    assert!(
        matches!(result, Err(_) | Ok(Err(_))),
        "a consumed session resource must fail at the component boundary"
    );
    assert!(harness.activity.requests.lock().unwrap().is_empty());
    assert!(harness.activity.calls.lock().unwrap().is_empty());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn retained_host_binding_rechecks_actual_current_claim() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = Harness::new(None, false).await;
    let (_, id) = harness.open().await;
    harness.grant(storage.clone(), id.clone(), first.clone());
    let resource = journal::Host::open(harness.store.data_mut(), id.as_str().to_owned()).unwrap();
    journal::HostBinding::check(harness.store.data_mut(), Resource::new_borrow(resource.rep())).unwrap();
    let _next = claim(storage.as_ref(), Some(first.epoch()), "next").await;
    let before = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    assert!(matches!(
        journal::HostBinding::check(harness.store.data_mut(), Resource::new_borrow(resource.rep())),
        Err(journal::BindingError::Stale)
    ));
    journal::HostBinding::drop(harness.store.data_mut(), resource).unwrap();
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap().cursor,
        before.cursor
    );
    assert!(harness.activity.requests.lock().unwrap().is_empty());
    assert!(harness.activity.calls.lock().unwrap().is_empty());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn durable_reopen_preserves_retained_host_session_identity() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "unused-owner").await;
    let host_stores = trogonai_harness_wasmtime_host::HostStores::in_memory();
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let mut original = Harness::with_shared_stores(None, host_stores.clone(), scope.clone()).await;
    let (session, id) = original.open().await;
    original.grant(storage.clone(), id.clone(), first.clone());
    let worker = original
        .attach(session)
        .await
        .expect("idle canonical session attaches to real current grant");
    let empty = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    assert!(empty.events.is_empty());
    assert!(empty.snapshot.is_none());
    assert!(original.activity.requests.lock().unwrap().is_empty());
    assert!(original.activity.calls.lock().unwrap().is_empty());
    worker.resource_drop_async(&mut original.store).await.unwrap();
    session.resource_drop_async(&mut original.store).await.unwrap();
    drop(original);
    storage
        .check(&first)
        .expect("unused host claim remains current after guest teardown");
    let canonical_ids_before = host_stores
        .sessions
        .session_list(&scope)
        .await
        .unwrap()
        .into_iter()
        .map(|metadata| metadata.id)
        .collect::<Vec<_>>();
    assert_eq!(canonical_ids_before, vec![id.as_str().to_owned()]);
    let fresh_scope = scope.new_session();
    assert!(
        host_stores
            .sessions
            .session_load(&fresh_scope, id.as_str().to_owned())
            .await
            .unwrap()
            .is_some()
    );
    let mut fresh = Harness::with_shared_stores(None, host_stores.clone(), fresh_scope.clone()).await;
    fresh.grant(storage, id.clone(), first);
    let lifecycle = fresh.instance.trogonstack_trogonai_durable_worker_v1();
    let restored = fresh
        .store
        .run_concurrent(async |accessor| {
            lifecycle
                .call_reopen(accessor, id.as_str().to_owned(), Some(OPEN.to_vec()))
                .await
        })
        .await
        .unwrap()
        .unwrap()
        .expect("current host grant admits canonical empty-journal reopen");
    let agent = fresh.instance.trogonstack_trogonai_agent();
    let restored_id = fresh
        .store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, restored.session).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored_id, id.as_str());
    assert!(fresh.activity.requests.lock().unwrap().is_empty());
    assert!(fresh.activity.calls.lock().unwrap().is_empty());
    let canonical_ids_after = host_stores
        .sessions
        .session_list(&fresh_scope)
        .await
        .unwrap()
        .into_iter()
        .map(|metadata| metadata.id)
        .collect::<Vec<_>>();
    assert_eq!(
        canonical_ids_after, canonical_ids_before,
        "public durable reopen must not create a phantom auxiliary session"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn durable_reopen_keeps_canonical_preference_bytes_and_revision() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "unused-owner").await;
    let host_stores = trogonai_harness_wasmtime_host::HostStores::in_memory();
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let mut original = Harness::with_shared_stores(None, host_stores.clone(), scope.clone()).await;
    let (session, id) = original.open().await;
    original.grant(storage.clone(), id.clone(), first.clone());
    let worker = original
        .attach(session)
        .await
        .expect("idle canonical session attaches to real current grant");
    let empty = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    assert!(empty.events.is_empty());
    assert!(empty.snapshot.is_none());
    assert!(original.activity.requests.lock().unwrap().is_empty());
    assert!(original.activity.calls.lock().unwrap().is_empty());
    worker.resource_drop_async(&mut original.store).await.unwrap();
    session.resource_drop_async(&mut original.store).await.unwrap();
    drop(original);
    storage
        .check(&first)
        .expect("unused host claim remains current after guest teardown");
    let original_record = host_stores
        .sessions
        .session_load(&scope, id.as_str().to_owned())
        .await
        .unwrap()
        .expect("canonical auxiliary record");
    let original_text = std::str::from_utf8(&original_record.value).unwrap();
    let mut durable = trogonai_harness_session::decode_state(
        &trogonai_harness_wasmtime_host::durable_state_text(original_text),
        trogonai_harness_session::DecodeLimits::default(),
    )
    .unwrap();
    durable.preferences.fast_mode = false;
    durable.preferences.service_tier = trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast;
    let mut encoded = String::new();
    trogonai_harness_session::encode_state(&mut encoded, &durable).unwrap();
    let seeded_revision = host_stores
        .sessions
        .session_commit(
            &scope,
            id.as_str().to_owned(),
            encoded.into_bytes(),
            Some(original_record.revision),
        )
        .await
        .expect("real host optimistic commit of retained premium preference");
    let before = host_stores
        .sessions
        .session_load(&scope, id.as_str().to_owned())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.revision, seeded_revision);
    let seeded = trogonai_harness_session::decode_state(
        &trogonai_harness_wasmtime_host::durable_state_text(std::str::from_utf8(&before.value).unwrap()),
        trogonai_harness_session::DecodeLimits::default(),
    )
    .unwrap();
    assert_eq!(
        seeded.preferences.service_tier,
        trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast
    );
    let fresh_scope = scope.new_session();
    assert!(
        host_stores
            .sessions
            .session_load(&fresh_scope, id.as_str().to_owned())
            .await
            .unwrap()
            .is_some()
    );
    let mut fresh = Harness::with_shared_stores(None, host_stores.clone(), fresh_scope.clone()).await;
    fresh.grant(storage, id.clone(), first);
    let lifecycle = fresh.instance.trogonstack_trogonai_durable_worker_v1();
    let restored = fresh
        .store
        .run_concurrent(async |accessor| {
            lifecycle
                .call_reopen(accessor, id.as_str().to_owned(), Some(OPEN.to_vec()))
                .await
        })
        .await
        .unwrap()
        .unwrap()
        .expect("current host grant admits canonical empty-journal reopen");
    let agent = fresh.instance.trogonstack_trogonai_agent();
    let restored_id = fresh
        .store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, restored.session).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored_id, id.as_str());
    assert!(fresh.activity.requests.lock().unwrap().is_empty());
    assert!(fresh.activity.calls.lock().unwrap().is_empty());
    let after = host_stores
        .sessions
        .session_load(&fresh_scope, id.as_str().to_owned())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.value, before.value,
        "read-only claimed reopen must not reconcile stored preferences"
    );
    assert_eq!(
        after.revision, before.revision,
        "read-only claimed reopen must retain the actual revision"
    );
    let canonical_ids = host_stores
        .sessions
        .session_list(&fresh_scope)
        .await
        .unwrap()
        .into_iter()
        .map(|metadata| metadata.id)
        .collect::<Vec<_>>();
    assert_eq!(canonical_ids, vec![id.as_str().to_owned()]);
    restored.worker.resource_drop_async(&mut fresh.store).await.unwrap();
    restored.session.resource_drop_async(&mut fresh.store).await.unwrap();
    drop(fresh);
    let closed = host_stores
        .sessions
        .session_load(&fresh_scope, id.as_str().to_owned())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed.value, before.value);
    assert_eq!(closed.revision, before.revision);
    let closed_ids = host_stores
        .sessions
        .session_list(&fresh_scope)
        .await
        .unwrap()
        .into_iter()
        .map(|metadata| metadata.id)
        .collect::<Vec<_>>();
    assert_eq!(closed_ids, vec![id.as_str().to_owned()]);
}

#[path = "support/durable_claim_contention.rs"]
mod durable_claim_contention;

#[path = "support/durable_busy_store_tests.rs"]
mod durable_busy_store_tests;

#[path = "support/transient_authority_tests.rs"]
mod transient_authority_tests;

#[path = "support/durable_effect_retention.rs"]
mod effect_retention_red_tests;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn claimed_host_completion_without_backend_wait_context_refuses_before_callback() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "missing-wait-context").await;
    let mut harness = Harness::new(None, false).await;
    let (session, id) = harness.open().await;
    let grant = JournalGrant::new(storage.store, harness.scope.clone(), id.clone(), journal_id(), first).unwrap();
    harness.store.data_mut().grant_durable_journal(grant).unwrap();
    let request = host_tools::ToolCall {
        session_id: id.as_str().to_owned(),
        turn_id: 1,
        id: operation().call.id.as_str().to_owned(),
        name: operation().call.name.as_str().to_owned(),
        input_json: ARGUMENTS.to_owned(),
        workspace_ids: Vec::new(),
        input_byte_length: ARGUMENTS.len() as u64,
        max_result_bytes: 4096,
        deadline_after_nanos: None,
        cancelled: false,
        replay_policy: tool_types::HostReplayPolicy::Never,
        metadata: Vec::new(),
    };
    assert!(matches!(
        harness.store.data().call_host_tool(request).await,
        Err(host_tools::ToolError::Unavailable)
    ));
    assert!(harness.activity.calls.lock().unwrap().is_empty());
    assert_eq!(harness.activity.live.load(Ordering::SeqCst), 0);
    assert!(harness.activity.token.lock().unwrap().is_none());
    session.resource_drop_async(&mut harness.store).await.unwrap();
}
