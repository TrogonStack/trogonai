//! One externally managed ACP turn. The host holds the model route's
//! credential and address; the client holds everything else.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_acp::hosted::{HostedRoute, HostedTransport};
use trogonai_harness_acp::jsonrpc::Reader;
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::server::{ServerHost, ServerState, current_target_os};
use trogonai_harness_acp::wasm_sessions::{VolatileStore, WasmSessionBackend};
use trogonai_harness_config::Registry;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host_on};
use trogonai_harness_host::{CancelToken, Entropy, NoEnvironment, Tracer};
use trogonai_harness_tooling::{
    Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError, WebSearchPolicy,
};
use trogonai_harness_types::Credential;

use crate::bindings;
use crate::bindings::exports::trogonstack::trogonai::core_lifecycle::{Guest, Initialization, LifecycleError};
use crate::constants::HOST_HELD_CREDENTIAL;

#[path = "../../../../wasm-shared/acp_stdio.rs"]
mod acp_stdio;
mod hooks;
mod model;
mod policy;
#[path = "../../../../wasm-shared/wasi_clock.rs"]
mod wasi_clock;

use acp_stdio::{OutputQueue, PendingOutput, QueuedOutput, WasiStdio};
use model::PinnedModel;
use wasi_clock::{WasiClock, WasiTimer};

struct Runtime {
    state: ServerState<HostedTransport<PinnedModel>>,
    output: OutputQueue,
}

thread_local! {
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    static INITIALIZED: Cell<bool> = const { Cell::new(false) };
}

impl Guest for bindings::Component {
    async fn initialize(options: Initialization) -> Result<(), LifecycleError> {
        if INITIALIZED.with(Cell::get) {
            return Err(LifecycleError::AlreadyInitialized);
        }
        let runtime = options
            .configuration
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(create_runtime)
            .ok_or(LifecycleError::InvalidConfiguration)?;
        RUNTIME.with(|slot| *slot.borrow_mut() = Some(runtime));
        INITIALIZED.with(|initialized| initialized.set(true));
        Ok(())
    }

    async fn run() -> Result<(), LifecycleError> {
        let Runtime { mut state, output } = RUNTIME
            .with(|slot| slot.borrow_mut().take())
            .ok_or(LifecycleError::NotInitialized)?;
        let (stdin, _stdin_result) = bindings::wasi::cli::stdin::read_via_stream();
        let (writer, reader) = bindings::byte_stream();
        let _stdout_result = bindings::wasi::cli::stdout::write_via_stream(reader);
        let mut stdio = WasiStdio::new(stdin, writer, output);
        let backend = Rc::new(WasmSessionBackend::new(VolatileStore::default()));
        state
            .serve_async(Reader::new(stdio.by_ref()), backend, Rc::new(AcpPromptHandler))
            .await;
        state.shutdown().await;
        stdio.flush().await;
        Ok(())
    }

    async fn shutdown() -> Result<(), LifecycleError> {
        if !INITIALIZED.with(|initialized| initialized.replace(false)) {
            return Err(LifecycleError::NotInitialized);
        }
        RUNTIME.with(|slot| slot.borrow_mut().take());
        Ok(())
    }
}

fn create_runtime(registry: &str) -> Option<Runtime> {
    let registry = Registry::parse_json(registry).ok()?;
    let [definition] = registry.definitions.as_slice() else {
        return None;
    };
    let model = PinnedModel::new(definition.request_url());
    let route = HostedRoute::new(registry, Credential::new(HOST_HELD_CREDENTIAL).ok()?)
        .ok()?
        .with_policy(Arc::new(policy::LauncherPolicy::new()));
    let output = Arc::new(PendingOutput::default());
    let state = route.server(model, Box::new(QueuedOutput(Arc::clone(&output))), host());
    state.connection.borrow_mut().lifecycle_view = hooks::runtime()?;
    Some(Runtime { state, output })
}

fn host() -> ServerHost {
    let clock = Arc::new(WasiClock::new());
    let timer = Arc::new(WasiTimer);
    let platform = memory_host_on(clock.clone(), MemoryFileSystem::new().with_directory("/")).build();
    ServerHost {
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock.clone(),
            timer.clone(),
            current_target_os(),
        )),
        clock,
        timer,
        entropy: Arc::new(WasiEntropy),
        files: platform.file_system(),
        environment: Arc::new(NoEnvironment),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: None,
        search: Arc::new(NoSearch::default()),
        log_options: trogonai_harness_session::log::Options::default(),
        platform,
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    }
}

#[derive(Debug, Clone, Copy)]
struct WasiEntropy;

impl Entropy for WasiEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        let random = bindings::wasi::random::random::get_random_bytes(bytes.len() as u64);
        assert_eq!(random.len(), bytes.len(), "WASI returned incomplete entropy");
        bytes.copy_from_slice(&random);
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
        _request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}
