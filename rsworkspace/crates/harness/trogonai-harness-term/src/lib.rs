//! Interactive trogonai terminal exposed as the `terminal` WASI 0.3 world.

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code, unused_imports))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the terminal's turn loop, conversation and agent turn name one another's state and events, so the coupling runs both ways by design"
    )
)]

use crate::constants::{
    BELL, MAX_SESSION_BYTES, MAX_SESSION_IMAGE_BYTES, MAX_STORED_HISTORY_TURNS, MODE_CONFIG_ID, MODEL_CONFIG_ID,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::IntoFuture;
use std::path::PathBuf;
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures_util::future::Either;
use trogonai_harness_agent::context_contract::Registry as ContextRegistry;
use trogonai_harness_agent::contract_gate::ContractSlot;
use trogonai_harness_agent::model_call_hook::ModelCallHook;
use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::run_command_tool::{WorkspaceExecuteError, WorkspaceExecutor};
use trogonai_harness_agent::startup_skills::LoadedSkills;
use trogonai_harness_agent::startup_state::StartupState;
use trogonai_harness_agent::tool_contracts::{
    ToolCallValidationResult, ToolExecutionRequest, ToolExecutionResult, ToolFailureKind,
};
use trogonai_harness_agent::turn_context::HostWorkspace;
use trogonai_harness_agent::{LifecycleContext, dispatch_session_end, dispatch_session_start};
use trogonai_harness_background::notification::{Cue, Notification, NotificationProvider, Preferences};
use trogonai_harness_background::notification_queue::{
    Attention, CuePlayer, NotificationQueue, NotificationSink, TURN_END_HANDLER, TurnEnd,
};
use trogonai_harness_contracts::hook::DuplicateHandlerName;
use trogonai_harness_contracts::{AttentionKind, HandlerName, Scope};
use trogonai_harness_core::app::{
    App as HostedApp, AppProviders, AppRuntimeComposition, AppliedInteractiveLaunch, CommandAttachment,
    InteractiveNotificationProvider, LaunchResumeTarget, run_wasm_terminal_with_bootstrap_async,
};
use trogonai_harness_core::app_bootstrap_runtime::{
    AppBootstrapRuntime, BootstrapApplication, BootstrapConfig, CapabilityProviders, PromptHistoryStartup,
};
use trogonai_harness_core::background_task::BackgroundTask;
use trogonai_harness_core::launch_document::LaunchDocument;
use trogonai_harness_gateway::NoCredits;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method, ResponseBody};
use trogonai_harness_host::http_redirect::{RedirectStep, redirect_step};
use trogonai_harness_host::secrets::{LaunchOutcome, NoSecretStore, UrlOpener};
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput, TerminalInputError, TerminalPoll};
use trogonai_harness_host::terminal_mode::{RawTerminalMode, TerminalMode, TerminalModeError};
use trogonai_harness_host::terminal_output::{TerminalFrameWriteError, TerminalOutput, TerminalOutputError};
use trogonai_harness_host::terminal_probe::{
    TerminalBackground, TerminalPosition, TerminalProbe, TerminalProbeError, TerminalRgb,
};
use trogonai_harness_host::terminal_window::{TerminalStream, TerminalWindow, TerminalWindowError};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clipboard, ClipboardError, Entropy, TerminalTitle, Timer};
use trogonai_harness_interaction::app_session_runtime::ResumeViewStage;
use trogonai_harness_interaction::app_session_runtime::{
    HistoryAppendMode, HostSessionMetadata, HostSessionStore, HostSessionStoreError, LoadedHostSession, Persistence,
};
use trogonai_harness_interaction::input_history_runtime::load_and_install_prompt_history;
use trogonai_harness_mcp::command_provider::{
    Outcome as McpOutcome, Provider as McpProvider, ProviderError as McpProviderError, Request as McpRequest,
    ServerCatalog as McpServerCatalog,
};
use trogonai_harness_session::durable_state::{DecodeLimits, DurableSessionState};
use trogonai_harness_session::durable_state_codec::decode_state;
#[cfg(test)]
use trogonai_harness_session::durable_state_codec::encode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::prompt_history::{
    AppendOutcome as PromptAppendOutcome, PromptHistoryError, PromptHistoryProvider,
};
use trogonai_harness_session::prompt_history_runtime::{
    InitializeOutcome as PromptHistoryInitializeOutcome, PromptHistoryContext, PromptHistoryRuntime,
};
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_session::session_envelope::{
    ImageRestoreNotice, cap_session_images, decode_session_envelope, encode_component_state, encode_session_envelope,
};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_skills::commands::{
    Command as SkillsCommand, CommandRequest as SkillsRequest, CommandResult as SkillsResult,
    Provider as SkillsProvider, ProviderError as SkillsProviderError,
};
use trogonai_harness_tooling::command_contract::{
    CommandResultSnapshot, CommandStatus, RunCommandResult, format_command_result,
};
use trogonai_harness_tooling::hooks::{HookRuntime, HookRuntimeView};
use trogonai_harness_tooling::host_tool_runtime::bind_result_to_call;
use trogonai_harness_types::{
    ContentHash, FinishedPrompt, HistoryTurn, ModelId, ReadCoverage, SemanticNotice, SessionId, ToolImage,
    ToolLinkedResource, ToolName, ToolOutputFragment, ToolReadEvidence, ToolResultMemory, ToolResultObservations,
    ToolStructuredContent, ToolUsage, TurnId, UnixMillis, WindowSize,
};
use trogonai_harness_workspace::WorkspaceAccess;
use wit_bindgen::rt::async_support::{FutureReader, StreamResult};

#[allow(unsafe_code)]
mod bindings;
mod constants;

use bindings::exports::trogonstack::trogonai::terminal_lifecycle::{Initialization, TerminalRunError};
use bindings::trogonstack::trogonai::clipboard::ClipboardError as WitClipboardError;
use bindings::trogonstack::trogonai::host_tools::{RichContent, ToolCall as WitToolCall, ToolError as HostToolError};
use bindings::trogonstack::trogonai::session_store::SessionError;
use bindings::trogonstack::trogonai::terminal_host::TerminalError as HostTerminalError;
use bindings::trogonstack::trogonai::url_opener::OpenOutcome;
use bindings::trogonstack::trogonai::workspace::WorkspaceError;
use bindings::trogonstack::trogonai_tool::types as wit_tool;
use bindings::wasi::http::types::{
    ErrorCode as WasiHttpError, Fields as WasiFields, Method as WasiMethod, Request as WasiRequest,
    Response as WasiResponse, Scheme as WasiScheme,
};

mod agent_turn;
mod children;
mod commands;
#[path = "../../../../wasm-shared/context_adapter.rs"]
mod context_adapter;
#[path = "../../../../wasm-shared/wasi_clock.rs"]
mod wasi_clock;
use wasi_clock::{WasiClock, WasiTimer};
mod conversation;
mod host_provider;
mod images;
mod interaction;
mod mcp;
mod mutations;
mod rendering;
// The retained-change code both guests compile lives in `wasm-shared`.
#[path = "../../../../wasm-shared/retained_mutation.rs"]
mod retained_mutation;
mod turn;
mod usage;
mod workspace_command;
mod workspace_review;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    New,
    Initialized,
    Running,
    Finished,
}

/// What `initialize` accepted and `run` consumes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Startup {
    initial_size: Option<WindowSize>,
    launch: LaunchDocument,
}

#[derive(Debug)]
struct Lifecycle {
    phase: Phase,
    startup: Option<Startup>,
}

impl Lifecycle {
    const fn new() -> Self {
        Self {
            phase: Phase::New,
            startup: None,
        }
    }

    fn initialize(&mut self, startup: Startup) -> Result<(), TerminalRunError> {
        if self.phase != Phase::New {
            return Err(TerminalRunError::AlreadyInitialized);
        }
        self.startup = Some(startup);
        self.phase = Phase::Initialized;
        Ok(())
    }

    fn begin_run(&mut self) -> Result<Startup, TerminalRunError> {
        if self.phase != Phase::Initialized {
            return Err(match self.phase {
                Phase::New => TerminalRunError::NotInitialized,
                Phase::Initialized => unreachable!(),
                Phase::Running | Phase::Finished => TerminalRunError::AlreadyInitialized,
            });
        }
        self.phase = Phase::Running;
        Ok(self
            .startup
            .clone()
            .expect("an initialized lifecycle recorded its startup"))
    }

    fn finish_run(&mut self) {
        self.phase = Phase::Finished;
    }

    fn shutdown(&mut self) -> Result<(), TerminalRunError> {
        if self.phase == Phase::New {
            return Err(TerminalRunError::NotInitialized);
        }
        self.phase = Phase::New;
        self.startup = None;
        Ok(())
    }
}

thread_local! {
    static LIFECYCLE: RefCell<Lifecycle> = const { RefCell::new(Lifecycle::new()) };
}

/// Decodes the host's launch document; absent bytes mean a plain launch.
fn parse_launch(configuration: Option<&[u8]>) -> Result<LaunchDocument, TerminalRunError> {
    configuration.map_or_else(
        || Ok(LaunchDocument::default()),
        |bytes| {
            trogonai_harness_core::launch_document::decode(bytes).map_err(|_| TerminalRunError::InvalidConfiguration)
        },
    )
}

fn initialize(options: Initialization) -> Result<(), TerminalRunError> {
    let launch = parse_launch(options.configuration.as_deref())?;
    if bindings::wasi::cli::terminal_stdin::get_terminal_stdin().is_none()
        || bindings::wasi::cli::terminal_stdout::get_terminal_stdout().is_none()
        || bindings::wasi::cli::terminal_stderr::get_terminal_stderr().is_none()
    {
        return Err(TerminalRunError::TerminalUnavailable);
    }

    let initial_size = options
        .initial_size
        .map(|size| WindowSize::new(size.rows, size.columns).ok_or(TerminalRunError::InvalidConfiguration));
    let initial_size = initial_size.transpose()?;
    prime_host_capabilities();
    LIFECYCLE.with(|state| state.borrow_mut().initialize(Startup { initial_size, launch }))
}

fn prime_host_capabilities() {
    let _ = wit_bindgen::rt::async_support::block_on(async {
        let _ = bindings::trogonstack::trogonai::config_store::get("terminal".to_owned()).await;
        let _ = bindings::trogonstack::trogonai::host_tools::list_tools().await;
        Ok::<(), ()>(())
    });
}

async fn run() -> Result<(), TerminalRunError> {
    let startup = LIFECYCLE.with(|state| state.borrow_mut().begin_run())?;
    let result = run_component(startup).await;
    if let Err(error) = &result {
        write_stderr(format!("trogonai-agent terminal failed: {error:?}\n").as_bytes());
    }
    LIFECYCLE.with(|state| state.borrow_mut().finish_run());
    result
}

fn shutdown() -> Result<(), TerminalRunError> {
    LIFECYCLE.with(|state| state.borrow_mut().shutdown())
}

fn write_stderr(bytes: &[u8]) {
    let (mut writer, reader) = bindings::wit_stream::new::<u8>();
    let completion = bindings::wasi::cli::stderr::write_via_stream(reader);
    let _ = wit_bindgen::rt::async_support::block_on(async {
        futures_util::future::join(
            async {
                let remaining = writer.write_all(bytes.to_vec()).await;
                drop(writer);
                remaining
            },
            completion.into_future(),
        )
        .await
    });
}

#[cfg(target_arch = "wasm32")]
async fn run_component(startup: Startup) -> Result<(), TerminalRunError> {
    let input = WasiTerminalInput::new();
    let output = WasiTerminalOutput;
    let terminal = HostTerminal::new(startup.initial_size);
    let title = HostTerminalTitle;
    let clock = Arc::new(WasiClock::new());
    let tracer = Tracer::new(clock.clone());
    let services = Services;
    let notifications = Notifications::new(&output, Arc::new(Tracer::new(clock.clone())));
    let secrets = NoSecretStore;
    let clipboard = WitClipboard;
    let workspace = wit_bindgen::rt::async_support::block_on(load_workspace());
    let workspace_root = workspace.as_ref().map_or_else(
        || "/workspace".to_owned(),
        |workspace| workspace.info.root.display().to_string(),
    );
    let runtime = Rc::new(
        wit_bindgen::rt::async_support::block_on(Runtime::load(
            clock,
            workspace_root,
            startup.launch.model.clone(),
            startup.launch.permission_mode,
        ))
        .map_err(|_| TerminalRunError::Failed)?,
    );
    *runtime.self_handle.borrow_mut() = Rc::downgrade(&runtime);
    let provider = host_provider::provider();
    let credits = NoCredits;
    // The terminal world imports no environment, so the sequences consult none.
    let environment = MapEnvironment::new();
    let providers = AppProviders {
        secrets: &secrets,
        clipboard: &clipboard,
        devbox: None,
        context: &runtime.context,
        workspace_host: workspace.as_ref().map(|workspace| &workspace.info),
        workspace_executor: workspace
            .as_ref()
            .map(|workspace| &workspace.executor as &dyn WorkspaceExecutor),
        mcp_commands: &services,
        skills_commands: &services,
        urls: &services,
        credits: &credits,
        agent_stream: provider.as_ref(),
        title_model: None,
        notifications: &notifications,
        snapshot_discarder: &images::HostImageSnapshots,
        environment: &environment,
        runtime: runtime.as_ref(),
    };

    let launch = &startup.launch.launch;
    let result = run_wasm_terminal_with_bootstrap_async(
        &terminal,
        &input,
        &output,
        &terminal,
        &title,
        &tracer,
        providers,
        env!("CARGO_PKG_VERSION"),
        launch,
        |app| {
            let mut bootstrap_providers = HostedBootstrapProviders {
                startup: Some(hosted_startup_state(&runtime)),
            };
            let mut bootstrap_app = HostedBootstrapApplication {
                app,
                runtime: runtime.as_ref(),
                launch,
            };
            wit_bindgen::rt::async_support::block_on(AppBootstrapRuntime::bootstrap(
                &mut bootstrap_app,
                &mut bootstrap_providers,
                BootstrapConfig {
                    footer_rows: trogonai_harness_core::app::FOOTER_ROWS,
                    default_model: trogonai_harness_gateway::DEFAULT_MODEL,
                    default_agent_step_limit: trogonai_harness_config::MaxAgentSteps::default(),
                    trogonai_version: env!("CARGO_PKG_VERSION"),
                    record_requested: launch.record_requested,
                },
            ))
            .map_err(|error| trogonai_harness_core::app::AppError::Runtime(error.to_string()))?;
            Ok(())
        },
    )
    .await;
    let settled = runtime.turns.settle_interrupted(
        &runtime,
        trogonai_harness_types::history::InterruptedTerminalReason::Cancelled,
    );
    runtime.policies.sync_session(&runtime.workspace_root, None).await;
    if let Some(language) = &runtime.language {
        language.services.shutdown().await;
    }
    result.map_err(|_| TerminalRunError::Failed)?;
    settled.map_err(|_| TerminalRunError::Failed)?;
    if runtime.shutdown_failed.get() {
        Err(TerminalRunError::Failed)
    } else {
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn run_component(_startup: Startup) -> Result<(), TerminalRunError> {
    Err(TerminalRunError::TerminalUnavailable)
}

struct WasiTerminalInput {
    reader: RefCell<wit_bindgen::rt::async_support::StreamReader<u8>>,
}

impl WasiTerminalInput {
    fn new() -> Self {
        let (reader, completion) = bindings::wasi::cli::stdin::read_via_stream();
        drop(completion);
        Self {
            reader: RefCell::new(reader),
        }
    }
}

/// The host's `poll-input` deadline for one wait.
///
/// `None` waits forever and `Some(0)` only looks. A bounded wait rounds up
/// to whole milliseconds so a short wait stays a wait instead of becoming a
/// busy look.
fn poll_timeout_ms(timeout: PollTimeout) -> Option<u32> {
    match timeout {
        PollTimeout::Immediate => Some(0),
        PollTimeout::Until(duration) => {
            let millis = duration.as_millis() + u128::from(duration.subsec_nanos() % 1_000_000 != 0);
            Some(u32::try_from(millis).unwrap_or(u32::MAX))
        }
        PollTimeout::Forever => None,
    }
}

impl TerminalInput for WasiTerminalInput {
    fn poll_input(&self, timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
        match wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::terminal_host::poll_input(
            poll_timeout_ms(timeout),
        )) {
            Ok(bindings::trogonstack::trogonai::terminal_host::InputReadiness::Readable) => {
                Ok(TerminalPoll::readable())
            }
            Ok(bindings::trogonstack::trogonai::terminal_host::InputReadiness::TimedOut) => Ok(TerminalPoll::default()),
            Ok(bindings::trogonstack::trogonai::terminal_host::InputReadiness::HungUp) => Ok(TerminalPoll::hung_up()),
            Err(error) => Err(terminal_input_error(error)),
        }
    }

    fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
        if out.is_empty() {
            return Ok(0);
        }
        let buffer = Vec::with_capacity(out.len());
        let (_, bytes) = wit_bindgen::rt::async_support::block_on(self.reader.borrow_mut().read(buffer));
        let count = bytes.len().min(out.len());
        out[..count].copy_from_slice(&bytes[..count]);
        Ok(count)
    }
}

#[derive(Debug, Clone, Copy)]
struct WasiTerminalOutput;

impl TerminalOutput for WasiTerminalOutput {
    fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
        let (mut writer, reader) = bindings::wit_stream::new::<u8>();
        let completion = bindings::wasi::cli::stdout::write_via_stream(reader);
        let (remaining, completion) = wit_bindgen::rt::async_support::block_on(async {
            futures_util::future::join(
                async {
                    let remaining = writer.write_all(bytes.to_vec()).await;
                    drop(writer);
                    remaining
                },
                completion.into_future(),
            )
            .await
        });
        if !remaining.is_empty() {
            return Err(TerminalFrameWriteError::new(
                bytes.len() - remaining.len(),
                TerminalOutputError::Failed("stdout dropped the terminal frame".to_owned()),
            ));
        }
        completion.map_err(|error| {
            TerminalFrameWriteError::new(
                bytes.len(),
                TerminalOutputError::Failed(format!("WASI stdout failed: {error:?}")),
            )
        })
    }
}

#[derive(Debug)]
struct HostTerminal {
    last_size: Cell<Option<WindowSize>>,
}

impl HostTerminal {
    const fn new(initial_size: Option<WindowSize>) -> Self {
        Self {
            last_size: Cell::new(initial_size),
        }
    }

    fn current_size(&self) -> Result<WindowSize, TerminalWindowError> {
        let result = wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::terminal_host::size());
        if let Ok(size) = result
            && let Some(size) = WindowSize::new(size.rows, size.columns)
        {
            self.last_size.set(Some(size));
            return Ok(size);
        }
        self.last_size
            .get()
            .ok_or(TerminalWindowError::UnableToReadTerminalSize)
    }
}

impl TerminalProbe for HostTerminal {
    fn stdin_is_interactive(&self) -> bool {
        true
    }

    fn query_cursor_position(&self) -> Result<TerminalPosition, TerminalProbeError> {
        let cursor =
            wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::terminal_host::cursor_position())
                .map_err(probe_error)?;
        TerminalPosition::new(cursor.row, cursor.column).ok_or(TerminalProbeError::InvalidResponse)
    }

    fn query_background(&self) -> Result<TerminalBackground, TerminalProbeError> {
        let background = wit_bindgen::rt::async_support::block_on(
            bindings::trogonstack::trogonai::terminal_host::query_background(),
        )
        .map_err(probe_error)?;
        Ok(TerminalBackground {
            light: background.light,
            rgb: TerminalRgb {
                red: background.color.red,
                green: background.color.green,
                blue: background.color.blue,
            },
        })
    }
}

impl TerminalMode for HostTerminal {
    fn ensure_interactive(&self) -> Result<(), TerminalModeError> {
        Ok(())
    }

    fn enter_raw(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        set_raw_mode(true)?;
        Ok(Box::new(HostRawTerminal { raw: true }))
    }

    fn enter_raw_flushing(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        self.enter_raw()
    }
}

impl TerminalWindow for HostTerminal {
    fn size(&self, _stream: TerminalStream) -> Result<WindowSize, TerminalWindowError> {
        self.current_size()
    }
}

#[derive(Debug)]
struct HostRawTerminal {
    raw: bool,
}

impl RawTerminalMode for HostRawTerminal {
    fn is_raw(&self) -> bool {
        self.raw
    }

    fn restore(&mut self) -> Result<(), TerminalModeError> {
        if self.raw {
            set_raw_mode(false)?;
            self.raw = false;
        }
        Ok(())
    }

    fn reapply(&mut self) -> Result<(), TerminalModeError> {
        if !self.raw {
            set_raw_mode(true)?;
            self.raw = true;
        }
        Ok(())
    }
}

fn set_raw_mode(enabled: bool) -> Result<(), TerminalModeError> {
    wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::terminal_host::set_raw_mode(enabled))
        .map_err(|error| TerminalModeError::Failed(format!("{error:?}")))
}

#[derive(Debug, Clone, Copy)]
struct HostTerminalTitle;

impl TerminalTitle for HostTerminalTitle {
    fn set_model(&self, model: &ModelId) {
        let _ = wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::terminal_host::set_title(
            model.to_string(),
        ));
    }

    fn clear(&self) {
        let _ = wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::terminal_host::set_title(
            String::new(),
        ));
    }
}

fn terminal_input_error(error: bindings::trogonstack::trogonai::terminal_host::TerminalError) -> TerminalInputError {
    match error {
        HostTerminalError::Unavailable => TerminalInputError::Unsupported,
        HostTerminalError::HungUp => TerminalInputError::Failed("terminal hung up".to_owned()),
        HostTerminalError::InvalidSize => TerminalInputError::Failed("invalid terminal size".to_owned()),
        HostTerminalError::TimedOut => TerminalInputError::Failed("terminal query timed out".to_owned()),
        HostTerminalError::Failed => TerminalInputError::Failed("terminal host failed".to_owned()),
    }
}

fn probe_error(error: HostTerminalError) -> TerminalProbeError {
    match error {
        HostTerminalError::Unavailable => TerminalProbeError::Unsupported,
        HostTerminalError::TimedOut => TerminalProbeError::TimedOut,
        HostTerminalError::HungUp => TerminalProbeError::Failed("terminal hung up".to_owned()),
        HostTerminalError::InvalidSize => TerminalProbeError::Failed("invalid terminal size".to_owned()),
        HostTerminalError::Failed => TerminalProbeError::Failed("terminal host failed".to_owned()),
    }
}

#[derive(Debug, Clone, Copy)]
struct WitClipboard;

#[async_trait]
impl Clipboard for WitClipboard {
    async fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        bindings::trogonstack::trogonai::clipboard::write_text(text.to_owned())
            .await
            .map_err(map_clipboard_error)
    }
}

fn map_clipboard_error(error: WitClipboardError) -> ClipboardError {
    match error {
        WitClipboardError::Unavailable | WitClipboardError::Denied => ClipboardError::Unsupported,
        WitClipboardError::TooLarge | WitClipboardError::Failed => ClipboardError::Failed,
    }
}

#[derive(Debug, Clone, Copy)]
struct WasiHttpTransport;

#[async_trait]
impl HttpTransport for WasiHttpTransport {
    /// Sends `request`, following redirects the way the native client does;
    /// the WASI client itself answers with the redirect.
    async fn send(&self, mut request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut followed = 0;
        loop {
            let response = send_once(&request).await?;
            let location = response.headers.get("location").map(String::as_str);
            match redirect_step(&request, response.status, location, followed) {
                RedirectStep::Deliver => return Ok(response),
                RedirectStep::Follow(next) => {
                    drop(response);
                    request = next;
                    followed += 1;
                }
                RedirectStep::Refuse(error) => return Err(error),
            }
        }
    }
}

/// One exchange: sends `request` and resolves once the response head arrives.
async fn send_once(request: &HttpRequest) -> Result<HttpResponse, HttpError> {
    let (scheme, authority, path) = split_url(&request.url)?;
    let headers = request
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), value.as_bytes().to_vec()))
        .collect::<Vec<_>>();
    let fields = WasiFields::from_list(&headers).map_err(|error| HttpError::InvalidRequest(error.to_string()))?;
    let (body_writer, body_reader) = request.body.as_ref().map_or((None, None), |body| {
        let (writer, reader) = bindings::wit_stream::new::<u8>();
        (Some((writer, body.to_vec())), Some(reader))
    });
    let (outgoing, transmitted) = WasiRequest::new(fields, body_reader, bindings::empty_trailers_future(), None);
    outgoing
        .set_method(&map_http_method(request.method))
        .map_err(|()| HttpError::InvalidRequest("invalid method".to_owned()))?;
    outgoing
        .set_scheme(Some(&scheme))
        .map_err(|()| HttpError::InvalidRequest("invalid URL scheme".to_owned()))?;
    outgoing
        .set_authority(Some(&authority))
        .map_err(|()| HttpError::InvalidRequest("invalid URL authority".to_owned()))?;
    outgoing
        .set_path_with_query(Some(&path))
        .map_err(|()| HttpError::InvalidRequest("invalid URL path".to_owned()))?;

    let response = if let Some((mut writer, body)) = body_writer {
        // The transmission verdict is raced against the response, never
        // awaited in turn: the host settles it only when the connection is
        // done, which for a streamed response is after the body this call has
        // yet to read. A verdict that arrives first (a refused body) is typed;
        // one that has not arrived is left to the response and its body.
        let send = pin!(bindings::wasi::http::client::send(outgoing));
        let transmitted = pin!(transmitted.into_future());
        let ((response, verdict), remaining) = futures_util::future::join(
            async move {
                match futures_util::future::select(send, transmitted).await {
                    Either::Left((response, _)) => (response, Ok(())),
                    Either::Right((verdict, send)) => (send.await, verdict),
                }
            },
            async move {
                let remaining = writer.write_all(body).await;
                drop(writer);
                remaining
            },
        )
        .await;
        request_transmission(remaining.len(), verdict)?;
        response
    } else {
        bindings::wasi::http::client::send(outgoing).await
    }
    .map_err(map_http_error)?;

    let status = response.get_status_code();
    let response_headers = response
        .get_headers()
        .copy_all()
        .into_iter()
        .filter_map(|(name, value)| {
            String::from_utf8(value)
                .ok()
                .map(|value| (name.to_ascii_lowercase(), value))
        })
        .collect::<BTreeMap<_, _>>();
    let (body, trailers) = WasiResponse::consume_body(response, bindings::finished_body_future());
    Ok(HttpResponse {
        status,
        headers: response_headers,
        body: response_body(body, trailers),
    })
}

fn split_url(url: &str) -> Result<(WasiScheme, String, String), HttpError> {
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (WasiScheme::Https, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (WasiScheme::Http, rest)
    } else {
        return Err(HttpError::InvalidRequest("URL must be HTTP or HTTPS".to_owned()));
    };
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, "/".to_owned()), |(authority, path)| {
            (authority, format!("/{path}"))
        });
    if authority.is_empty() {
        return Err(HttpError::InvalidRequest("URL has no authority".to_owned()));
    }
    Ok((scheme, authority.to_owned(), path))
}

fn map_http_method(method: Method) -> WasiMethod {
    match method {
        Method::Get => WasiMethod::Get,
        Method::Post => WasiMethod::Post,
        Method::Put => WasiMethod::Put,
        Method::Delete => WasiMethod::Delete,
    }
}

/// The verdict on a request body, from what the host said of its
/// transmission and how much of it was never even handed over.
///
/// A transmission error is typed like any other transport failure: the
/// timeouts are [`HttpError::Timeout`], the rest a transport error that may
/// have reached the server. A body the host stopped taking without reporting
/// an error is a transport error too; the server did not get what was sent.
fn request_transmission(unwritten: usize, transmitted: Result<(), WasiHttpError>) -> Result<(), HttpError> {
    transmitted.map_err(map_http_error)?;
    if unwritten > 0 {
        return Err(HttpError::Transport {
            message: format!("HTTP request body stream closed with {unwritten} bytes unwritten"),
            possibly_delivered: true,
        });
    }
    Ok(())
}

fn map_http_error(error: WasiHttpError) -> HttpError {
    match error {
        WasiHttpError::ConnectionTimeout
        | WasiHttpError::ConnectionReadTimeout
        | WasiHttpError::ConnectionWriteTimeout
        | WasiHttpError::HttpResponseTimeout => HttpError::Timeout,
        _ => HttpError::Transport {
            message: error.to_string(),
            possibly_delivered: true,
        },
    }
}

/// Adapts a WASI response body to the Rust contract.
///
/// The byte stream ending is not by itself the end of the body: the
/// completion future says whether the body finished or the connection failed
/// partway. A failure becomes the stream's final item so a truncated model
/// reply is not mistaken for a complete one.
fn response_body(
    body: wit_bindgen::rt::async_support::StreamReader<u8>,
    trailers: FutureReader<Result<Option<bindings::wasi::http::types::Trailers>, WasiHttpError>>,
) -> ResponseBody {
    Box::pin(futures_util::stream::unfold(
        Some((body, trailers)),
        |state| async move {
            let (mut body, trailers) = state?;
            loop {
                let (status, bytes) = body.read(Vec::with_capacity(16 * 1024)).await;
                if !bytes.is_empty() {
                    return Some((Ok(bytes.into()), Some((body, trailers))));
                }
                if !matches!(status, StreamResult::Complete(_)) {
                    break;
                }
            }
            body_completion_error(trailers.await).map(|error| (Err(error), None))
        },
    ))
}

/// The error a body ended with, if its completion reported one.
fn body_completion_error<T>(completion: Result<Option<T>, WasiHttpError>) -> Option<HttpError> {
    completion.err().map(map_http_error)
}

struct WitWorkspace {
    info: HostWorkspace,
    executor: WitWorkspaceExecutor,
}

async fn load_workspace() -> Option<WitWorkspace> {
    let info = bindings::trogonstack::trogonai::workspace::info()
        .await
        .ok()
        .flatten()?;
    Some(WitWorkspace {
        info: HostWorkspace {
            root: PathBuf::from(&info.root),
            cwd: PathBuf::from(&info.cwd),
            home: PathBuf::from(&info.home),
        },
        executor: WitWorkspaceExecutor,
    })
}

#[derive(Debug, Clone, Copy)]
struct WitWorkspaceExecutor;

#[async_trait]
impl WorkspaceExecutor for WitWorkspaceExecutor {
    async fn execute(
        &self,
        command: &str,
        cwd: &str,
        timeout: Duration,
    ) -> Result<RunCommandResult, WorkspaceExecuteError> {
        let timeout_ms = u32::try_from(timeout.as_millis()).map_err(|_| WorkspaceExecuteError::InvalidInput)?;
        let result = bindings::trogonstack::trogonai::workspace::execute(command.to_owned(), timeout_ms)
            .await
            .map_err(map_workspace_error)?;
        let stdout = String::from_utf8_lossy(&result.stdout.bytes).into_owned();
        let stderr = String::from_utf8_lossy(&result.stderr.bytes).into_owned();
        let mut formatted = format_command_result(&CommandResultSnapshot {
            command: command.to_owned(),
            cwd: cwd.to_owned(),
            status: CommandStatus::ExitCode(i64::from(result.exit_code)),
            stdout_display: stdout,
            stderr_display: stderr,
            stdout_bytes: usize::try_from(result.stdout.total_bytes).unwrap_or(usize::MAX),
            stderr_bytes: usize::try_from(result.stderr.total_bytes).unwrap_or(usize::MAX),
            output_incomplete: false,
            duration_ms: None,
        });
        if let Some(record) = formatted.command_result.as_mut() {
            record.truncated = result.stdout.truncated || result.stderr.truncated;
        }
        Ok(formatted)
    }
}

fn map_workspace_error(error: WorkspaceError) -> WorkspaceExecuteError {
    match error {
        WorkspaceError::Unavailable => WorkspaceExecuteError::Unavailable,
        WorkspaceError::InvalidInput => WorkspaceExecuteError::InvalidInput,
        WorkspaceError::Deadline => WorkspaceExecuteError::Deadline,
        WorkspaceError::Cancelled
        | WorkspaceError::InvalidContract
        | WorkspaceError::Denied
        | WorkspaceError::TooLarge
        | WorkspaceError::Failed => WorkspaceExecuteError::HostFailure,
    }
}

#[derive(Debug, Default)]
struct Services;

#[async_trait(?Send)]
impl McpProvider for Services {
    async fn handle(&self, rest: &str, request: &McpRequest<'_>) -> Result<McpOutcome, McpProviderError> {
        mcp::answer(rest, request)
    }
}

#[async_trait]
impl SkillsProvider for Services {
    fn parse<'input>(&self, rest: &'input str) -> SkillsCommand<'input> {
        SkillsCommand::parse(rest)
    }

    async fn execute(
        &self,
        _command: SkillsCommand<'_>,
        _request: SkillsRequest<'_>,
    ) -> Result<SkillsResult, SkillsProviderError> {
        Err(SkillsProviderError::new(
            "skills are unavailable in this component profile",
        ))
    }
}

#[async_trait]
impl UrlOpener for Services {
    async fn launch(&self, url: &str) -> LaunchOutcome {
        match bindings::trogonstack::trogonai::url_opener::open(url.to_owned()).await {
            OpenOutcome::Opened => LaunchOutcome::Opened,
            OpenOutcome::Unsupported | OpenOutcome::Denied | OpenOutcome::Failed => LaunchOutcome::NotLaunched,
        }
    }
}

/// Where the lifecycle hooks leave a notification until the screen allows it.
struct QueuedNotifications {
    queue: Mutex<NotificationQueue>,
    presentation_pending: Mutex<bool>,
}

impl QueuedNotifications {
    fn new() -> Self {
        Self {
            queue: Mutex::new(NotificationQueue::new()),
            presentation_pending: Mutex::new(false),
        }
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, NotificationQueue> {
        self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn presentation_pending(&self) -> std::sync::MutexGuard<'_, bool> {
        self.presentation_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl NotificationSink for QueuedNotifications {
    fn preferences(&self) -> Preferences {
        self.queue().preferences()
    }

    fn queue(&self, notification: Notification) {
        *self.presentation_pending() = true;
        self.queue().queue(notification, true);
    }
}

/// Notifications for a guest that has no audio device.
///
/// The native surface writes a chime out and asks the platform to play it.
/// A component has no process to spawn and no speaker to reach, so every cue
/// is what the native player also falls back to when audio is unavailable:
/// one ring of the terminal bell, written through whatever the frames are
/// drawn on, which the emulator or multiplexer turns into whatever the person
/// configured.
struct Notifications<'a> {
    queued: Arc<QueuedNotifications>,
    output: &'a dyn TerminalOutput,
    lifecycle_runtime: Mutex<Option<HookRuntime>>,
}

impl<'a> Notifications<'a> {
    fn new(output: &'a dyn TerminalOutput, tracer: Arc<Tracer>) -> Self {
        Self {
            queued: Arc::new(QueuedNotifications::new()),
            output,
            lifecycle_runtime: Mutex::new(Some(HookRuntime::new(tracer))),
        }
    }

    fn ring(&self) {
        let _ = self.output.write_frame(BELL);
    }
}

impl CuePlayer for Notifications<'_> {
    fn play(&self, _cue: Cue) {
        self.ring();
    }

    fn play_attention(&self, _cue: Cue) {
        self.ring();
    }
}

impl NotificationProvider for Notifications<'_> {
    fn configure(&self) -> Result<(), DuplicateHandlerName> {
        Ok(())
    }

    fn set_preferences(&self, preferences: Preferences) {
        self.queued.queue().set_preferences(preferences);
    }

    fn preferences(&self) -> Preferences {
        self.queued.queue().preferences()
    }

    fn max_enabled(&self) -> bool {
        self.queued.queue().max_enabled()
    }

    fn queue(&self, notification: Notification) {
        NotificationSink::queue(self.queued.as_ref(), notification);
    }

    fn presentation_finished(&self) {
        *self.queued.presentation_pending() = false;
    }

    fn flush(&self) {
        let presentation_pending = *self.queued.presentation_pending();
        self.queued.queue().flush(self, presentation_pending);
    }

    fn play_cue(&self, cue: Cue) {
        self.queued.queue().play_cue(self, cue);
    }

    fn play_max_cue(&self, cue: Cue) {
        self.queued.queue().play_max_cue(self, cue);
    }

    fn dispatch_attention_required(&self, _turn_id: TurnId, _kind: AttentionKind) {}
}

impl InteractiveNotificationProvider for Notifications<'_> {
    fn configure_lifecycle(&self) -> Result<HookRuntimeView, DuplicateHandlerName> {
        let Some(mut runtime) = self
            .lifecycle_runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return Err(DuplicateHandlerName {
                name: HandlerName::new(TURN_END_HANDLER).expect("the production notification handler name is valid"),
            });
        };
        let sink = Arc::clone(&self.queued) as Arc<dyn NotificationSink>;
        runtime.register_post_turn_end(Arc::new(TurnEnd::new(Arc::clone(&sink))))?;
        runtime.register_attention_required(Arc::new(Attention::new(sink)))?;
        Ok(runtime.freeze())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RawLoadedSession {
    value: Vec<u8>,
    revision: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RawSessionMetadata {
    id: String,
    updated_at_ms: i64,
}

trait SessionStoreBindings {
    fn load(&self, id: &str) -> Result<Option<RawLoadedSession>, SessionError>;
    fn commit(&self, id: &str, value: Vec<u8>, expected_revision: Option<Vec<u8>>) -> Result<Vec<u8>, SessionError>;
    fn list(&self) -> Result<Vec<RawSessionMetadata>, SessionError>;
}

#[derive(Debug, Clone, Copy)]
struct WitSessionStoreBindings;

impl SessionStoreBindings for WitSessionStoreBindings {
    fn load(&self, id: &str) -> Result<Option<RawLoadedSession>, SessionError> {
        wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::session_store::load(id.to_owned()))
            .map(|loaded| {
                loaded.map(|loaded| RawLoadedSession {
                    value: loaded.value,
                    revision: loaded.revision,
                })
            })
    }

    fn commit(&self, id: &str, value: Vec<u8>, expected_revision: Option<Vec<u8>>) -> Result<Vec<u8>, SessionError> {
        wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::session_store::commit(
            id.to_owned(),
            value,
            expected_revision,
        ))
    }

    fn list(&self) -> Result<Vec<RawSessionMetadata>, SessionError> {
        wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::session_store::list_sessions()).map(
            |entries| {
                entries
                    .into_iter()
                    .map(|entry| RawSessionMetadata {
                        id: entry.id,
                        updated_at_ms: entry.updated_at_ms,
                    })
                    .collect()
            },
        )
    }
}

#[derive(Debug)]
struct WitHostSessionStore<B = WitSessionStoreBindings> {
    bindings: B,
    images: RefCell<BTreeMap<String, Vec<u8>>>,
    restore_notices: RefCell<Vec<ImageRestoreNotice>>,
}

impl Default for WitHostSessionStore {
    fn default() -> Self {
        Self {
            bindings: WitSessionStoreBindings,
            images: RefCell::default(),
            restore_notices: RefCell::default(),
        }
    }
}

impl<B: SessionStoreBindings> HostSessionStore for WitHostSessionStore<B> {
    fn load(&self, id: &SessionId) -> Result<Option<LoadedHostSession>, HostSessionStoreError> {
        let loaded = match self.bindings.load(id.as_str()) {
            Ok(loaded) => loaded,
            Err(SessionError::NotFound) => return Ok(None),
            Err(error) => return Err(map_load_session_error(error)),
        };
        loaded
            .map(|loaded| {
                if loaded.value.len() > MAX_SESSION_BYTES {
                    return Err(HostSessionStoreError::SessionTooLarge);
                }
                let text = std::str::from_utf8(&loaded.value).map_err(|_| HostSessionStoreError::InvalidSession)?;
                let (text, images, notices) = decode_session_envelope(text);
                let state = decode_state(
                    &text,
                    DecodeLimits {
                        max_history_turns: MAX_STORED_HISTORY_TURNS,
                        max_value_bytes: MAX_SESSION_BYTES,
                    },
                )
                .map_err(|_| HostSessionStoreError::InvalidSession)?;
                if state.id != *id {
                    return Err(HostSessionStoreError::InvalidSession);
                }
                *self.images.borrow_mut() = images;
                *self.restore_notices.borrow_mut() = notices;
                Ok(LoadedHostSession {
                    state,
                    revision: loaded.revision,
                })
            })
            .transpose()
    }

    fn commit(
        &self,
        state: &DurableSessionState,
        expected_revision: Option<&[u8]>,
    ) -> Result<Vec<u8>, HostSessionStoreError> {
        let encoded = encode_component_state(state).map_err(|_| HostSessionStoreError::InvalidSession)?;
        let ordered = {
            let images = self.images.borrow();
            state
                .history
                .turns()
                .iter()
                .filter_map(|turn| turn.user())
                .flat_map(|user| &user.images)
                .filter_map(|image| image.snapshot_sha256.as_ref())
                .filter_map(|digest| images.get(digest).map(|bytes| (digest.clone(), bytes.clone())))
                .collect::<Vec<_>>()
        };
        let (kept, dropped) = cap_session_images(ordered.into_iter(), MAX_SESSION_IMAGE_BYTES);
        let encoded = encode_session_envelope(&encoded, &kept, &dropped);
        if encoded.len() > MAX_SESSION_BYTES {
            return Err(HostSessionStoreError::SessionTooLarge);
        }
        let revision = self
            .bindings
            .commit(
                state.id.as_str(),
                encoded.into_bytes(),
                expected_revision.map(<[u8]>::to_vec),
            )
            .map_err(map_commit_session_error)?;
        *self.images.borrow_mut() = kept;
        Ok(revision)
    }

    fn list(&self) -> Result<Vec<HostSessionMetadata>, HostSessionStoreError> {
        self.bindings
            .list()
            .map_err(map_list_session_error)?
            .into_iter()
            .map(|entry| {
                Ok(HostSessionMetadata {
                    id: SessionId::new(entry.id).map_err(|_| HostSessionStoreError::InvalidSession)?,
                    updated_at: UnixMillis::new(entry.updated_at_ms),
                })
            })
            .collect()
    }
}

fn map_load_session_error(error: SessionError) -> HostSessionStoreError {
    match error {
        SessionError::Unavailable => HostSessionStoreError::Unavailable,
        SessionError::NotFound => HostSessionStoreError::LoadFailed,
        SessionError::TooLarge => HostSessionStoreError::SessionTooLarge,
        SessionError::RevisionConflict | SessionError::Failed => HostSessionStoreError::LoadFailed,
        SessionError::InvalidRecord => HostSessionStoreError::InvalidSession,
    }
}

fn map_commit_session_error(error: SessionError) -> HostSessionStoreError {
    match error {
        SessionError::Unavailable => HostSessionStoreError::Unavailable,
        SessionError::TooLarge => HostSessionStoreError::SessionTooLarge,
        SessionError::RevisionConflict => HostSessionStoreError::RevisionConflict,
        SessionError::InvalidRecord => HostSessionStoreError::InvalidSession,
        SessionError::NotFound | SessionError::Failed => HostSessionStoreError::CommitFailed,
    }
}

fn map_list_session_error(error: SessionError) -> HostSessionStoreError {
    match error {
        SessionError::Unavailable => HostSessionStoreError::Unavailable,
        SessionError::InvalidRecord => HostSessionStoreError::InvalidSession,
        SessionError::TooLarge | SessionError::NotFound | SessionError::RevisionConflict | SessionError::Failed => {
            HostSessionStoreError::ListFailed
        }
    }
}

struct RuntimeSessionState {
    persistence: Persistence,
    session: SessionRuntime,
    usage: trogonai_harness_types::ProviderUsage,
}

/// Bytes `persist_accepted_model` stores; [`restored_model`] reads them back.
fn stored_model_bytes(model: &ModelId) -> Vec<u8> {
    model.as_str().as_bytes().to_vec()
}

/// The model a restarted terminal starts with.
///
/// `stored` is whatever [`stored_model_bytes`] wrote last run. Anything that
/// is not a valid model id, including nothing, falls back to the gateway
/// default rather than failing startup.
fn restored_model(stored: Option<Vec<u8>>) -> ModelId {
    stored
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|model| ModelId::new(model).ok())
        .unwrap_or_else(|| {
            ModelId::new(trogonai_harness_gateway::DEFAULT_MODEL)
                .expect("the gateway default model is a valid model id")
        })
}

/// The model this launch starts with: the one the launch named, else the one
/// restored from the last run. A named model is not persisted here; it is
/// written down once a turn accepts it, like any other model change.
fn initial_model(requested: Option<ModelId>, stored: Option<Vec<u8>>) -> ModelId {
    requested.unwrap_or_else(|| restored_model(stored))
}

fn restored_permission_mode(stored: Option<Vec<u8>>) -> trogonai_harness_contracts::PermissionMode {
    match stored.as_deref() {
        Some(b"ask") => trogonai_harness_contracts::PermissionMode::Ask,
        Some(b"auto") => trogonai_harness_contracts::PermissionMode::Auto,
        Some(b"full-access") => trogonai_harness_contracts::PermissionMode::Yolo,
        _ => trogonai_harness_contracts::PermissionMode::default(),
    }
}

fn initial_permission_mode(
    requested: Option<trogonai_harness_contracts::PermissionMode>,
    stored: Option<Vec<u8>>,
) -> trogonai_harness_contracts::PermissionMode {
    requested.unwrap_or_else(|| restored_permission_mode(stored))
}

struct Runtime {
    self_handle: RefCell<std::rc::Weak<Runtime>>,
    shutdown_failed: Cell<bool>,
    interaction: Arc<interaction::Interaction>,
    host_definitions: Vec<wit_tool::Definition>,
    clock: Arc<WasiClock>,
    context: ContextRegistry,
    next_context_turn: Cell<u64>,
    workspace_root: String,
    host_tools: Vec<ToolName>,
    /// Model applied to every fresh session; restored from the config store.
    initial_model: ModelId,
    model_override: Option<ModelId>,
    initial_permission_mode: trogonai_harness_contracts::PermissionMode,
    turns: turn::SessionTurns,
    image_id: Cell<trogonai_harness_images::ImageIdCounter>,
    command_attachment: RefCell<CommandAttachment>,
    host_store: Rc<WitHostSessionStore>,
    prompt_history: RefCell<PromptHistoryRuntime>,
    session_state: RefCell<RuntimeSessionState>,
    rendering: RefCell<rendering::Rendering>,
    usage_menu: RefCell<usage::Usage>,
    /// The host's MCP broker, when the host declared one: the tools the model
    /// may search, select and call. One per terminal, because it holds the
    /// host's catalogue watch for as long as it lives.
    language: Option<trogonai_harness_acp::server::OpenedLanguage>,
    journal_granted: bool,
    mcp: Option<Arc<trogonai_harness_guest_backend::terminal_backend::WitMcpBroker>>,
    scripts: Option<Arc<dyn trogonai_harness_host::script_sandbox::ScriptSandbox>>,
    policies: TerminalPolicies,
}

#[derive(Default)]
struct TerminalPolicies {
    lifecycle_view: HookRuntimeView,
    announced_session: RefCell<Option<(SessionId, bool)>>,
    model_call_hook: Option<Arc<dyn ModelCallHook>>,
    contract_slot: ContractSlot,
}

impl TerminalPolicies {
    fn requires_agent(&self) -> bool {
        self.lifecycle_view.has_turn_start()
            || self.contract_slot.current().is_some()
            || self.model_call_hook.is_some()
            || self.lifecycle_view.has_prepare_request()
            || self.lifecycle_view.has_stop()
            || self.lifecycle_view.has_post_turn_end()
            || self.lifecycle_view.has_attention_required()
            || self.lifecycle_view.has_pre_tool_use()
    }

    async fn sync_session(&self, workspace_root: &str, live: Option<(SessionId, bool)>) {
        if !self.lifecycle_view.has_session_start() && !self.lifecycle_view.has_session_end() {
            return;
        }
        if *self.announced_session.borrow() == live {
            return;
        }
        let previous = self.announced_session.replace(live.clone());
        if let Some((id, _)) = previous
            && live.as_ref().is_none_or(|(next, _)| *next != id)
        {
            let scope = Scope::interactive(workspace_root).in_session(id);
            dispatch_session_end(&LifecycleContext::new(&self.lifecycle_view, &scope)).await;
        }
        if let Some((id, resumable)) = live {
            let scope = Scope::interactive(workspace_root).in_session(id);
            dispatch_session_start(&LifecycleContext::new(&self.lifecycle_view, &scope), resumable).await;
        }
    }
}

impl Runtime {
    async fn load(
        clock: Arc<WasiClock>,
        workspace_root: String,
        requested_model: Option<ModelId>,
        requested_permission_mode: Option<trogonai_harness_contracts::PermissionMode>,
    ) -> Result<Self, String> {
        let model_override = requested_model.clone();
        let initial_model = initial_model(
            requested_model,
            bindings::trogonstack::trogonai::config_store::get(MODEL_CONFIG_ID.to_owned())
                .await
                .ok()
                .flatten(),
        );
        let initial_permission_mode = initial_permission_mode(
            requested_permission_mode,
            bindings::trogonstack::trogonai::config_store::get(MODE_CONFIG_ID.to_owned())
                .await
                .ok()
                .flatten(),
        );
        let host_definitions = bindings::trogonstack::trogonai::host_tools::list_tools()
            .await
            .unwrap_or_default();
        let host_tools = host_definitions
            .iter()
            .filter_map(|tool| ToolName::new(tool.name.clone()).ok())
            .collect();
        let host_store = Rc::new(WitHostSessionStore::default());
        let mut persistence = Persistence::default();
        persistence.install_host_store(host_store.clone());
        let context = ContextRegistry::new(Arc::new(context_adapter::WitContextProvider::new(clock.clone())));
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the broker and the turns that call it run on one guest executor"
        )]
        let mcp = trogonai_harness_guest_backend::terminal_backend::mcp_available()
            .then(|| Arc::new(trogonai_harness_guest_backend::terminal_backend::WitMcpBroker::new()));
        let language = trogonai_harness_guest_backend::terminal_backend::open_language(&workspace_root);
        let scripts = (mcp.is_some() || language.is_some())
            .then(trogonai_harness_guest_backend::terminal_backend::script_sandbox)
            .flatten();
        let lifecycle_view =
            trogonai_harness_guest_backend::host_policies::lifecycle_view(Arc::new(Tracer::new(clock.clone()))).await?;
        let model_call_hook = trogonai_harness_guest_backend::host_policies::model_call_hook().await;
        let contract_slot = match trogonai_harness_guest_backend::host_policies::bound_contract().await? {
            Some((terms, checker)) => {
                let active = trogonai_harness_agent::contract_gate::ActiveContract::activate(terms, checker)
                    .await
                    .map_err(|error| error.to_string())?;
                ContractSlot::holding(Arc::new(active))
            }
            None => ContractSlot::default(),
        };
        Ok(Self {
            self_handle: RefCell::new(std::rc::Weak::new()),
            interaction: Arc::new(interaction::Interaction::new(Arc::new(Tracer::new(clock.clone())))),
            host_definitions,
            clock,
            context,
            next_context_turn: Cell::new(0),
            shutdown_failed: Cell::new(false),
            language,
            journal_granted: bindings::trogonstack::trogonai::terminal_host::journal_granted().await,
            workspace_root,
            host_tools,
            initial_model: initial_model.clone(),
            model_override,
            initial_permission_mode,
            turns: turn::SessionTurns::new(initial_model, initial_permission_mode),
            image_id: Cell::new(trogonai_harness_images::ImageIdCounter::default()),
            command_attachment: RefCell::new(CommandAttachment::default()),
            host_store,
            prompt_history: RefCell::new(PromptHistoryRuntime::new()),
            usage_menu: RefCell::new(usage::Usage::default()),
            rendering: RefCell::new(rendering::Rendering::default()),
            mcp,
            scripts,
            policies: TerminalPolicies {
                lifecycle_view,
                announced_session: RefCell::default(),
                model_call_hook,
                contract_slot,
            },
            session_state: RefCell::new(RuntimeSessionState {
                persistence,
                session: SessionRuntime::new(trogonai_harness_core::app::MAX_PROMPT_HISTORY),
                usage: trogonai_harness_types::ProviderUsage::default(),
            }),
        })
    }

    fn has_host_tool(&self, name: &ToolName) -> bool {
        self.host_tools.iter().any(|candidate| candidate == name)
    }

    pub(crate) fn apply_resume_request(&self, request: ResumeRequest<'_>) -> Result<(), String> {
        self.turns.settle_interrupted(
            self,
            trogonai_harness_types::history::InterruptedTerminalReason::Cancelled,
        )?;
        let mut state = self.session_state.borrow_mut();
        let Some(id) = apply_resume_request_to_state(request, self.host_store.as_ref(), &mut state)? else {
            return Ok(());
        };
        let history = state.session.snapshot_history();
        let retained_turns = state
            .session
            .history_len()
            .saturating_add(state.session.compacted_turn_count());
        let restored_sequence =
            u64::try_from(retained_turns).map_err(|_| "the resumed session exhausted turn identities".to_owned())?;
        self.next_context_turn
            .set(self.next_context_turn.get().max(restored_sequence));
        if let Some(preferences) = state.persistence.session_preferences() {
            self.turns
                .set_model(self.model_override.clone().unwrap_or_else(|| preferences.model.clone()));
        }
        self.image_id.set(trogonai_harness_images::ImageIdCounter::starting_at(
            trogonai_harness_interaction::app_session_runtime::next_image_id_for_resumed_history(&history)
                .map_err(|error| error.to_string())?,
        ));
        drop(state);
        wit_bindgen::rt::async_support::block_on(self.policies.sync_session(&self.workspace_root, Some((id, true))));
        for notice in self.host_store.restore_notices.take() {
            self.write_transcript_block(&format!("image: {} ({})", notice.reason, notice.sha256_hex))?;
        }
        let mut transcript = String::new();
        for turn in &history {
            trogonai_harness_session::history_report::write_history_turn_text(&mut transcript, turn);
        }
        if !transcript.is_empty() {
            self.write_transcript_block(&transcript)?;
        }
        Ok(())
    }

    pub(crate) fn install_fresh_session(&self) -> Result<(), String> {
        self.turns.settle_interrupted(
            self,
            trogonai_harness_types::history::InterruptedTerminalReason::Cancelled,
        )?;
        let state = fresh_host_state(
            self.clock.as_ref(),
            &WasiEntropy,
            &self.workspace_root,
            self.turns.model(),
        )?;
        let mut runtime = self.session_state.borrow_mut();
        runtime.session = SessionRuntime::new(trogonai_harness_core::app::MAX_PROMPT_HISTORY);
        runtime.usage = trogonai_harness_types::ProviderUsage::default();
        runtime.persistence.configure_startup_preferences(
            state.preferences.clone(),
            trogonai_harness_config::ConfigSource::UserGlobal,
            self.turns.model(),
        );
        let id = state.id.clone();
        runtime.persistence.install_fresh_host_session(state);
        drop(runtime);
        self.host_store.images.borrow_mut().clear();
        self.image_id.set(trogonai_harness_images::ImageIdCounter::default());
        wit_bindgen::rt::async_support::block_on(self.policies.sync_session(&self.workspace_root, Some((id, false))));
        Ok(())
    }

    fn append_turn(&self, turn: HistoryTurn) -> Result<(), String> {
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let clock: Arc<dyn Clock> = self.clock.clone();
        let tracer = Arc::new(trogonai_harness_host::trace::Tracer::new(clock.clone()));
        let cancel = CancelToken::new();
        let host = SessionHost {
            clock: &clock,
            timer: &WasiTimer,
            entropy: &WasiEntropy,
            cancel: &cancel,
            tracer: &tracer,
        };
        let mut state = self.session_state.borrow_mut();
        let RuntimeSessionState {
            persistence,
            session,
            usage,
        } = &mut *state;
        wit_bindgen::rt::async_support::block_on(persistence.append_history_turn(
            session,
            turn,
            usage.input_tokens.unwrap_or(0),
            usage.output_tokens.unwrap_or(0),
            None,
            now,
            HistoryAppendMode::Strict,
            &host,
        ))
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    fn append_finished(&self, finished: &FinishedPrompt) -> Result<(), String> {
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let clock: Arc<dyn Clock> = self.clock.clone();
        let tracer = Arc::new(trogonai_harness_host::trace::Tracer::new(clock.clone()));
        let cancel = CancelToken::new();
        let host = SessionHost {
            clock: &clock,
            timer: &WasiTimer,
            entropy: &WasiEntropy,
            cancel: &cancel,
            tracer: &tracer,
        };
        let mut state = self.session_state.borrow_mut();
        let RuntimeSessionState {
            persistence,
            session,
            usage,
        } = &mut *state;
        wit_bindgen::rt::async_support::block_on(persistence.append_finished_prompt(
            session,
            finished,
            usage.input_tokens.unwrap_or(0),
            usage.output_tokens.unwrap_or(0),
            None,
            now,
            HistoryAppendMode::Strict,
            &host,
        ))
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
}

#[derive(Debug, Clone, Copy)]
struct WasiEntropy;

impl Entropy for WasiEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        let random = bindings::wasi::random::random::get_random_bytes(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        bytes.copy_from_slice(&random);
    }
}

fn fresh_host_state(
    clock: &dyn Clock,
    entropy: &dyn Entropy,
    workspace_root: &str,
    model: ModelId,
) -> Result<DurableSessionState, String> {
    let workspace_root =
        WorkspaceRoot::new(workspace_root).ok_or_else(|| format!("invalid workspace root `{workspace_root}`"))?;
    let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
    Ok(DurableSessionState::new(
        trogonai_harness_session::generate_session_id(clock, entropy),
        workspace_root,
        now,
        trogonai_harness_session::DurableSessionPreferences::new(model),
    ))
}

#[derive(Debug, Clone, Copy)]
struct WitPromptHistoryProvider;

#[async_trait]
impl PromptHistoryProvider for WitPromptHistoryProvider {
    async fn recent(
        &self,
        workspace_root: &str,
        limit: usize,
    ) -> Result<Vec<trogonai_harness_session::durable::DurableBytes>, PromptHistoryError> {
        let limit = u32::try_from(limit).unwrap_or(u32::MAX);
        bindings::trogonstack::trogonai::prompt_history::recent(workspace_root.to_owned(), limit)
            .await
            .map(|entries| {
                entries
                    .into_iter()
                    .map(trogonai_harness_session::durable::DurableBytes::from)
                    .collect()
            })
            .map_err(map_prompt_history_error)
    }

    async fn append(
        &self,
        at: UnixMillis,
        workspace_root: &str,
        text: &trogonai_harness_session::durable::DurableBytes,
    ) -> Result<PromptAppendOutcome, PromptHistoryError> {
        bindings::trogonstack::trogonai::prompt_history::append(
            at.as_millis(),
            workspace_root.to_owned(),
            text.as_bytes().to_vec(),
        )
        .await
        .map(map_prompt_append_outcome)
        .map_err(map_prompt_history_error)
    }

    async fn clear_workspace(&self, workspace_root: &str) -> Result<(), PromptHistoryError> {
        bindings::trogonstack::trogonai::prompt_history::clear(workspace_root.to_owned())
            .await
            .map_err(map_prompt_history_error)
    }

    fn display_name(&self) -> Option<&str> {
        Some("host prompt history")
    }
}

fn map_prompt_append_outcome(
    outcome: bindings::trogonstack::trogonai::prompt_history::AppendOutcome,
) -> PromptAppendOutcome {
    match outcome {
        bindings::trogonstack::trogonai::prompt_history::AppendOutcome::Appended => PromptAppendOutcome::Appended,
        bindings::trogonstack::trogonai::prompt_history::AppendOutcome::Duplicate => PromptAppendOutcome::Duplicate,
        bindings::trogonstack::trogonai::prompt_history::AppendOutcome::RecordTooLarge => {
            PromptAppendOutcome::RecordTooLarge
        }
    }
}

fn map_prompt_history_error(
    error: bindings::trogonstack::trogonai::prompt_history::HistoryError,
) -> PromptHistoryError {
    match error {
        bindings::trogonstack::trogonai::prompt_history::HistoryError::Unavailable => PromptHistoryError::Unavailable,
        bindings::trogonstack::trogonai::prompt_history::HistoryError::TooLarge
        | bindings::trogonstack::trogonai::prompt_history::HistoryError::WriteFailed => PromptHistoryError::WriteFailed,
    }
}

fn hosted_startup_state(runtime: &Runtime) -> StartupState {
    let model = runtime.initial_model.as_str().to_owned();
    StartupState {
        saved_models: trogonai_harness_config::ModelPreferences::new(),
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        workspace_root: trogonai_harness_workspace::WorkspaceRoot::new(&runtime.workspace_root)
            .expect("Runtime::load receives an absolute workspace root"),
        workspace_access: WorkspaceAccess::empty(false),
        credential: None,
        credential_onboarding_skipped: true,
        session_titles: true,
        stored_key_status: trogonai_harness_auth::StoredKeyReadStatus::NotFound,
        active_provider: trogonai_harness_types::ProviderId::Gateway,
        configured_providers: trogonai_harness_config::Registry::default(),
        selected_model: model.clone(),
        configured_model: model,
        model_source: trogonai_harness_config::ConfigSource::ProcessOverride,
        permission_mode: runtime.initial_permission_mode,
        review_backend: trogonai_harness_config::ReviewBackend::GatewayChat(
            ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL).expect("the built-in review model is valid"),
        ),
        yolo_acknowledged: false,
        permission_rules: trogonai_harness_permissions::rule::PermissionRuleSet::default(),
        permission_rules_unreadable: false,
        agent_step_limit: trogonai_harness_config::MaxAgentSteps::default(),
        subagent_step_limit: trogonai_harness_config::DEFAULT_SUBAGENT_STEPS,
        turn_tokens: Default::default(),
        running_subagent_limit: Default::default(),
        session_tokens: Default::default(),
        subagent_worktrees: true,
        project_notes: false,
        session_history: false,
        notes_review: false,
        prompt_cache_keepalive: false,
        max_tool_result_bytes: trogonai_harness_tooling::limits::OutputLimit::DEFAULT,
        context_limits: trogonai_harness_config::context_limits::Limits::default(),
        context_enabled: true,
        fast_mode: false,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        slash_menu_categories: true,
        collapse_tool_calls: false,
        auto_upgrade: false,
        update_channel: trogonai_harness_types::Channel::default(),
        startup_scrollback: true,
        prompt_history_enabled: true,
        prompt_history_store_allowed: bindings::trogonstack::trogonai::prompt_history::available(),
        config_diagnostics: Vec::new(),
        effort: trogonai_harness_types::config::ReasoningEffort::default(),
        first_call_tool_choice: trogonai_harness_contracts::provider::ToolChoice::default(),
        statusline_context: false,
        statusline_session: false,
        statusline_workspace: false,
        statusline_plan: false,
        notification_turn_end: false,
        notification_attention_required: false,
        notification_max: false,
        theme: None,
        theme_monitor_enabled: false,
        skill_symlink_authorities: trogonai_harness_skills::SymlinkAuthorities::default(),
        language_servers: None,
        language_server_timings: Default::default(),
    }
}

struct HostedBootstrapProviders {
    startup: Option<StartupState>,
}

#[async_trait(?Send)]
impl CapabilityProviders for HostedBootstrapProviders {
    type McpRuntime = ();
    type Error = String;

    async fn bootstrap_interactive_app(&mut self, _config: BootstrapConfig<'_>) -> Result<StartupState, Self::Error> {
        self.startup
            .take()
            .ok_or_else(|| "hosted startup state was already consumed".to_owned())
    }

    async fn load_mcp_runtime(&mut self) -> Result<Self::McpRuntime, Self::Error> {
        Ok(())
    }

    fn load_skills(&mut self, _workspace_root: &std::path::Path) -> BackgroundTask<LoadedSkills> {
        BackgroundTask::ready(LoadedSkills::default())
    }

    fn welcome_message(&mut self, _version: &str) -> String {
        String::new()
    }
}

struct HostedBootstrapApplication<'app, 'host> {
    app: &'app mut HostedApp<'host>,
    runtime: &'app Runtime,
    launch: &'app AppliedInteractiveLaunch,
}

#[async_trait(?Send)]
impl BootstrapApplication<()> for HostedBootstrapApplication<'_, '_> {
    type Error = String;

    fn install_startup_state(&mut self, state: StartupState) -> Result<(), Self::Error> {
        if state.workspace_root.as_path().to_string_lossy() != self.runtime.workspace_root {
            return Err("hosted startup workspace changed during bootstrap".to_owned());
        }
        self.app.set_notification_preferences(
            state.notification_turn_end,
            state.notification_attention_required,
            state.notification_max,
        );
        Ok(())
    }

    fn requested_resume(&self) -> bool {
        self.launch.requested_resume.is_some()
    }

    fn auth_needs_onboarding(&self) -> bool {
        false
    }

    fn stored_key_unavailable(&self) -> bool {
        false
    }

    fn open_auth_onboarding(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn start_theme_monitor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn initialize_prompt_history(
        &mut self,
        enabled: bool,
        store_allowed: bool,
    ) -> Result<PromptHistoryStartup, Self::Error> {
        if !store_allowed || !bindings::trogonstack::trogonai::prompt_history::available() {
            self.runtime.prompt_history.borrow_mut().disable();
            return Ok(PromptHistoryStartup::Unavailable);
        }
        let outcome = self
            .runtime
            .prompt_history
            .borrow_mut()
            .initialize_with_provider(enabled, Arc::new(WitPromptHistoryProvider));
        Ok(match outcome {
            PromptHistoryInitializeOutcome::Available => PromptHistoryStartup::Available,
            PromptHistoryInitializeOutcome::Unavailable => PromptHistoryStartup::Unavailable,
        })
    }

    fn initialize_persistence(&mut self, _required: bool) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn stage_requested_resume_view(&mut self) -> ResumeViewStage {
        ResumeViewStage::None
    }

    fn install_mcp_runtime(&mut self, _runtime: ()) {}

    fn install_skills(&mut self, _loaded: LoadedSkills) {}

    fn write_startup_transcript(&mut self, _text: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn claim_context_notice(&mut self, text: &str) -> Result<(), Self::Error> {
        self.app
            .write_domain_notice(
                SemanticNotice::new("context", trogonai_harness_types::NoticeTone::Warning, text),
                true,
            )
            .map_err(|error| error.to_string())
    }

    fn write_startup_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.app
            .write_domain_notice(notice, true)
            .map_err(|error| error.to_string())
    }

    fn append_full_detail_record(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.app
            .append_domain_notice(notice)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn session_assembly_provider_label(&self) -> String {
        "gateway".to_owned()
    }

    fn session_assembly_model(&self) -> String {
        self.runtime.initial_model.to_string()
    }

    fn session_assembly_effort_label(&self) -> String {
        "auto".to_owned()
    }

    fn load_prompt_history(&mut self) -> Result<(), Self::Error> {
        let mut history = self.runtime.prompt_history.borrow_mut();
        wit_bindgen::rt::async_support::block_on(load_and_install_prompt_history(
            &mut history,
            &self.runtime.workspace_root,
            self.app.prompt_history_mut(),
        ))
        .map_err(|error| error.to_string())
    }

    fn disable_prompt_history_writes(&mut self) {
        self.runtime.prompt_history.borrow_mut().disable_writes();
    }

    async fn begin_fresh_persisted_session(&mut self) -> Result<(), Self::Error> {
        if self
            .runtime
            .session_state
            .borrow()
            .persistence
            .active_session_id()
            .is_none()
        {
            self.runtime.install_fresh_session()?;
        }
        Ok(())
    }

    fn enable_session_stores(&mut self) {}

    fn sync_terminal_title(&mut self) {}

    fn publish_staged_resume_view(&mut self, _entry_id: u32) -> Result<(), Self::Error> {
        Ok(())
    }

    fn request_first_frame(&mut self) {}
}

impl Runtime {
    async fn finish_host_tool_result(
        &self,
        request: ToolExecutionRequest<'_>,
        result: bindings::trogonstack::trogonai::host_tools::ToolResult,
    ) -> Result<ToolExecutionResult, ToolRunError> {
        bind_result_to_call(&request.call.id, &result.call_id)
            .map_err(|error| ToolRunError::Failed(error.to_string()))?;
        let (mut text, images, output_fragments) =
            rich_content(result.content).map_err(|error| ToolRunError::Failed(error.to_owned()))?;
        if let Some(spill) = result.spill {
            let spilled = read_spilled_result(&spill.id, request.max_tool_result_bytes).await;
            if !spilled.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&spilled);
            }
        }
        let usage = result.usage.map(tool_usage);
        let observations = ToolResultObservations {
            touched_paths: result.touched_paths.into_iter().map(PathBuf::from).collect(),
            coverage: result.coverage.map(read_coverage),
            read: result.read.map(tool_read_evidence).transpose()?,
            usage,
            selected_dynamic_tool: None,
        };
        let mut execution = bounded_execution(&request, result.is_error, text, images, output_fragments, observations);
        execution.inner_usage = usage;
        Ok(execution)
    }
}

/// What the model reads back from a committed file change.
///
/// A retained change is committed through the shared contract, which hands
/// back a [`ToolOutcome`] rather than the host's raw result; it is bounded
/// and observed the same way a host tool's result is.
fn finish_tool_outcome(
    request: &ToolExecutionRequest<'_>,
    outcome: trogonai_harness_contracts::ToolOutcome,
) -> ToolExecutionResult {
    bounded_execution(
        request,
        outcome.is_error,
        outcome.content,
        outcome.images,
        outcome.output_fragments,
        ToolResultObservations {
            touched_paths: outcome.touched_paths,
            ..ToolResultObservations::default()
        },
    )
}

/// A tool's result bounded to the call's budget, with what it observed kept
/// beside it: one rule for host tool results and committed file changes alike.
fn bounded_execution(
    request: &ToolExecutionRequest<'_>,
    is_error: bool,
    mut text: String,
    images: Vec<ToolImage>,
    output_fragments: Vec<ToolOutputFragment>,
    observations: ToolResultObservations,
) -> ToolExecutionResult {
    if is_error && text.trim().is_empty() {
        text = format!("Tool {} failed without a message.", request.call.name);
    }
    let (text, output_fragments) = retain_output_fragments(text, output_fragments, request.max_tool_result_bytes);
    let stored_text_bytes = text.len();
    let mut execution = if is_error {
        ToolExecutionResult::failure(text)
    } else {
        ToolExecutionResult::success(text)
    };
    execution.images = images;
    execution.output_fragments = output_fragments;
    if observations != ToolResultObservations::default() {
        execution.tool_result_memory =
            Some(ToolResultMemory::inline(stored_text_bytes, stored_text_bytes, false).observing(observations));
    }
    execution
}

#[async_trait(?Send)]
impl AppRuntimeComposition for Runtime {
    // `restore_host_config` keeps its default: the persisted model is applied
    // in `Runtime::load`, before the application exists, because a fresh
    // session must be created with it.

    fn initialize_frame_rendering(&self, rows: u16, cols: u16, version: &str) -> Result<bool, String> {
        self.rendering.borrow_mut().initialize(rows, cols, version)?;
        Ok(true)
    }

    fn route_approval_byte(&self, byte: u8) -> Result<bool, String> {
        let consumed = self.interaction.approval_byte(byte);
        if consumed && byte == 3 {
            self.turns.cancel();
        }
        self.redraw_interaction();
        Ok(consumed)
    }
    fn route_approval_action(&self, action: trogonai_harness_input::Action) -> Result<bool, String> {
        let consumed = self.interaction.approval_input(action);
        self.redraw_interaction();
        Ok(consumed)
    }
    fn question_prompt_active(&self) -> bool {
        self.interaction.state().question.is_active()
    }

    fn approval_prompt_active(&self) -> bool {
        self.interaction.state().approval.is_active()
    }

    // The terminal host is a VT terminal with an alternate buffer, so the full
    // transcript gets a screen of its own here as it does natively.
    fn full_transcript_screen_available(&self) -> bool {
        true
    }

    fn full_transcript_screen_active(&self) -> bool {
        self.rendering.borrow().full_transcript.is_open()
    }

    fn transcript_depth(&self) -> trogonai_harness_output::Depth {
        self.rendering.borrow().transcript.transcript_presentation_depth()
    }

    fn open_full_transcript(&self) -> Result<(), String> {
        self.rendering.borrow_mut().open_full_transcript(&WasiTerminalOutput)
    }

    fn close_full_transcript(&self) -> Result<(), String> {
        self.rendering.borrow_mut().close_full_transcript(&WasiTerminalOutput)
    }

    fn set_full_transcript_depth(&self, depth: trogonai_harness_output::Depth) -> Result<(), String> {
        self.rendering.borrow_mut().set_full_transcript_depth(depth);
        Ok(())
    }

    fn scroll_full_transcript(
        &self,
        direction: trogonai_harness_input::MouseWheel,
        step: trogonai_harness_core::input_full_transcript_runtime::ScrollStep,
    ) {
        self.rendering.borrow_mut().scroll_full_transcript(direction, step);
    }

    fn request_full_transcript_frame(&self) {
        self.rendering.borrow_mut().full_transcript.invalidate();
    }

    fn request_footer_frame(&self) {
        self.rendering.borrow_mut().request_footer();
    }
    fn question_freeform_selected(&self) -> bool {
        self.interaction.state().question.is_freeform_selected()
    }
    fn route_question_byte(
        &self,
        byte: u8,
        question: Option<trogonai_harness_agent::question_prompt::Action>,
    ) -> Result<bool, String> {
        let consumed = self.interaction.question_action(question);
        if consumed && byte == 3 {
            self.turns.cancel();
        }
        self.redraw_interaction();
        Ok(consumed)
    }
    fn route_question_action(
        &self,
        action: trogonai_harness_input::Action,
        question: Option<trogonai_harness_agent::question_prompt::Action>,
    ) -> Result<bool, String> {
        let consumed = self.interaction.question_input(action, question);
        self.redraw_interaction();
        Ok(consumed)
    }

    fn supports_composer_editing(&self) -> bool {
        true
    }

    fn update_frame_composer_state(
        &self,
        text: &str,
        cursor: usize,
        selection: Option<trogonai_harness_types::Span>,
    ) -> Result<bool, String> {
        self.rendering.borrow_mut().update_composer(text, cursor, selection)?;
        Ok(true)
    }

    fn update_frame_composer(&self, text: &str) -> Result<bool, String> {
        self.update_frame_composer_state(text, text.len(), None)
    }

    fn flush_requested_frame(
        &self,
        ctrl_c_pending: bool,
        esc_clear_armed: bool,
        esc_interrupt_armed: bool,
    ) -> Result<(), String> {
        self.flush_requested_frame_with_outcome(ctrl_c_pending, esc_clear_armed, esc_interrupt_armed)
            .map(|_| ())
    }

    fn flush_requested_frame_with_outcome(
        &self,
        ctrl_c_pending: bool,
        esc_clear_armed: bool,
        esc_interrupt_armed: bool,
    ) -> Result<trogonai_harness_core::app_render_runtime::FrameFlush, String> {
        let size =
            wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::terminal_host::size()).ok();
        let usage_menu = self.usage_menu.borrow().menu.clone();
        let model = self.turns.model();
        let interaction = self.interaction.state();
        let question = interaction.question.projection();
        let question_options = question
            .as_ref()
            .and_then(|projection| projection.current)
            .map(|entry| {
                entry
                    .choices
                    .iter()
                    .map(|choice| trogonai_harness_render::question_ui::QuestionPanelOption {
                        label: choice.label(),
                        description: choice.description(),
                        is_freeform: choice.is_freeform(),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let question_projection =
            question.map(
                |projection| trogonai_harness_render::footer_render_input::QuestionProjection {
                    current_index: projection.index,
                    entry_count: projection.count,
                    current_entry: projection.current.map(|entry| {
                        trogonai_harness_render::question_ui::QuestionPanelEntry {
                            question: entry.question,
                            options: &question_options,
                            choice_index: entry.choice_index,
                            freeform_buffer: entry.draft,
                            freeform_cursor: entry.cursor,
                        }
                    }),
                },
            );
        let context = trogonai_harness_render::footer_render_input::RenderContext {
            question: question_projection,
            slash_registry: trogonai_harness_commands::SLASH_REGISTRY,
            model: model.as_str(),
            permission_mode: self.turns.permission(),
            has_api_key: true,
            usage_menu: trogonai_harness_render::footer_render_input::usage_menu_projection(&usage_menu),
            ctrl_c_pending,
            esc_clear_armed,
            esc_interrupt_armed,
            ..Default::default()
        };
        self.rendering.borrow_mut().flush(
            size.map(|size| (size.rows, size.columns)),
            &context,
            interaction.approval.projection(),
        )
    }

    fn write_transcript(&self, text: &[u8], record: bool) -> Result<(), String> {
        self.rendering.borrow_mut().transcript.write_transcript(text, record);
        Ok(())
    }

    fn write_transcript_classified(
        &self,
        text: &[u8],
        record: bool,
        class: trogonai_harness_render::transcript_blocks::RawEntryClass,
    ) -> Result<(), String> {
        self.rendering
            .borrow_mut()
            .transcript
            .write_transcript_classified(text, record, class);
        Ok(())
    }

    fn append_replaceable_transcript_line(&self, text: &[u8]) -> Result<u32, String> {
        Ok(self
            .rendering
            .borrow_mut()
            .transcript
            .append_replaceable_transcript_line(text))
    }

    fn replace_trailing_transcript_line(&self, text: &[u8]) -> Result<bool, String> {
        Ok(self
            .rendering
            .borrow_mut()
            .transcript
            .replace_trailing_transcript_line(text))
    }

    fn write_domain_notice(&self, notice: SemanticNotice, record: bool) -> Result<(), String> {
        self.rendering.borrow_mut().transcript.write_notice(notice, record);
        Ok(())
    }

    fn shutdown(
        &self,
        _capture_resume_handoff: bool,
    ) -> Option<trogonai_harness_interaction::app_session_runtime::ResumeHandoff> {
        self.rendering.borrow_mut().deactivate();
        self.close_host_usage();
        if self
            .turns
            .settle_interrupted(
                self,
                trogonai_harness_types::history::InterruptedTerminalReason::Cancelled,
            )
            .is_err()
        {
            self.shutdown_failed.set(true);
        }
        self.interaction.clear();
        None
    }

    fn initial_permission_mode(&self) -> trogonai_harness_contracts::PermissionMode {
        self.initial_permission_mode
    }

    fn persist_accepted_model(&self, model: &ModelId) -> Result<(), String> {
        persist_config(MODEL_CONFIG_ID, &stored_model_bytes(model))?;
        let patch = trogonai_harness_interaction::app_session_runtime::SessionPreferencePatch {
            model: Some(
                trogonai_harness_config::SettingsModel::new(model.as_str()).map_err(|error| error.to_string())?,
            ),
            ..Default::default()
        };
        self.session_state
            .borrow_mut()
            .persistence
            .apply_runtime_preferences(&patch)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn persist_accepted_permission_mode(&self, mode: trogonai_harness_contracts::PermissionMode) -> Result<(), String> {
        let id = match mode {
            trogonai_harness_contracts::PermissionMode::Ask => b"ask".as_slice(),
            trogonai_harness_contracts::PermissionMode::Auto => b"auto".as_slice(),
            trogonai_harness_contracts::PermissionMode::Yolo => b"full-access".as_slice(),
        };
        persist_config(MODE_CONFIG_ID, id)
    }

    fn apply_launch(&self, launch: &AppliedInteractiveLaunch) -> Result<(), String> {
        let request = match launch.requested_resume.as_ref() {
            Some(LaunchResumeTarget::Last) => Some(ResumeRequest::Last),
            Some(LaunchResumeTarget::Pick) => Some(ResumeRequest::Pick),
            Some(LaunchResumeTarget::Id(id)) => Some(ResumeRequest::Id(id)),
            None => None,
        };
        if let Some(request) = request {
            self.apply_resume_request(request)?;
        }
        if self.session_state.borrow().persistence.active_session_id().is_none() {
            self.install_fresh_session()?;
        }
        Ok(())
    }

    fn validate_tool_call(&self, call: &trogonai_harness_types::ToolCall) -> Result<ToolCallValidationResult, String> {
        Ok(if self.has_host_tool(&call.name) {
            ToolCallValidationResult::Valid
        } else {
            ToolCallValidationResult::NotRegistered
        })
    }

    fn check_tool_availability(&self, call: &trogonai_harness_types::ToolCall) -> Result<Option<String>, String> {
        Ok((!self.has_host_tool(&call.name)).then(|| format!("host tool `{}` is unavailable", call.name.as_str())))
    }

    async fn execute_tool_call(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        if !self.has_host_tool(&request.call.name) {
            return Ok(ToolExecutionResult::unavailable_host());
        }
        let session_id = self
            .session_state
            .borrow()
            .persistence
            .active_session_id()
            .ok_or_else(|| ToolRunError::Failed("host tool call has no active session".to_owned()))?
            .as_str()
            .to_owned();
        let turn_id = request
            .lifecycle_id
            .as_ref()
            .ok_or_else(|| ToolRunError::Failed("host tool call has no lifecycle identity".to_owned()))?
            .turn
            .get();
        let host_request = WitToolCall {
            session_id,
            turn_id,
            id: request.call.id.as_str().to_owned(),
            name: request.call.name.as_str().to_owned(),
            input_json: request.call.arguments_json.clone(),
            workspace_ids: vec!["workspace-0".to_owned()],
            input_byte_length: u64::try_from(request.call.arguments_json.len()).unwrap_or(u64::MAX),
            max_result_bytes: u64::try_from(request.max_tool_result_bytes).unwrap_or(u64::MAX),
            deadline_after_nanos: None,
            cancelled: false,
            replay_policy: wit_tool::HostReplayPolicy::Never,
            metadata: Vec::new(),
        };
        let result = if host_request.name == "workspace_execute" {
            let lifecycle = request
                .lifecycle_id
                .as_ref()
                .ok_or_else(|| ToolRunError::Failed("missing command identity".to_owned()))?;
            workspace_command::run(self, lifecycle, host_request).await
        } else {
            bindings::trogonstack::trogonai::host_tools::call(host_request).await
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => return host_tool_refusal(&request.call.name, error),
        };
        self.finish_host_tool_result(request, result).await
    }

    fn admit_submitted_text_prompt(
        &self,
        prompt: &str,
        images: &[trogonai_harness_types::chat::ImageAttachment],
    ) -> Result<bool, String> {
        if prompt.trim().is_empty() && images.is_empty() {
            return Ok(false);
        }
        let images = match wit_bindgen::rt::async_support::block_on(images::SubmittedImages::load(images)) {
            Ok(images) => images,
            Err(error) => {
                self.write_transcript_block(&format!("image: {error}"))?;
                return Ok(false);
            }
        };
        self.turns.admit(prompt, images);
        Ok(true)
    }

    fn take_command_attachment(&self) -> CommandAttachment {
        self.command_attachment.take()
    }

    fn record_accepted_prompt(&self, prompt: &str) {
        let timestamp = self
            .clock
            .now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX));
        let cancel = CancelToken::new();
        let tracer = Tracer::new(self.clock.clone());
        let text = trogonai_harness_session::durable::DurableBytes::from(prompt);
        let _ = wit_bindgen::rt::async_support::block_on(self.prompt_history.borrow_mut().record_accepted(
            UnixMillis::new(timestamp),
            &self.workspace_root,
            &text,
            PromptHistoryContext {
                clock: self.clock.as_ref(),
                timer: &WasiTimer,
                cancel: &cancel,
                tracer: &tracer,
            },
        ));
    }

    fn append_history_turn(&self, turn: HistoryTurn) -> Result<(), String> {
        self.append_turn(turn)
    }

    fn append_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), String> {
        self.append_finished(&finished)
    }

    async fn capture_image_attachment(
        &self,
        attachment: &mut trogonai_harness_types::chat::ImageAttachment,
    ) -> Result<(), String> {
        images::capture(&self.workspace_root, attachment).await
    }

    fn monotonic_elapsed(&self) -> Duration {
        self.clock.elapsed()
    }

    fn cancel_active_turn(&self) {
        self.close_host_usage();
        self.turns.cancel();
    }

    fn has_active_turn(&self) -> bool {
        self.turns.busy()
    }

    fn provider_catalog(&self, provider: trogonai_harness_types::ProviderId) -> Option<String> {
        self.turns.provider_label(provider)
    }

    fn model_completions(&self, query: &str, limit: usize) -> Vec<ModelId> {
        self.turns.completions(query, limit)
    }

    fn catalog_model_completion(&self, model: &str) -> Option<ModelId> {
        self.turns.catalog_model(model)
    }

    async fn cooperative_transport_pulse(&self) -> Result<(), String> {
        // A guest-only yield can resume in the same host poll when terminal
        // imports are ready, starving the host input and cancellation tasks.
        WasiTimer.sleep(Duration::from_millis(1)).await;
        Ok(())
    }

    async fn process_next_cooperative_prompt(&self) -> Result<(), String> {
        self.advance_host_usage();
        let result = self.turns.advance(self).await;
        self.redraw_interaction();
        wit_bindgen::rt::async_support::yield_async().await;
        result
    }

    /// Slash commands are answered here and written above the prompt. A
    /// command this session cannot carry out is written as a refusal, not
    /// reported as success.
    async fn handle_command(&self, command: &str) -> Result<(), String> {
        commands::reply(self, command)
    }

    fn open_usage_menu(&self) {
        self.open_host_usage();
    }
    fn close_usage_menu(&self) {
        self.close_host_usage();
    }
    fn usage_menu_active(&self) -> bool {
        self.usage_menu.borrow().menu.active
    }
    fn cycle_usage_menu_period(&self, step: trogonai_harness_types::MenuStep) {
        self.cycle_host_usage(step);
    }
    fn move_usage_menu(&self, step: trogonai_harness_types::MenuStep) {
        self.usage_menu.borrow_mut().menu.move_model(
            if step == trogonai_harness_types::MenuStep::Next {
                1
            } else {
                -1
            },
            8,
        );
        self.invalidate_usage();
    }
    fn open_usage_menu_detail(&self) {
        self.usage_menu.borrow_mut().menu.open_detail();
        self.invalidate_usage();
    }
    fn back_usage_menu(&self) {
        let detail = self.usage_menu.borrow_mut().menu.close_detail();
        if !detail {
            self.close_host_usage();
        }
        self.invalidate_usage();
    }
    fn refresh_usage_menu(&self) {
        self.refresh_host_usage();
    }

    fn list_mcp_servers_and_tools(&self) -> Result<String, String> {
        wit_bindgen::rt::async_support::block_on(mcp::HostCatalog::load())
            .and_then(|catalog| catalog.list_servers_and_tools())
            .map_err(|error| error.to_string())
    }

    fn summarize_mcp_servers(&self) -> Result<String, String> {
        wit_bindgen::rt::async_support::block_on(mcp::HostCatalog::load())
            .and_then(|catalog| catalog.summarize_servers())
            .map_err(|error| error.to_string())
            .map(|summary| summary.unwrap_or_default())
    }
}

pub(crate) enum ResumeRequest<'a> {
    Last,
    Pick,
    Id(&'a str),
}

fn read_coverage(coverage: wit_tool::ReadCoverage) -> ReadCoverage {
    match coverage {
        wit_tool::ReadCoverage::Partial => ReadCoverage::Partial,
        wit_tool::ReadCoverage::FileHashed => ReadCoverage::FileHashed,
        wit_tool::ReadCoverage::FileShown => ReadCoverage::FileShown,
    }
}

fn tool_read_evidence(read: wit_tool::FileRead) -> Result<ToolReadEvidence, ToolRunError> {
    let content_hash: [u8; 32] = read
        .content_hash
        .sha256
        .try_into()
        .map_err(|_| ToolRunError::Failed("host tool returned an invalid content hash".to_owned()))?;
    let modified = read
        .modified_unix_millis
        .map(|millis| {
            i64::try_from(millis)
                .map(UnixMillis::new)
                .map_err(|_| ToolRunError::Failed("host tool returned an invalid timestamp".to_owned()))
        })
        .transpose()?;
    Ok(ToolReadEvidence {
        path: PathBuf::from(read.path),
        modified,
        content_hash: ContentHash::from_bytes(content_hash),
    })
}

fn tool_usage(usage: wit_tool::ToolUsage) -> ToolUsage {
    ToolUsage {
        input_tokens: usage.input_tokens.unwrap_or_default(),
        output_tokens: usage.output_tokens.unwrap_or_default(),
        web_search_requests: usage.web_search_requests,
    }
}

fn apply_resume_request_to_state(
    request: ResumeRequest<'_>,
    store: &dyn HostSessionStore,
    runtime: &mut RuntimeSessionState,
) -> Result<Option<SessionId>, String> {
    let target = match request {
        ResumeRequest::Last => runtime
            .persistence
            .list_host_sessions()
            .map_err(|error| error.to_string())?
            .into_iter()
            .max_by_key(|entry| entry.updated_at)
            .map(|entry| entry.id),
        ResumeRequest::Pick => {
            runtime
                .persistence
                .list_host_sessions()
                .map_err(|error| error.to_string())?;
            return Ok(None);
        }
        ResumeRequest::Id(id) => Some(SessionId::new(id).map_err(|error| error.to_string())?),
    };
    let Some(id) = target else {
        return Ok(None);
    };
    let loaded = store
        .load(&id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("session `{id}` was not found"))?;
    runtime
        .persistence
        .hydrate_resumed_session(&mut runtime.session, &loaded.state)
        .map_err(|error| error.to_string())?;
    runtime.usage = trogonai_harness_types::ProviderUsage {
        input_tokens: Some(loaded.state.total_input_tokens),
        output_tokens: Some(loaded.state.total_output_tokens),
        ..trogonai_harness_types::ProviderUsage::default()
    };
    runtime.persistence.install_loaded_host_session(loaded);
    Ok(Some(id))
}

/// What the turn sees when the host refused a tool call outright.
///
/// A cancellation is a run error, as the runtime expects. Every other refusal
/// is a failure result that keeps its category: a denial is marked denied so
/// permission accounting sees it, and the message names the tool and the
/// reason instead of a generic failure.
fn host_tool_refusal(name: &ToolName, error: HostToolError) -> Result<ToolExecutionResult, ToolRunError> {
    let name = name.as_str();
    Ok(match error {
        HostToolError::Cancelled => return Err(ToolRunError::Cancelled),
        HostToolError::Denied => ToolExecutionResult::denied(format!("The host denied `{name}`.")),
        HostToolError::Unavailable => ToolExecutionResult::failure(format!("Host tool `{name}` is unavailable.")),
        HostToolError::InvalidRequest => ToolExecutionResult {
            failure_kind: ToolFailureKind::Preflight,
            ..ToolExecutionResult::failure(format!("The host rejected the `{name}` request as invalid."))
        },
        HostToolError::Deadline => ToolExecutionResult {
            failure_kind: ToolFailureKind::Apply,
            ..ToolExecutionResult::failure(format!("Host tool `{name}` exceeded its deadline."))
        },
        HostToolError::Failed => ToolExecutionResult {
            failure_kind: ToolFailureKind::Apply,
            ..ToolExecutionResult::failure(format!("Host tool `{name}` failed."))
        },
    })
}

fn rich_content(content: Vec<RichContent>) -> Result<(String, Vec<ToolImage>, Vec<ToolOutputFragment>), &'static str> {
    let mut text = Vec::with_capacity(content.len());
    let mut images = Vec::new();
    let mut output_fragments = Vec::new();
    for item in content {
        match item {
            RichContent::Text(value) => text.push(value),
            RichContent::Json(value) => {
                let structured =
                    ToolStructuredContent::parse(&value).map_err(|_| "host tool returned invalid structured JSON")?;
                text.push(value);
                output_fragments.push(ToolOutputFragment::Json(structured));
            }
            RichContent::Image(image) => {
                text.push(image.alt.unwrap_or_else(|| "[image]".to_owned()));
                images.push(ToolImage {
                    data: trogonai_harness_text::base64::encode(&image.data),
                    mime_type: image.media_type,
                });
            }
            RichContent::LinkedResource(resource) => {
                let linked = ToolLinkedResource::new(resource.uri.clone(), resource.media_type, resource.text)
                    .map_err(|_| "host tool returned an invalid linked resource")?;
                text.push(resource.uri);
                output_fragments.push(ToolOutputFragment::LinkedResource(linked));
            }
        }
    }
    Ok((text.join("\n"), images, output_fragments))
}

fn retain_output_fragments(
    mut text: String,
    fragments: Vec<ToolOutputFragment>,
    max_bytes: usize,
) -> (String, Vec<ToolOutputFragment>) {
    const OMITTED: &str = "\n[structured content omitted: result budget]";

    if fragments.is_empty() {
        return (text, fragments);
    }
    let fragment_bytes = serde_json::to_vec(&fragments).map_or(usize::MAX, |encoded| encoded.len());
    if text
        .len()
        .checked_add(fragment_bytes)
        .is_some_and(|total| total <= max_bytes)
    {
        return (text, fragments);
    }
    let notice_end = trogonai_harness_text::backward_boundary(OMITTED, max_bytes.min(OMITTED.len()));
    let notice = &OMITTED[..notice_end];
    let text_end = trogonai_harness_text::backward_boundary(&text, max_bytes.saturating_sub(notice.len()));
    text.truncate(text_end);
    text.push_str(notice);
    (text, Vec::new())
}

async fn read_spilled_result(id: &str, limit: usize) -> String {
    let mut bytes = Vec::new();
    while bytes.len() < limit {
        let remaining = limit - bytes.len();
        let chunk_size = u32::try_from(remaining.min(64 * 1024)).unwrap_or(u32::MAX);
        let Ok(chunk) =
            bindings::trogonstack::trogonai::result_store::read(id.to_owned(), bytes.len() as u64, chunk_size).await
        else {
            break;
        };
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn persist_config(id: &str, value: &[u8]) -> Result<(), String> {
    wit_bindgen::rt::async_support::block_on(bindings::trogonstack::trogonai::config_store::set(
        id.to_owned(),
        value.to_vec(),
    ))
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod policy_tests {
    use super::*;
    use futures_util::FutureExt;
    use trogonai_harness_agent::contract_gate::ActiveContract;
    use trogonai_harness_agent::model_call_hook::{CallMessages, ModelCallIndex};
    use trogonai_harness_contracts::{
        HandlerError, Hook, Invocation, SessionEndHandler, SessionEndInput, SessionStartHandler, SessionStartInput,
        TurnStartHandler, TurnStartInput,
    };
    use trogonai_harness_host::ScriptedContractChecker;
    use trogonai_harness_types::Message;
    use trogonai_harness_types::contract::TaskContract;

    struct Veto;

    #[async_trait(?Send)]
    impl ModelCallHook for Veto {
        async fn before_call(&self, _: ModelCallIndex, _: &[Message]) -> CallMessages {
            CallMessages::Abort
        }
    }

    #[test]
    fn a_tool_free_turn_cannot_stream_past_a_model_veto_or_an_active_contract() {
        let policies = TerminalPolicies::default();
        assert!(!policies.requires_agent());
        let veto = TerminalPolicies {
            model_call_hook: Some(Arc::new(Veto)),
            ..Default::default()
        };
        assert!(veto.requires_agent());

        let terms = TaskContract::from_json(
            r#"{"id":"proof","goal":"check","max_attempts":1,"checks":[{"id":"unit","run":["check"]}],"protect":["proof.txt"]}"#,
        )
        .expect("test contract");
        let active = ActiveContract::activate(terms, Arc::new(ScriptedContractChecker::new()))
            .now_or_never()
            .expect("scripted baseline")
            .expect("contract activates");
        policies.contract_slot.hold(Arc::new(active));
        assert!(policies.requires_agent());
    }

    struct Observer {
        name: HandlerName,
        events: Mutex<Vec<(Invocation, Option<bool>)>>,
    }

    impl Hook for Observer {
        fn name(&self) -> &HandlerName {
            &self.name
        }
    }

    #[async_trait]
    impl SessionStartHandler for Observer {
        async fn run(&self, input: SessionStartInput) -> Result<(), HandlerError> {
            self.events
                .lock()
                .expect("events")
                .push((input.invocation, Some(input.resumable)));
            Ok(())
        }
    }

    #[async_trait]
    impl SessionEndHandler for Observer {
        async fn run(&self, input: SessionEndInput) -> Result<(), HandlerError> {
            self.events.lock().expect("events").push((input.invocation, None));
            Ok(())
        }
    }

    #[async_trait]
    impl TurnStartHandler for Observer {
        async fn run(&self, _: TurnStartInput) -> Result<(), HandlerError> {
            Ok(())
        }
    }

    #[test]
    fn a_tool_free_turn_announces_only_session_changes_and_the_first_successful_save() {
        let observer = Arc::new(Observer {
            name: HandlerName::new("test").expect("name"),
            events: Mutex::default(),
        });
        let mut hooks = HookRuntime::new(Arc::new(Tracer::disabled()));
        hooks.register_session_start(observer.clone()).expect("session start");
        hooks.register_session_end(observer.clone()).expect("session end");
        hooks.register_turn_start(observer.clone()).expect("turn start");
        let policies = TerminalPolicies {
            lifecycle_view: hooks.freeze(),
            ..Default::default()
        };
        assert!(policies.requires_agent());
        let first = SessionId::new("first").expect("id");
        let resumed = SessionId::new("resumed").expect("id");
        for live in [
            Some((first.clone(), false)),
            Some((first.clone(), true)),
            Some((first.clone(), true)),
            Some((resumed.clone(), true)),
            None,
            None,
        ] {
            policies
                .sync_session("/workspace", live)
                .now_or_never()
                .expect("synchronous observer");
        }
        let first = Invocation::new(Scope::interactive("/workspace").in_session(first));
        let resumed = Invocation::new(Scope::interactive("/workspace").in_session(resumed));
        assert_eq!(
            *observer.events.lock().expect("events"),
            [
                (first.clone(), Some(false)),
                (first.clone(), Some(true)),
                (first, None),
                (resumed.clone(), Some(true)),
                (resumed, None)
            ]
        );
    }
}
