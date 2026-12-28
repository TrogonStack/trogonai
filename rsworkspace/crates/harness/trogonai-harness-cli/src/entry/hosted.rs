//! Stdio entry point for a single externally managed turn.

use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_acp::hosted::HostedRoute;
use trogonai_harness_acp::jsonrpc::Reader;
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::server::{ServerHost, current_target_os};
use trogonai_harness_acp::wasm_sessions::{VolatileStore, WasmSessionBackend};
use trogonai_harness_config::{Auth, Registry};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host_on};
use trogonai_harness_host::{CancelToken, Environment, NoEnvironment, Tracer};
use trogonai_harness_host_native::http::LoopbackTransport;
use trogonai_harness_host_native::{BlockingTimer, ProcessEnvironment, SystemClock, SystemEntropy};
use trogonai_harness_tooling::{
    Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError, WebSearchPolicy,
};
use trogonai_harness_types::Credential;

use super::constants::HOSTED_PROXY_KEY_VARIABLE;
use super::{AcpStandardStreams, NativeAcpStreams};

/// Runs without constructing the interactive launcher or opening a profile.
pub fn run() -> ExitCode {
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            let _ = crate::surface::run::write_real_stderr(&format!("hosted-acp: {reason}\n"));
            ExitCode::FAILURE
        }
    }
}

fn serve() -> Result<(), &'static str> {
    let raw = ProcessEnvironment
        .var("TROGONAI_HOSTED_PROVIDER")
        .ok_or("missing provider")?;
    let registry = Registry::parse_json(&raw).map_err(|_| "invalid provider")?;
    let [definition] = registry.definitions.as_slice() else {
        return Err("expected one provider");
    };
    if !matches!(&definition.auth, Auth::ApiKeyHeader(key) | Auth::Bearer(key) if key == HOSTED_PROXY_KEY_VARIABLE) {
        return Err("expected dedicated proxy credential");
    }
    let transport = LoopbackTransport::new(definition.request_url())?;
    let key = ProcessEnvironment
        .var(HOSTED_PROXY_KEY_VARIABLE)
        .ok_or("missing proxy credential")?;
    let route = HostedRoute::new(registry, Credential::new(&key).map_err(|_| "invalid proxy credential")?)?;
    let reader = NativeAcpStreams.acp_reader().map_err(|_| "could not open stdin")?;
    let mut state = route.server(transport, NativeAcpStreams.acp_writer(), host()?);
    let backend = Rc::new(WasmSessionBackend::new(VolatileStore::default()));
    futures_executor::block_on(async {
        state
            .serve_async(Reader::new(reader), backend, Rc::new(AcpPromptHandler))
            .await;
        state.shutdown().await;
    });
    Ok(())
}

fn host() -> Result<ServerHost, &'static str> {
    let clock = Arc::new(SystemClock::new());
    let timer = Arc::new(BlockingTimer);
    let platform = memory_host_on(clock.clone(), MemoryFileSystem::new().with_directory("/")).build();
    Ok(ServerHost {
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock.clone(),
            timer.clone(),
            current_target_os(),
        )),
        clock,
        timer,
        entropy: Arc::new(SystemEntropy::open().map_err(|_| "entropy unavailable")?),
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
    })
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
