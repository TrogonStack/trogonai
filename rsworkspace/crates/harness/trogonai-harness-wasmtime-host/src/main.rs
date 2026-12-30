//! Thin command-line runner for trogonai components.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod native_mcp;

use std::env;
use std::io::Write as _;
use std::sync::Arc;

use anyhow::{Context, bail};
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host_native::otlp_environment;
use trogonai_harness_host_native::otlp_export::OtlpExport;
use trogonai_harness_telemetry::TelemetrySink;
use trogonai_harness_types::ProviderId;
use trogonai_harness_wasmtime_host::component_roles::RoleLimits;
use trogonai_harness_wasmtime_host::component_roles::provider::{ProviderComponent, ProviderGrant};
use trogonai_harness_wasmtime_host::headless::{self, HeadlessExit, StopSignal};
use trogonai_harness_wasmtime_host::{
    HostProviderLease, HostProviderService, InvocationInput, LeaseGeneration, ProviderLeaseBinding,
};
use trogonai_harness_wasmtime_host::{
    HostState, NativeBootstrapOptions, NativeTerminal, NetworkGrant, StoreSelection, ToolComponentPath,
    native_host_state, settings_language_opener,
};

/// The host state with the code-mode sandbox named by `--script-sandbox`, when
/// one was. The core and terminal worlds both import `script-runs`; each lowers
/// a program's requested limits to the host's defaults.
fn with_script_sandbox(state: HostState, path: Option<&std::path::Path>) -> anyhow::Result<HostState> {
    let Some(path) = path else {
        return Ok(state);
    };
    let sandbox = trogonai_harness_host_native::script_sandbox::WasmScriptSandbox::from_file(path)
        .with_context(|| format!("loading the script sandbox {}", path.display()))?;
    Ok(state.with_script_sandbox(
        std::sync::Arc::new(sandbox),
        trogonai_harness_host::script_sandbox::ScriptLimits::default(),
    ))
}

/// The host state with the language-server component named by
/// `--lsp-component`, when one was.
fn with_language_component(state: HostState, path: Option<&std::path::Path>) -> anyhow::Result<HostState> {
    let Some(path) = path else {
        return Ok(state);
    };
    let language = trogonai_harness_host_native::language_services::LspComponent::from_file(path)
        .with_context(|| format!("loading the language-server component {}", path.display()))?;
    let workspace = env::current_dir().context("language servers need a current directory to admit")?;
    Ok(state.with_language_sessions(settings_language_opener(language)?, workspace))
}

fn with_code_and_language_components(
    state: HostState,
    script_sandbox: Option<&std::path::Path>,
    lsp_component: Option<&std::path::Path>,
) -> anyhow::Result<HostState> {
    let state = with_script_sandbox(state, script_sandbox)?;
    with_language_component(state, lsp_component)
}

/// This process's telemetry exporter, when the environment asks for one.
///
/// The runner reads the same variables as `trogonai-agent`; see
/// `trogonai_harness_host_native::otlp_environment`. It carries no exporter
/// of its own, so `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` must name one.
/// It keeps no diagnostic trace either, so what each send came to is
/// reported only in the summary [`main`] prints at exit.
fn telemetry() -> anyhow::Result<Option<Arc<OtlpExport>>> {
    let entropy = trogonai_harness_host_native::entropy::SystemEntropy::open()
        .context("opening the entropy source for telemetry identities")?;
    let export = otlp_environment::start_or_warn(
        &trogonai_harness_host_native::env::ProcessEnvironment,
        &entropy,
        env!("CARGO_PKG_VERSION"),
        None,
        || Arc::new(trogonai_harness_host::Tracer::disabled()),
        |error| {
            let _ = writeln!(
                std::io::stderr().lock(),
                "trogonai-harness-wasmtime-host: telemetry is off: {error}"
            );
        },
    )?;
    Ok(export)
}

/// `state` reporting the component's records to `export`, when there is one.
fn with_telemetry(state: HostState, export: Option<&Arc<OtlpExport>>) -> HostState {
    match export {
        Some(export) => state.with_telemetry_sink(Arc::clone(export) as Arc<dyn TelemetrySink>),
        None => state,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let export = telemetry()?;
    let result = run(export.as_ref()).await;
    // The last send is waited for even when the run failed: a failing run is
    // the one most worth seeing.
    if let Some(trouble) = export
        .as_ref()
        .and_then(|export| export.shutdown(otlp_environment::EXIT_FLUSH).trouble())
    {
        let _ = writeln!(
            std::io::stderr().lock(),
            "trogonai-harness-wasmtime-host: telemetry: {trouble}"
        );
    }
    if let Some(exit) = result? {
        std::process::exit(i32::from(exit.code()));
    }
    Ok(())
}

/// Runs the world the arguments name; a headless run returns how it ended,
/// so `main` sends the last telemetry before exiting with its code.
async fn run(export: Option<&Arc<OtlpExport>>) -> anyhow::Result<Option<HeadlessExit>> {
    let mut arguments = env::args().skip(1);
    let world = arguments
        .next()
        .context("usage: trogonai-harness-wasmtime-host <core|terminal|headless> <component.wasm>")?;
    let component = arguments
        .next()
        .context("usage: trogonai-harness-wasmtime-host <core|terminal|headless> <component.wasm> [--native]")?;
    if world == "headless" {
        return Ok(Some(run_headless_world(component, arguments.collect(), export).await));
    }
    let (native, mut options) = parse_native_options(arguments)?;
    if options.terminal_journal && world != "terminal" {
        bail!("--terminal-journal only applies to the terminal world");
    }
    let configuration = options.configuration.take();
    let provider_component = options.provider_component.take();
    match (world.as_str(), native) {
        ("core" | "terminal", false) => {
            let state = with_provider_component(
                with_telemetry(isolated_state(&world, provider_component.as_deref()), export),
                provider_component,
                &world,
                configuration.as_deref(),
            )?;
            if world == "terminal" {
                trogonai_harness_wasmtime_host::run_terminal_with_state(component, state, configuration).await
            } else {
                trogonai_harness_wasmtime_host::run_core_with_state(component, state, configuration).await
            }
        }
        ("core" | "terminal", true) => {
            options.bootstrap.terminal = world == "terminal";
            let state = if options.terminal_journal {
                let root = terminal_journal_root(configuration.as_deref())?;
                trogonai_harness_wasmtime_host::native_terminal_with_journal(options.bootstrap, root).await?
            } else {
                native_host_state(options.bootstrap).await?
            };
            let state = with_code_and_language_components(
                state,
                options.script_sandbox.as_deref(),
                options.lsp_component.as_deref(),
            )?;
            let state = with_provider_component(
                with_telemetry(state, export),
                provider_component,
                &world,
                configuration.as_deref(),
            )?;
            native_mcp::run(options.mcp_stdio_config.as_deref(), state, async |state| {
                if world == "terminal" {
                    trogonai_harness_wasmtime_host::run_terminal_with_state(component, state, configuration).await
                } else {
                    trogonai_harness_wasmtime_host::run_core_with_state(component, state, configuration).await
                }
            })
            .await?
        }
        _ => bail!("unknown world {world:?}; expected \"core\", \"terminal\" or \"headless\""),
    }?;
    Ok(None)
}

/// Runs one prompt through the `embed` component at `component`, the way
/// `trogonai-agent ask` runs one, and returns how it ended.
async fn run_headless_world(
    component: String,
    arguments: Vec<String>,
    export: Option<&Arc<OtlpExport>>,
) -> HeadlessExit {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let format = headless::requested_format(&arguments);
    let PreparedHeadless {
        mut run,
        mcp_stdio_config,
        native,
        provider,
        script_sandbox,
        lsp_component,
    } = match prepare_headless(arguments) {
        Ok(prepared) => prepared,
        Err(error) => {
            return headless::report_failure(format, "", HeadlessExit::Usage, &error.0, &mut out, &mut err);
        }
    };
    let has_provider = native.is_some() || provider.is_some();
    let state = match native {
        Some(bootstrap) => match native_host_state(bootstrap).await {
            Ok(state) => {
                // The guest starts in its own default mode and cannot read the
                // profile's, so the mode the profile saved travels with the run.
                if let Some(mode) = headless::saved_permission_mode(&state).await {
                    run.configuration = Some(headless::options::with_permission_mode(run.configuration.take(), mode));
                }
                state
            }
            Err(error) => {
                let message = format!("the native host could not start: {error:#}");
                return fail_before_run(&run, &message, &mut out, &mut err);
            }
        },
        None => ephemeral_state(),
    };
    let state = match provider {
        Some((path, model)) => match load_provider_service(&path, model) {
            Ok(service) => state.with_provider_service(std::sync::Arc::new(service)),
            Err(error) => {
                let message = format!("the provider component could not start: {error:#}");
                return fail_before_run(&run, &message, &mut out, &mut err);
            }
        },
        None => state,
    };
    let state = match with_code_and_language_components(state, script_sandbox.as_deref(), lsp_component.as_deref()) {
        Ok(state) => state,
        Err(error) => {
            let message = format!("the native host could not start: {error:#}");
            return fail_before_run(&run, &message, &mut out, &mut err);
        }
    };
    let state = with_telemetry(state, export);
    let model = run.model.clone();
    let exit = match native_mcp::run(mcp_stdio_config.as_deref(), state, async |state| {
        headless::run_headless(component, state, run, &mut out, &mut err, stop_signal()).await
    })
    .await
    {
        Ok(exit) => exit,
        Err(error) => {
            return headless::report_failure(
                format,
                &model,
                HeadlessExit::Failed,
                &format!("native MCP startup failed: {error}"),
                &mut out,
                &mut err,
            );
        }
    };
    if exit == HeadlessExit::Failed && !has_provider {
        let _ = writeln!(
            err,
            "note: without --native or --provider-component the guest has no model provider; \
             pass --provider-component <component.wasm> to serve turns from a provider \
             component, or --native to sign in through the native credential store"
        );
    }
    exit
}

/// State for a headless run without `--native`: in-memory stores that end
/// with the process, so the guest can open its session, and no other
/// capability.
///
/// The guest gets no standard streams. Unlike `core` and `terminal`, the
/// `embed` world is not served on them, and stdout carries only this run's
/// own output.
fn ephemeral_state() -> HostState {
    HostState::native_with_wasi(
        trogonai_harness_wasmtime_host::HostStores::in_memory(),
        trogonai_harness_wasmtime_host::NativeCapabilityOptions::default(),
        wasmtime_wasi::WasiCtx::builder().build(),
    )
}

/// A headless run that failed before its first prompt: says why on stderr and,
/// when the caller asked for a result object, in that object too.
fn fail_before_run(
    run: &headless::HeadlessRun,
    message: &str,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> HeadlessExit {
    headless::report_failure(run.output, &run.model, HeadlessExit::Failed, message, out, err)
}

/// A headless run's flags, read and checked before anything is started.
struct PreparedHeadless {
    mcp_stdio_config: Option<std::path::PathBuf>,
    run: headless::HeadlessRun,
    /// The native bootstrap, when `--native` asked for one.
    native: Option<NativeBootstrapOptions>,
    /// The `--provider-component` path and the one model it is granted.
    provider: Option<(std::path::PathBuf, trogonai_harness_types::ModelId)>,
    /// The script-sandbox component code-mode programs run in.
    script_sandbox: Option<std::path::PathBuf>,
    /// The language-server component the guest's language sessions run in.
    lsp_component: Option<std::path::PathBuf>,
}

/// Reads a headless run's flags and prompt, the native bootstrap when
/// `--native` asked for one, and the provider component when one was named.
fn prepare_headless(arguments: Vec<String>) -> Result<PreparedHeadless, headless::UsageError> {
    let usage = |message: String| headless::UsageError(message);
    let (flags, rest) = headless::options::split(arguments)?;
    let (native, mut options) = parse_native_options(rest).map_err(|error| usage(format!("{error:#}")))?;
    if options.terminal_journal {
        return Err(usage("--terminal-journal only applies to the terminal world".into()));
    }
    let prompt = match flags.prompt {
        Some(prompt) => prompt,
        None => {
            let mut prompt = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut prompt)
                .map_err(|error| usage(format!("cannot read the prompt from stdin: {error}")))?;
            prompt
        }
    };
    if prompt.trim().is_empty() {
        return Err(usage("a headless run needs a prompt, after -- or on stdin".to_owned()));
    }
    // The provider is granted exactly the guest's `defaultModel`, so a missing
    // one is a flag error, reported before the component is loaded.
    let provider = match options.provider_component.take() {
        Some(path) => {
            let model = provider_component_model("headless", options.configuration.as_deref())
                .map_err(|error| usage(format!("{error:#}")))?;
            Some((path, model))
        }
        None => None,
    };
    let (configuration, model) =
        headless::options::session_configuration(options.configuration.as_deref(), &flags.rules)?;
    let run = headless::HeadlessRun {
        output: flags.output,
        configuration,
        model,
        prompt,
        max_duration: flags.max_duration,
    };
    Ok(PreparedHeadless {
        run,
        native: native.then_some(options.bootstrap),
        mcp_stdio_config: options.mcp_stdio_config,
        provider,
        script_sandbox: options.script_sandbox,
        lsp_component: options.lsp_component,
    })
}

/// Resolves on the first SIGINT or SIGTERM.
async fn stop_signal() -> StopSignal {
    #[cfg(unix)]
    {
        let (Ok(mut interrupt), Ok(mut terminate)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate()))
        else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = interrupt.recv() => StopSignal::Interrupt,
            _ = terminate.recv() => StopSignal::Terminate,
        }
    }
    #[cfg(not(unix))]
    {
        match tokio::signal::ctrl_c().await {
            Ok(()) => StopSignal::Interrupt,
            Err(_) => std::future::pending().await,
        }
    }
}

/// Everything after the world and component path.
#[derive(Debug, Default)]
struct RunnerOptions {
    terminal_journal: bool,
    mcp_stdio_config: Option<std::path::PathBuf>,
    bootstrap: NativeBootstrapOptions,
    /// Bytes for the component's `initialize` configuration, passed verbatim.
    configuration: Option<Vec<u8>>,
    /// The script-sandbox component code-mode programs run in.
    script_sandbox: Option<std::path::PathBuf>,
    /// The language-server component the guest's language sessions run in.
    lsp_component: Option<std::path::PathBuf>,
    /// A `stream-provider` component that serves model turns in place of the
    /// host's own gateway provider.
    provider_component: Option<std::path::PathBuf>,
}

fn isolated_state(world: &str, provider: Option<&std::path::Path>) -> HostState {
    let wasi = wasmtime_wasi::WasiCtx::builder().inherit_stdio().build();
    if world == "terminal" && provider.is_some() {
        return HostState::isolated_terminal(wasi, Arc::new(NativeTerminal::new()));
    }
    HostState::denied_with_wasi(wasi)
}

/// The terminal decodes a launch document. Core and headless decode session defaults.
fn provider_component_model(
    world: &str,
    configuration: Option<&[u8]>,
) -> anyhow::Result<trogonai_harness_types::ModelId> {
    let field = match world {
        "terminal" => "model",
        "core" | "headless" => "defaultModel",
        _ => bail!("unknown provider world {world:?}"),
    };
    let model = configuration
        .map(serde_json::from_slice::<serde_json::Value>)
        .transpose()
        .context("--configuration is not a JSON document")?
        .as_ref()
        .and_then(|value| value.get(field))
        .and_then(serde_json::Value::as_str)
        .map(|name| if world == "terminal" { name.trim() } else { name })
        .map(str::to_owned)
        .with_context(|| {
            format!("--provider-component needs --configuration with a \"{field}\" the component serves")
        })?;
    Ok(trogonai_harness_types::ModelId::new(model)?)
}

fn load_provider_service(
    path: &std::path::Path,
    model: trogonai_harness_types::ModelId,
) -> anyhow::Result<trogonai_harness_wasmtime_host::HostProviderService> {
    // The component is credential-free: the lease carries no secret, only the
    // generation the host can revoke.
    let lease = HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(1),
        None,
    ));
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(trogonai_harness_host_native::SystemClock::new());
    let grant = ProviderGrant::new(
        ProviderId::Gateway,
        model,
        InvocationInput {
            session: "acp".to_owned(),
            turn: 1,
            call: None,
            workspaces: vec![],
            max_input_bytes: 1 << 20,
            max_result_bytes: 1 << 20,
            deadline_after: Some(Duration::from_secs(600)),
        },
        lease.clone(),
        Arc::clone(&clock),
        CancelToken::new(),
    )?;
    let component = ProviderComponent::load(
        &trogonai_harness_wasmtime_host::engine()?,
        path,
        grant,
        RoleLimits::default(),
    )
    .with_context(|| format!("loading the provider component {}", path.display()))?;
    Ok(HostProviderService::new(
        ProviderId::Gateway,
        Arc::new(component),
        lease,
        clock,
    ))
}

/// Installs `path` as the guest's provider, replacing any native provider.
fn with_provider_component(
    state: HostState,
    path: Option<std::path::PathBuf>,
    world: &str,
    configuration: Option<&[u8]>,
) -> anyhow::Result<HostState> {
    let Some(path) = path else {
        return Ok(state);
    };
    let model = provider_component_model(world, configuration)?;
    let service = load_provider_service(&path, model)?;
    Ok(state.with_provider_service(std::sync::Arc::new(service)))
}

fn terminal_journal_root(configuration: Option<&[u8]>) -> anyhow::Result<trogonai_harness_types::SessionId> {
    let document = configuration
        .map(serde_json::from_slice::<serde_json::Value>)
        .transpose()?;
    let id = document
        .as_ref()
        .and_then(|document| document.pointer("/resume/id"))
        .and_then(serde_json::Value::as_str)
        .context("--terminal-journal requires --configuration with an explicit resume.id")?;
    Ok(trogonai_harness_types::SessionId::new(id.to_owned())?)
}

fn parse_native_options(arguments: impl IntoIterator<Item = String>) -> anyhow::Result<(bool, RunnerOptions)> {
    let mut native = false;
    let mut runner = RunnerOptions::default();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let options = &mut runner.bootstrap;
        match argument.as_str() {
            "--native" => native = true,
            "--terminal-journal" => {
                if runner.terminal_journal {
                    bail!("--terminal-journal may only be given once");
                }
                runner.terminal_journal = true;
            }
            "--configuration" => {
                let value = arguments
                    .next()
                    .context("--configuration requires the component's configuration document")?;
                if runner.configuration.replace(value.into_bytes()).is_some() {
                    bail!("--configuration may only be given once");
                }
            }
            "--script-sandbox" => {
                let value = arguments
                    .next()
                    .context("--script-sandbox requires the sandbox component's path")?;
                if runner.script_sandbox.replace(std::path::PathBuf::from(value)).is_some() {
                    bail!("--script-sandbox may only be given once");
                }
            }
            "--mcp-stdio-config" => {
                let path = std::path::PathBuf::from(
                    arguments
                        .next()
                        .context("--mcp-stdio-config requires an absolute path")?,
                );
                if !path.is_absolute() || runner.mcp_stdio_config.replace(path).is_some() {
                    bail!("--mcp-stdio-config requires one absolute path");
                }
            }
            "--lsp-component" => {
                let value = arguments
                    .next()
                    .context("--lsp-component requires the language-server component's path")?;
                if runner.lsp_component.replace(std::path::PathBuf::from(value)).is_some() {
                    bail!("--lsp-component may only be given once");
                }
            }
            "--provider-component" => {
                let value = arguments
                    .next()
                    .context("--provider-component requires the provider component's path")?;
                if runner
                    .provider_component
                    .replace(std::path::PathBuf::from(value))
                    .is_some()
                {
                    bail!("--provider-component may only be given once");
                }
            }
            "--allow-clipboard" => options.clipboard = true,
            "--allow-workspace-execute" => options.workspace_execute = true,
            "--allow-workspace-files" => options.workspace_files = true,
            "--file-tool-components" => {
                let value = arguments
                    .next()
                    .context("--file-tool-components requires the components' directory")?;
                if options
                    .file_tool_components
                    .replace(std::path::PathBuf::from(value))
                    .is_some()
                {
                    bail!("--file-tool-components may only be given once");
                }
            }
            "--definitions" => {
                let value = arguments
                    .next()
                    .context("--definitions requires the agent definition's directory")?;
                if options.definitions.replace(std::path::PathBuf::from(value)).is_some() {
                    bail!("--definitions may only be given once");
                }
            }
            "--admit-workspace" => options.admit_workspace = true,
            "--admit-process" => options.admit_process = true,
            "--admit-pty" => options.admit_pty = true,
            "--admit-desktop" => options.admit_desktop = true,
            "--admit-network" => options.admit_network = true,
            "--tool-component" => {
                let value = arguments.next().context("--tool-component requires a component path")?;
                options.tool_components.push(ToolComponentPath::new(value)?);
            }
            "--allow-open-url" => options.open_url = true,
            "--allow-usage-reports" => options.usage_reports = true,
            "--allow-network" => {
                if options.network.is_some() {
                    bail!("--allow-network cannot be combined with --allow-network-to");
                }
                options.network = Some(NetworkGrant::any_host());
            }
            "--allow-network-to" => {
                let host = arguments.next().context("--allow-network-to requires a host name")?;
                options.network = Some(match options.network.take() {
                    None => NetworkGrant::to_hosts([host]),
                    Some(grant) => grant
                        .and_host(&host)
                        .context("--allow-network-to cannot be combined with --allow-network")?,
                });
            }
            "--session-store" => {
                options.session_store = parse_store_flag("--session-store", &mut arguments)?;
            }
            "--oauth-store" => {
                options.oauth_store = parse_store_flag("--oauth-store", &mut arguments)?;
            }
            "--config-store" => {
                options.config_store = parse_store_flag("--config-store", &mut arguments)?;
            }
            "--prompt-history" => {
                options.prompt_history = parse_store_flag("--prompt-history", &mut arguments)?;
            }
            "--result-store" => {
                options.result_store = parse_store_flag("--result-store", &mut arguments)?;
            }
            _ => bail!("unknown option {argument:?}"),
        }
    }
    let options = &runner.bootstrap;
    if !native
        && (runner.terminal_journal
            || runner.script_sandbox.is_some()
            || runner.lsp_component.is_some()
            || runner.mcp_stdio_config.is_some()
            || options.clipboard
            || options.workspace_execute
            || options.workspace_files
            || options.file_tool_components.is_some()
            || options.definitions.is_some()
            || options.admit_workspace
            || options.admit_process
            || options.admit_pty
            || options.admit_desktop
            || options.admit_network
            || !options.tool_components.is_empty()
            || options.open_url
            || options.network.is_some()
            || options.usage_reports
            || overrides_native_stores(options))
    {
        bail!("capability and store flags require --native");
    }
    Ok((native, runner))
}

fn overrides_native_stores(options: &NativeBootstrapOptions) -> bool {
    !matches!(options.session_store, StoreSelection::Native)
        || !matches!(options.oauth_store, StoreSelection::Native)
        || !matches!(options.config_store, StoreSelection::Native)
        || !matches!(options.prompt_history, StoreSelection::Native)
        || !matches!(options.result_store, StoreSelection::Native)
}

fn parse_store_flag(flag: &str, arguments: &mut impl Iterator<Item = String>) -> anyhow::Result<StoreSelection> {
    let value = arguments
        .next()
        .with_context(|| format!("{flag} requires native, memory, or none"))?;
    parse_store_selection(&value)
}

fn parse_store_selection(value: &str) -> anyhow::Result<StoreSelection> {
    match value {
        "native" => Ok(StoreSelection::Native),
        "memory" => Ok(StoreSelection::Memory),
        "none" => Ok(StoreSelection::None),
        _ => bail!("unknown store {value:?}; expected native, memory, or none"),
    }
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
