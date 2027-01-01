//! Stdio entry point for a single externally managed turn.
//!
//! The turn runs in this process unless the launch names a component to run it
//! in. A named component that cannot run ends the launch; it is never replaced
//! by the native path.

use std::num::NonZeroU64;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_acp::hosted::HostedRoute;
use trogonai_harness_acp::jsonrpc::Reader;
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::server::{ServerHost, current_target_os};
use trogonai_harness_acp::session_backend::NoSessionBackend;
use trogonai_harness_config::{Auth, Registry};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host_on};
use trogonai_harness_host::{CancelToken, Environment, NoEnvironment, Tracer};
use trogonai_harness_host_native::http::LoopbackTransport;
use trogonai_harness_host_native::{BlockingTimer, ProcessEnvironment, SystemClock, SystemEntropy};
use trogonai_harness_tooling::{
    Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError, WebSearchPolicy,
};
use trogonai_harness_types::Credential;
use trogonai_harness_wasmtime_host::hosted::{HostedGuest, HostedLimits, HostedModel, HostedPolicyComponent};

use super::constants::{
    HOSTED_COMPONENT_VARIABLE, HOSTED_FUEL_VARIABLE, HOSTED_GUEST, HOSTED_POLICY_EXCERPTS_VARIABLE,
    HOSTED_POLICY_VARIABLE, HOSTED_PROXY_KEY_VARIABLE, HOSTED_TIMEOUT_VARIABLE,
};
use super::{AcpStandardStreams, NativeAcpStreams};
use crate::hook_component_selection;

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

fn serve() -> Result<(), String> {
    let raw = ProcessEnvironment
        .var("TROGONAI_HOSTED_PROVIDER")
        .ok_or("missing provider")?;
    let registry = Registry::parse_json(&raw).map_err(|_| "invalid provider")?;
    let [definition] = registry.definitions.as_slice() else {
        return Err("expected one provider".to_owned());
    };
    if !matches!(&definition.auth, Auth::ApiKeyHeader(key) | Auth::Bearer(key) if key == HOSTED_PROXY_KEY_VARIABLE) {
        return Err("expected dedicated proxy credential".to_owned());
    }
    let transport = LoopbackTransport::new(definition.request_url())?;
    let key = ProcessEnvironment
        .var(HOSTED_PROXY_KEY_VARIABLE)
        .ok_or("missing proxy credential")?;
    let credential = Credential::new(&key).map_err(|_| "invalid proxy credential")?;
    let policy = if ProcessEnvironment.contains(HOSTED_POLICY_VARIABLE) {
        let path = ProcessEnvironment
            .var(HOSTED_POLICY_VARIABLE)
            .ok_or(HOSTED_POLICY_VARIABLE)?;
        let excerpts = policy_excerpts(&ProcessEnvironment)?;
        let component = HostedPolicyComponent::load(Path::new(&path))
            .map_err(|reason| format!("{HOSTED_POLICY_VARIABLE}: {reason}"))?;
        if excerpts && !component.is_context_policy() {
            return Err(format!(
                "{HOSTED_POLICY_EXCERPTS_VARIABLE} requires a hosted-context-policy component"
            ));
        }
        Some(component.with_excerpts(excerpts))
    } else {
        if ProcessEnvironment.contains(HOSTED_POLICY_EXCERPTS_VARIABLE) {
            return Err(format!(
                "{HOSTED_POLICY_EXCERPTS_VARIABLE} requires {HOSTED_POLICY_VARIABLE}"
            ));
        }
        None
    };
    if ProcessEnvironment.contains(HOSTED_COMPONENT_VARIABLE) {
        let component = ProcessEnvironment
            .var(HOSTED_COMPONENT_VARIABLE)
            .filter(|path| path == "embedded" || Path::new(path).is_absolute())
            .ok_or("expected an absolute component path or embedded")?;
        let model =
            HostedModel::new(definition, &credential, Arc::new(transport)).map_err(|error| error.to_string())?;
        return serve_component(&component, raw, model, policy);
    }
    if ProcessEnvironment.contains(HOSTED_FUEL_VARIABLE) || ProcessEnvironment.contains(HOSTED_TIMEOUT_VARIABLE) {
        return Err(format!("component limits require {HOSTED_COMPONENT_VARIABLE}"));
    }
    let hooks = hook_component_selection::hosted::select(&ProcessEnvironment)?;
    let mut route = HostedRoute::new(registry, credential)?;
    if let Some(policy) = policy {
        route = route.with_policy(Arc::new(policy));
    }
    let reader = NativeAcpStreams.acp_reader().map_err(|_| "could not open stdin")?;
    let mut state = route.server(transport, NativeAcpStreams.acp_writer(), host()?);
    if let Some(hooks) = &hooks {
        state.connection.borrow_mut().lifecycle_view = hooks.view();
    }
    futures_executor::block_on(async {
        state
            .serve_async(
                Reader::new(reader),
                Rc::new(NoSessionBackend),
                Rc::new(AcpPromptHandler),
            )
            .await;
        state.shutdown().await;
    });
    // Shutdown can still fire an event, so the component outlives it.
    drop(hooks);
    Ok(())
}

fn policy_excerpts(environment: &dyn Environment) -> Result<bool, String> {
    if !environment.contains(HOSTED_POLICY_EXCERPTS_VARIABLE) {
        return Ok(false);
    }
    match environment.var(HOSTED_POLICY_EXCERPTS_VARIABLE).as_deref() {
        Some("1" | "true") => Ok(true),
        Some("0" | "false") => Ok(false),
        _ => Err(format!("{HOSTED_POLICY_EXCERPTS_VARIABLE} must be 0, 1, false or true")),
    }
}

fn component_limits(environment: &dyn Environment) -> Result<HostedLimits, String> {
    let read = |name: &str| -> Result<Option<NonZeroU64>, String> {
        if !environment.contains(name) {
            return Ok(None);
        }
        environment
            .var(name)
            .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse().ok())
            .map(Some)
            .ok_or_else(|| format!("{name} must be a positive integer"))
    };
    let mut limits = HostedLimits::default();
    if let Some(fuel) = read(HOSTED_FUEL_VARIABLE)? {
        limits.fuel = fuel;
    }
    if let Some(millis) = read(HOSTED_TIMEOUT_VARIABLE)? {
        limits.timeout = Duration::from_millis(millis.get());
    }
    Ok(limits)
}

fn serve_component(
    component: &str,
    registry: String,
    model: HostedModel,
    policy: Option<HostedPolicyComponent>,
) -> Result<(), String> {
    let limits = component_limits(&ProcessEnvironment)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|_| "could not start the component host")?;
    let hook = runtime.block_on(hook_component_selection::hosted::select_for_guest(&ProcessEnvironment))?;
    let mut guest = if component == "embedded" {
        HostedGuest::embedded(
            HOSTED_GUEST
                .as_ref()
                .ok_or("this build has no embedded hosted component")?,
        )
    } else {
        HostedGuest::from_path(Path::new(component), HOSTED_GUEST.as_ref())
    }
    .map_err(|error| format!("component: {error:#}"))?;
    if let Some(policy) = policy {
        guest = guest
            .with_policy(policy)
            .map_err(|error| format!("{HOSTED_POLICY_VARIABLE}: {error}"))?;
    }
    let served = runtime.block_on(guest.serve_stdio(registry.into_bytes(), model, limits, hook));
    // A guest that ended early leaves a blocked stdin read behind, which an
    // orderly shutdown would wait on.
    runtime.shutdown_background();
    served.map_err(|error| format!("component: {error:#}"))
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

#[cfg(all(test, trogonai_embedded_hosted_acp, trogonai_embedded_precompiled_tool_components))]
#[test]
fn the_release_guest_loads_without_compilation() {
    let guest = HOSTED_GUEST.expect("release guest");
    let engine = trogonai_harness_tool_roles::metered_engine().expect("metered engine");
    assert!(guest.load_precompiled(&engine).is_some());
}

#[test]
fn policy_excerpts_require_an_explicit_opt_in() {
    let empty = trogonai_harness_host::MapEnvironment::new();
    assert_eq!(policy_excerpts(&empty), Ok(false));
    for (flag, expected) in [("1", true), ("true", true), ("0", false), ("false", false)] {
        let environment = trogonai_harness_host::MapEnvironment::new().with(HOSTED_POLICY_EXCERPTS_VARIABLE, flag);
        assert_eq!(policy_excerpts(&environment), Ok(expected));
    }
}
