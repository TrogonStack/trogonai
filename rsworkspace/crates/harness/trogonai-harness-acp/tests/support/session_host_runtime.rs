use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::Stream;
use futures_util::task::AtomicWaker;
use trogonai_harness_acp::embedding::SessionRuntime;
use trogonai_harness_acp::jsonrpc::FrameSink;
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::server::{ServerHost, ServerState};
use trogonai_harness_acp::wasm_sessions::{
    SessionEntry, StoreError, StoredSession, WasmSessionBackend, WasmSessionStore,
};
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_config::{MaxAgentSteps, PromptPolicy};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_gateway::{ChatUrl, GatewayEndpoint, GatewayProvider};
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, MemoryFileSystem, OfflineTransport, memory_host};
use trogonai_harness_host::{CancelToken, NoEnvironment, NoSecretStore, Timer, Tracer};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::log::Options;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::{
    Progress, ProviderRequest as SearchRequest, ProviderResponse, ReadOnlyTools, SearchProvider, SearchProviderError,
    WebSearchPolicy,
};
use trogonai_harness_types::{Credential, FinishReason, ModelId, ProviderCompletion, SessionId};

#[derive(Default)]
pub(crate) struct ScriptedModel {
    pub(crate) requests: AtomicUsize,
    pub(crate) live_streams: Arc<AtomicUsize>,
    pub(crate) hold: Arc<AtomicBool>,
    ready: Arc<AtomicWaker>,
}

impl ScriptedModel {
    pub(crate) fn release(&self) {
        self.hold.store(false, Ordering::SeqCst);
        self.ready.wake();
    }
}

struct ScriptedStream {
    events: VecDeque<Result<StreamEvent, ProviderError>>,
    live: Arc<AtomicUsize>,
    hold: Arc<AtomicBool>,
    ready: Arc<AtomicWaker>,
}

impl Stream for ScriptedStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.ready.register(cx.waker());
        if self.hold.load(Ordering::SeqCst) {
            Poll::Pending
        } else {
            Poll::Ready(self.events.pop_front())
        }
    }
}

impl Drop for ScriptedStream {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl StreamProvider for ScriptedModel {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.live_streams.fetch_add(1, Ordering::SeqCst);
        let text = "scripted response ".repeat(64);
        let events = VecDeque::from([
            Ok(StreamEvent::Content(text.clone())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                finish_reason: Some(FinishReason::Stop),
                content: Some(text),
                ..ProviderCompletion::default()
            }))),
        ]);
        Ok(Box::pin(ScriptedStream {
            events,
            live: self.live_streams.clone(),
            hold: self.hold.clone(),
            ready: self.ready.clone(),
        }))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("offline/model").expect("fixed model")])
    }
}

struct ParkTimer;

#[async_trait]
impl Timer for ParkTimer {
    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }
}

#[derive(Default, Clone)]
struct SessionStore(Rc<RefCell<BTreeMap<SessionId, StoredSession>>>);

#[async_trait(?Send)]
impl WasmSessionStore for SessionStore {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        Ok(self.0.borrow().get(id).cloned())
    }

    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        let mut records = self.0.borrow_mut();
        let current = records.get(&state.id);
        if current.map(|record| record.revision.as_str()) != expected {
            return Err(StoreError::RevisionConflict);
        }
        let next = current
            .map(|record| record.revision.parse::<u64>())
            .transpose()
            .map_err(|_| StoreError::InvalidRevision)?
            .unwrap_or_default()
            .checked_add(1)
            .ok_or(StoreError::InvalidRevision)?
            .to_string();
        records.insert(
            state.id.clone(),
            StoredSession {
                state: state.clone(),
                revision: next.clone(),
            },
        );
        Ok(next)
    }

    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        Ok(self
            .0
            .borrow()
            .values()
            .map(|record| SessionEntry {
                id: record.state.id.clone(),
                updated_at: record.state.updated_at,
            })
            .collect())
    }

    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        self.0.borrow_mut().remove(id);
        Ok(())
    }
}

struct Sink;

impl FrameSink for Sink {
    fn send(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Default)]
struct NoSearch(WebSearchPolicy);

#[async_trait]
impl SearchProvider for NoSearch {
    fn policy(&self) -> &WebSearchPolicy {
        &self.0
    }

    async fn execute(
        &self,
        _: SearchRequest,
        _: &mut (dyn for<'a> FnMut(Progress<'a>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}

pub(crate) async fn runtime(
    model: Arc<ScriptedModel>,
    clock: Arc<FixedClock>,
    identity: usize,
) -> Result<SessionRuntime<OfflineTransport>, String> {
    let mut config = LaunchConfig::new(
        ModelId::new("offline/model").expect("fixed model"),
        MaxAgentSteps::Unbounded,
        0,
        ChatUrl::of(&GatewayEndpoint::production()),
        "/models",
        GatewayProvider::new(
            OfflineTransport,
            Credential::new("offline-placeholder").expect("synthetic placeholder"),
        ),
        Box::new(NoSecretStore),
        PromptPolicy::new("Answer using the scripted provider."),
        Registry::new(Arc::new(EmptyContextProvider)),
        trogonai_harness_tooling::builtin_mode_set(ReadOnlyTools::none()),
        64,
        65_536,
        2_000,
        4_096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        64,
    )
    .with_credential_override("offline-placeholder")
    .with_stream_provider(model)
    .with_workspace_root_override("/".into());
    config.allow_acp_mcp = false;
    config.allow_native_tools = false;
    let timer: Arc<dyn Timer> = Arc::new(ParkTimer);
    let host = ServerHost {
        clock: clock.clone(),
        timer: timer.clone(),
        entropy: Arc::new(FixedEntropy::repeating(identity.to_le_bytes())),
        files: Arc::new(MemoryFileSystem::new()),
        environment: Arc::new(NoEnvironment),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: None,
        search: Arc::new(NoSearch::default()),
        log_options: Options::default(),
        platform: memory_host(MemoryFileSystem::new()),
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock,
            timer,
            trogonai_harness_acp::server::current_target_os(),
        )),
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    };
    SessionRuntime::open(
        ServerState::new(config, Box::new(Sink), host),
        Rc::new(WasmSessionBackend::new(SessionStore::default())),
        Rc::new(AcpPromptHandler),
    )
    .await
}
