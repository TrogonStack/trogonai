//! The headless `trogonai-agent ask` runner: configuration, the composed ask context and
//! the entry point that drives one prompt from parsed options to an exit
//! code.
//!
//! [`AskContext`]'s fields are `pub(crate)` so `ask/bridge.rs` (session store
//! wiring, tool context, image capture) and `ask/agent_deps.rs` (the agent
//! runtime seams `runPromptInternal` calls into) can add their own `impl
//! AskContext` blocks in their own files.
#![expect(
    dead_code,
    reason = "runWithDeps, runPromptInternal and the default RunDeps wiring are not \
              landed yet; this stays true while any item here has no caller"
)]

mod constants;

pub(crate) mod headless_interrupt;
mod notification;
mod offered_tools;
mod options;
mod run_deadline;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use crate::http_capture::ObservedHttpTransport as NativeHttpTransport;
use trogonai_harness_agent::assistant_stream::{
    SemanticPresentationSink, history_text_for_completed_stream, normalize_assistant_text_for_display,
};
use trogonai_harness_agent::context_contract::{
    GatheredContextSnapshot, InitialContextInput, Registry as ContextRegistry,
};
use trogonai_harness_agent::lifecycle::LifecycleContext;
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt, QueuedRecovery};
use trogonai_harness_agent::runtime_config::{GatewayTarget, RootAuthority, RuntimeConfig, StepBudget, SystemPreamble};
use trogonai_harness_agent::startup_skills::{LoadedSkills, load_skills};
use trogonai_harness_agent::startup_state::{RunRoute, StartupState, StartupStateError};
use trogonai_harness_agent::worker_runtime::WorkerRuntime;
use trogonai_harness_auth::credentials::{CatalogAccess, CatalogPublicOnly};
use trogonai_harness_auth::failure::FailureSnapshot;
use trogonai_harness_background::notification::Cue;
use trogonai_harness_background::sound::Player as NotificationPlayer;
use trogonai_harness_config::context_limits;
use trogonai_harness_config::layers::ConfigSource;
use trogonai_harness_config::paths::ConfigPaths;
use trogonai_harness_config::prompt::PromptPolicy;
use trogonai_harness_config::provider_env_override;
use trogonai_harness_config::settings_store::CommitAttempt;
use trogonai_harness_config::steps::MaxAgentSteps;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_gateway::ChatUrl;
use trogonai_harness_gateway::capabilities::CapabilityResolver;
use trogonai_harness_gateway::provider::GatewayProvider;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::entropy::Entropy;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::secrets::{SecretStore, UrlOpener};
use trogonai_harness_host::standard_input::StandardInput;
use trogonai_harness_host_native::{
    BlockingTimer, NativeAsyncStandardInput, NativeDirectoryTree, NativeFileSystem, ProcessEnvironment, SystemClock,
    SystemEntropy,
};
use trogonai_harness_images::IMAGE_TOO_LARGE_NOTICE;
use trogonai_harness_images::calculate_next_image_id;
use trogonai_harness_images::source::{ImageReader, ImageUnreadableError};
use trogonai_harness_mcp::elicitation::Capabilities as McpElicitationCapabilities;
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_permissions::projection::RuleProjection;
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_permissions::{PermissionRuleSet, YOLO_WARNING};
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::pristine::PristineDiscardDisposition;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeTarget;
use trogonai_harness_skills::{
    Catalog, LoadEnv, PromptSection, SkillExecution, SkillHost, SkillOutput, SkillRequest, build_prompt_section,
    discovery_notice, explicit_binding_plan, explicit_prompt_section, load_skill,
};

use super::skill_call::RetainedStartupSkills;
use rustix::termios;
use trogonai_harness_tooling::Registry as ToolRegistry;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::web_search_runtime::WebSearchRuntime;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::{CredentialSource, ReasoningEffort};
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::recovery::RouteRecoveryStatus;
use trogonai_harness_types::{ModelId, ProviderId, ProviderUsage, SessionId, ToolName};
use trogonai_harness_workspace::ChangeTracker;
use trogonai_harness_workspace::StatuslineIdentityRuntime;
use trogonai_harness_workspace::access::{DirectoryIdentities, WorkspaceAccess};
use trogonai_harness_workspace::root::WorkspaceRoot;

use super::mcp_seams::AskMcpSeams;

/// Everything `trogonai-agent ask` needs before it opens its first turn.
pub struct Config<'cfg, T: HttpTransport + Clone + 'static> {
    /// Usage text written when the command line is invalid.
    pub command_usage: &'cfg str,
    /// Model used when nothing else selects one.
    pub default_model: &'cfg str,
    /// Step limit used when nothing else sets one.
    pub default_agent_step_limit: MaxAgentSteps,
    /// How many times the gateway client retries a request.
    pub gateway_retry_count: usize,
    /// The gateway chat endpoint URL.
    pub gateway_chat_url: &'cfg str,
    /// Path of the gateway model catalog endpoint.
    pub gateway_models_path: &'cfg str,
    /// The gateway provider a run streams through.
    pub gateway_provider: &'cfg GatewayProvider<T>,
    /// Whether the merged application settings enable generated titles.
    pub session_title_generation: bool,
    /// Launch-wide modifiers (route, run settings, overrides) parsed before the command.
    pub run_modifiers: crate::surface::parse::LaunchModifiers,
    /// Secret store for the run's credentials.
    pub secret_store: &'cfg dyn SecretStore,
    /// Supplies the system prompt and per-turn guidance.
    pub prompt_policy: PromptPolicy,
    /// Directory names the list tool skips.
    pub ignored_list_entries: Vec<String>,
    /// Most entries one directory listing returns.
    pub max_list_entries: usize,
    /// Most bytes one file read returns.
    pub max_read_file_bytes: usize,
    /// Most lines one file read returns.
    pub max_read_file_lines: usize,
    /// Longest line a file read returns before truncating it.
    pub max_read_file_line_len: usize,
    /// Most bytes of output one command run returns.
    pub max_command_output_bytes: usize,
    /// Most bytes one tool result returns.
    pub max_tool_result_bytes: usize,
    /// How many earlier turns are kept in the model's history.
    pub max_history_turns: usize,
    /// Loads the MCP runtime this run should talk to, if any.
    pub load_mcp_runtime: LoadMcpRuntimeFn,
    /// Context limit overrides given on the command line.
    pub context_limit_overrides: Vec<context_limits::LimitOverride>,
    /// Extra workspace directories given at launch.
    pub additional_directories: Vec<PathBuf>,
    /// Whether saved workspace directories are left out of this launch.
    pub saved_directories_suppressed: bool,
    /// Opens a URL in whatever the host considers a browser.
    pub url_opener: &'cfg dyn UrlOpener,
    /// The modes the run's tools can select from.
    pub mode_registry: &'cfg trogonai_harness_tooling::modes::Modes,
    /// Background processes the run's tools start and manage.
    pub background_process_provider: &'cfg dyn trogonai_harness_host::background_process::BackgroundProcesses,
    /// Resolves which credential a run authenticates with.
    pub credential_resolver: &'cfg trogonai_harness_auth::credentials::CredentialResolver<'cfg>,
    /// Answers the web search tool's queries.
    pub search_provider: Arc<dyn trogonai_harness_tooling::web_search_provider::SearchProvider>,
    /// Credential cell shared with the native Gateway search provider.
    pub gateway_credential: Option<trogonai_harness_acp::resolved_credential::ResolvedCredential>,
    /// The shell native commands start in, shared by every reader.
    pub command_shell: Arc<dyn trogonai_harness_permissions::CommandShellSource>,
    /// Where linked skills may resolve, shared with the skill tools this run was composed with.
    pub skill_symlink_authorities: trogonai_harness_skills::SharedSymlinkAuthorities,
    /// Where the skill tools this run was composed with record the files they load.
    pub skill_load_log: trogonai_harness_skills::SkillLoadLog,
}

/// One finished `trogonai-agent ask` invocation.
pub struct PromptRunResult {
    /// The process exit code the run ends with.
    pub exit_code: u8,
    pub(crate) final_verification: Option<super::final_verification::FinalVerification>,
    pub(crate) assistant_output: String,
    /// Raw text of the completed final response as saved to history, with its
    /// Markdown intact. `None` when the run ended without one. Unlike
    /// `assistant_output` it never holds text written before a tool call.
    pub(crate) final_source: Option<String>,
    /// The completed final response as a plain surface shows it, empty when
    /// the run ended without one.
    pub(crate) final_output: String,
    pub(crate) interrupted: bool,
    pub(crate) model: String,
    /// The gateway provider that served the run's latest answer, when the
    /// gateway said.
    pub(crate) resolved_provider: Option<trogonai_harness_types::ServedProvider>,
    pub(crate) session_id: String,
    pub(crate) tool_calls: Vec<ToolCallRecord>,
    pub(crate) step_count: usize,
    pub(crate) error_code: Option<String>,
    pub(crate) auth_failure: Option<FailureSnapshot>,
    /// The route recovery status the run ended with, if any.
    pub recovery: Option<RouteRecoveryStatus>,
    pub(crate) recovery_durable: bool,
    /// What the provider reported the turn spent, summed over its generations.
    pub(crate) usage: ProviderUsage,
    /// The model calls the run made, by what each was for, and the requests they took.
    /// `None` when the run kept no count, as an interactive session reports through
    /// `/trace` instead.
    pub(crate) model_calls: Option<trogonai_harness_gateway::ModelCallCounts>,
    /// The instruction and skill files the run loaded, with their digests.
    pub(crate) loaded_files: Vec<super::loaded_files::LoadedFile>,
}

/// The command line, parsed.
#[derive(Debug)]
pub(crate) struct AskOptions {
    /// `--tools`: which registered tools the run offers the model.
    pub(crate) offered_tools: offered_tools::OfferedTools,
    pub(crate) provider_override: Option<trogonai_harness_types::ProviderId>,
    pub(crate) run_settings: trogonai_harness_config::settings_registry::RunSettings,
    pub(crate) prompt: String,
    pub(crate) resume_target: Option<ResumeTarget>,
    pub(crate) permission_override: Option<PermissionMode>,
    pub(crate) model_override: Option<String>,
    pub(crate) effort_override: Option<ReasoningEffort>,
    pub(crate) fast_override: Option<bool>,
    pub(crate) service_tier_override: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
    pub(crate) provider_routing: trogonai_harness_types::ProviderRoutingOverride,
    pub(crate) image_paths: Vec<PathBuf>,
    pub(crate) images: Vec<ImageAttachment>,
    pub(crate) system_prompt_override: Option<String>,
    pub(crate) json_output: bool,
    /// Whether `--output-format stream-json` asked for one observation per line
    /// before the final result; implies [`Self::json_output`].
    pub(crate) stream_events: bool,
    /// `--max-duration`: how long the whole run may take before it is
    /// cancelled and ends with [`AskExit::TimedOut`].
    pub(crate) max_duration: Option<std::time::Duration>,
    /// `--allow`, `--deny` and `--permissions-file`, in the order given.
    pub(crate) permission_rule_sources: Vec<options::RunRuleSource>,
    /// Those sources read into rules, in the same order; filled by the full
    /// parse, never by the early route parse, so only it reads a file.
    pub(crate) permission_rules: Vec<trogonai_harness_permissions::PermissionRule>,
    /// `--contract`: the task contract file the run is held to.
    pub(crate) contract_path: Option<PathBuf>,
    /// Whether JSON and quiet runs may prompt for permission when stdin is a tty.
    pub(crate) prompt_permissions: bool,
    pub(crate) timeout_ms: Option<usize>,
    pub(crate) quiet: bool,
    pub(crate) verbose: bool,
    pub(crate) no_save: bool,
    pub(crate) no_skills: bool,
    pub(crate) no_color: bool,
    pub(crate) continue_recovery: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellAction {
    Run,
    Interact,
    Stop,
}

impl ShellAction {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Interact => "interact",
            Self::Stop => "stop",
        }
    }
}

/// One tool call as `trogonai-agent ask` reports it.
pub(crate) struct ToolCallRecord {
    pub(crate) name: String,
    pub(crate) status: String,
    pub(crate) action: Option<ShellAction>,
    pub(crate) error_category: Option<trogonai_harness_tooling::ToolCallOutcome>,
    pub(crate) error_code: Option<String>,
    pub(crate) command_result_json: Option<String>,
    pub(crate) ask_question_text: Option<String>,
    pub(crate) web_search_completion: Option<trogonai_harness_types::web::WebSearchCompletion>,
    pub(crate) web_fetch_completion: Option<trogonai_harness_types::web::WebFetchCompletion>,
}

/// A tool call still in flight, as far as the presenter is concerned.
pub(crate) struct PendingToolProgress {
    pub(crate) call_id: String,
    pub(crate) tool_name: String,
    pub(crate) text: Option<String>,
    pub(crate) visible: bool,
}

/// What a permission approval prompt decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionApprovalPromptResult {
    Approve,
    Deny,
    Unavailable,
}

/// Writes one chunk of text to a stream.
///
/// `Send + Sync` so interactive live turns can share the writer with the
/// dedicated worker thread that drains queued prompts.
pub type WriteFn = Arc<dyn Fn(&str) -> io::Result<()> + Send + Sync>;
pub(crate) type RestoreComposerFn = Arc<dyn Fn(&str) + Send + Sync>;
/// Publishes a finished prompt to the interactive application's history.
pub type PublishFinishedPromptFn =
    Arc<dyn Fn(trogonai_harness_types::history::FinishedPrompt) -> Result<(), String> + Send + Sync>;

/// What [`WritePermissionPromptFn`] found before writing anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionPromptAvailability {
    Ready,
    Unavailable,
}

/// Writes the permission-approval header for one command line.
pub(crate) type WritePermissionPromptFn = Rc<dyn Fn(&str) -> io::Result<PermissionPromptAvailability>>;

/// Reads the person's answer to a permission prompt [`WritePermissionPromptFn`] already wrote. Never returns [`PermissionApprovalPromptResult::Unavailable`]; that outcome belongs to [`WritePermissionPromptFn`], which runs first.
type PermissionApprovalRead = Pin<Box<dyn std::future::Future<Output = io::Result<PermissionApprovalPromptResult>>>>;
pub(crate) type ReadPermissionApprovalFn = Rc<dyn Fn() -> PermissionApprovalRead>;

#[derive(Default)]
struct NativeAskInput {
    reader: Option<NativeAsyncStandardInput>,
    pending: VecDeque<u8>,
}

#[async_trait::async_trait(?Send)]
impl StandardInput for NativeAskInput {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, trogonai_harness_host::StandardInputError> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.pending.is_empty() {
            // Prompt parsing owns stdin before the first interactive read.
            let reader = match &mut self.reader {
                Some(reader) => reader,
                None => self.reader.insert(NativeAsyncStandardInput::new()?),
            };
            let mut chunk = [0; 4096];
            let count = reader.read(&mut chunk).await?;
            self.pending.extend(&chunk[..count]);
        }
        let line = self
            .pending
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(self.pending.len(), |index| index + 1);
        let count = buffer.len().min(line);
        for (slot, byte) in buffer.iter_mut().zip(self.pending.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }
}

/// Reports whether a stream is a terminal.
pub(crate) type IsTtyFn = Rc<dyn Fn() -> bool>;

/// Loads what the run has decided before its first turn.
///
/// The Rust loader that answers this, [`trogonai_harness_agent::startup_state::load_startup_state`], instead takes the resolved paths, profile, filesystem, environment and credential resolver as parameters; a `RunDeps` built for production captures those in the closure it hands this field and calls the loader with `futures_executor::block_on`, leaving this seam only the arguments that vary per call. The [`RunRoute`] carries the run's `--model`, which stands in for a provider without a saved model.
pub(crate) type LoadStartupStateFn =
    Rc<dyn Fn(&str, MaxAgentSteps, &RunRoute) -> Result<StartupState, StartupStateError>>;

/// Loads startup state with an explicit auth mode.
pub(crate) type LoadStartupStateWithAuthModeFn =
    Rc<dyn Fn(&str, MaxAgentSteps, &RunRoute) -> Result<StartupState, StartupStateError>>;

/// Opens the session stores an [`AskContext`] needs before it can run a prompt. The default forwards to `AskContext::initialize_session_stores`, which `ask/bridge.rs` implements.
///
/// Awaiting it on [`run_prompt_internal`]'s own executor is what keeps it off a nested `futures_executor::block_on`, which panics rather than nests.
pub(crate) type InitializeSessionStoresFn<T> = Rc<
    dyn for<'a, 'ctx> Fn(
        &'a mut AskContext<'ctx, T>,
    )
        -> Pin<Box<dyn std::future::Future<Output = Result<(), InitializeSessionStoresError>> + 'a>>,
>;

/// Error `initialize_session_stores` can report.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct InitializeSessionStoresError {
    pub(crate) message: String,
}

/// Runs one already-queued prompt from opening it to recording how it ended. What `trogonai-harness-agent` built instead (`turn_execution::run_prompt`, taking `TurnRunSeams`/`TurnRun`) is a narrow-trait bundle assembled from an `AskContext`'s own state (the tool registry, the describer, the lifecycle view, and so on), so this seam takes `&AskContext<'_, T>` explicitly instead of capturing it, the same way `DiscardPristineSessionFn<T>` does: the default implementation (`ask/run.rs`'s wiring of the real functions) builds the seams bundle from the context and calls `trogonai_harness_agent::turn_execution::run_prompt`; a test double can ignore the context and return a canned result.
pub type ProcessQueuedPromptFn<T> = Rc<
    dyn for<'a, 'ctx> Fn(
        &'a AskContext<'ctx, T>,
        Option<Rc<dyn SemanticPresentationSink>>,
        LifecycleContext<'a>,
        RuntimeConfig,
        QueuedPrompt,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>> + 'a>>,
>;

/// Error `process_queued_prompt` can report.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ProcessQueuedPromptError {
    pub(crate) message: String,
}

/// Decides what happens to a pristine, never-written session on the way out. `SessionStore::discard_pristine_native_session` is async and takes its session by value, so this seam returns a boxed future rather than a bare disposition, the same way `ProcessQueuedPromptFn` and `LoadSkillsFn` do; the default implementation clones the context's (cheaply `Clone`) store and tracer into that future so it does not need to borrow the context past this call.
pub(crate) type DiscardPristineSessionFn<T> = Rc<
    dyn Fn(
        &AskContext<'_, T>,
        NativeWritableSession,
    ) -> Pin<Box<dyn std::future::Future<Output = PristineDiscardDisposition>>>,
>;

/// Persists the YOLO acknowledgment a headless run just made. `Store::attempt_user_patch` is async, so this seam returns a boxed future rather than a bare [`CommitAttempt`], the same way `DiscardPristineSessionFn` does.
pub(crate) type PersistYoloAcknowledgmentFn = Rc<dyn Fn() -> Pin<Box<dyn std::future::Future<Output = CommitAttempt>>>>;

/// Loads the MCP runtime a run should talk to, if any.
pub type LoadMcpRuntimeFn =
    Arc<dyn Fn(McpElicitationCapabilities) -> Result<Option<McpRuntime>, LoadMcpRuntimeError> + Send + Sync>;

/// Reads a workspace's skill catalog once, before the first turn. `trogonai_harness_agent::startup_skills::load_skills` also needs an `Environment`, a `FileSystem` and a `RootPolicy`; a Rust closure captures those, so this seam keeps only the workspace root and the directories the run's settings let linked skills resolve into as per-call arguments.
pub(crate) type LoadSkillsFn = Rc<
    dyn Fn(
        &Path,
        &trogonai_harness_skills::SymlinkAuthorities,
    ) -> Pin<Box<dyn std::future::Future<Output = LoadedSkills>>>,
>;

/// Error `load_mcp_runtime` can report.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct LoadMcpRuntimeError {
    /// What went wrong, as shown to the person.
    pub message: String,
}

/// Where a headless run reads stdin from.
#[derive(Clone, Default)]
pub(crate) enum StdinSource {
    #[default]
    Real,
    Tty,
    Bytes(Vec<u8>),
    ReadError,
}

/// The seams a headless run drives its host through.
pub struct RunDeps<T: HttpTransport + Clone + 'static> {
    /// Writes to standard output.
    pub write_stdout: WriteFn,
    /// Writes to standard error.
    pub write_stderr: WriteFn,
    pub(crate) write_permission_prompt: WritePermissionPromptFn,
    pub(crate) read_permission_approval: ReadPermissionApprovalFn,
    pub(crate) stdin_is_tty: IsTtyFn,
    pub(crate) stdout_is_tty: IsTtyFn,
    pub(crate) stderr_is_tty: IsTtyFn,
    /// Loads what a run has decided before its first turn.
    pub load_startup_state: LoadStartupStateFn,
    pub(crate) load_startup_state_with_auth_mode: LoadStartupStateWithAuthModeFn,
    pub(crate) initialize_session_stores: InitializeSessionStoresFn<T>,
    pub(crate) load_skills: LoadSkillsFn,
    pub(crate) tool_registry: ToolRegistry,
    pub(crate) context_registry: ContextRegistry,
    pub(crate) process_queued_prompt: ProcessQueuedPromptFn<T>,
    pub(crate) persist_yolo_acknowledgment: PersistYoloAcknowledgmentFn,
    pub(crate) discard_pristine_session: DiscardPristineSessionFn<T>,
    pub(crate) load_mcp_runtime: LoadMcpRuntimeFn,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) entropy: Arc<dyn Entropy>,
    pub(crate) stdin_reader: Rc<RefCell<Box<dyn StandardInput>>>,
    pub(crate) image_snapshot_private_dir: Option<Arc<dyn PrivateDirHandle>>,
    pub(crate) install_headless_interrupt: bool,
    pub(crate) stdin_source: StdinSource,
    pub(crate) tracer: Arc<trogonai_harness_host::trace::Tracer>,
    pub(crate) cancel: trogonai_harness_host::cancel::CancelToken,
    pub(crate) files: Arc<dyn trogonai_harness_host::fs::FileSystem>,
    pub(crate) environment: Arc<dyn trogonai_harness_host::env::Environment>,
    pub(crate) settings_store: Option<Rc<RefCell<trogonai_harness_config::settings_store::Store>>>,
    pub(crate) host: trogonai_harness_host::Host,
    /// What a captured `shell` run is executed by. Separate from
    /// [`Self::host`]'s `process`, which spawns a command and waits for its
    /// whole output; a managed execution streams one, so it needs the
    /// pipeline capability rather than the one-shot one. `None` leaves the
    /// managed registry unable to run anything, which is what a test that
    /// never reaches a command wants and what production must never pass.
    pub(crate) pipeline_spawn: Option<Arc<dyn trogonai_harness_host::PipelineSpawn>>,
    pub(crate) home: PathBuf,
    /// The directory [`Self::home`] names, opened. `None` when a run has no home directory to reach, which leaves the root absent and the run unsaved, the same answer `settings_store`'s `None` gives.
    pub(crate) home_dir: Option<Arc<dyn PrivateDirHandle>>,
    /// trogonai's own usage record, which every answer a sign-in without usage
    /// reports receives is added to. One per run, so a turn's answers add to
    /// the record without reading it again. `None` without a home directory.
    pub(crate) usage_ledger: Option<Arc<dyn trogonai_harness_usage::local::Ledger>>,
    pub(crate) mcp_seams: Option<Rc<AskMcpSeams>>,
    /// The real value of `HOME` in the process environment, read once here and carried on the context, for the same reason `environment` itself is carried rather than read fresh: a tool that ran under WASM has no process environment of its own to read.
    ///
    /// Deliberately not [`Self::home`]: that field substitutes `/tmp` when
    /// `HOME` is unset, which is the right default for the best-effort
    /// private directory it opens, but would be wrong reused here -- a
    /// `~` path is supposed to refuse when `HOME` is unset, and a `/tmp`
    /// substitute would instead resolve it silently under `/tmp`.
    pub(crate) tool_home: Option<PathBuf>,
    /// Shared subagent provider registered on the tool registry.
    pub(crate) subagent_provider: Option<Arc<super::subagent_provider::AskSubagentProvider<T>>>,
    /// How the file tools in [`Self::tool_registry`] are admitted again at a
    /// child's own worktree; `None` where they cannot be, and an isolated
    /// child is then given no tools rather than ones rooted in the parent.
    pub(crate) workspace_tools: Option<Arc<dyn trogonai_harness_agent::workspace_tools::WorkspaceTools>>,
}

/// How a headless run presents what it produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputMode {
    Quiet,
    Json,
    /// [`Self::Json`], with every source observation written to stdout as one
    /// `EventEnvelope` line while the run goes, and the result as the last line.
    StreamJson,
    Raw,
    Terminal,
    TerminalNoColor,
}

impl OutputMode {
    pub(crate) fn is_terminal(self) -> bool {
        matches!(self, OutputMode::Terminal | OutputMode::TerminalNoColor)
    }

    pub(crate) fn captures_json(self) -> bool {
        matches!(self, OutputMode::Json | OutputMode::StreamJson)
    }

    pub(crate) fn streams_events(self) -> bool {
        matches!(self, OutputMode::StreamJson)
    }
}

/// The turn this run executes, with where its number came from.
///
/// An admitted worker turn and a recovery checkpoint keep their number across a restart; with
/// neither, the number comes from the tracer's counter, which starts over with the process, and
/// a restarted run that keeps the session id can repeat a turn id and call id.
///
/// # Errors
///
/// Fails when a recovery checkpoint names another turn than the admitted live worker turn.
pub(crate) fn turn_of_ask(
    admitted: Option<trogonai_harness_types::TurnId>,
    checkpoint: Option<trogonai_harness_types::TurnId>,
    tracer: &trogonai_harness_host::trace::Tracer,
) -> io::Result<trogonai_harness_types::SourcedTurn> {
    match (admitted, checkpoint) {
        (Some(admitted), Some(checkpoint)) if admitted != checkpoint => Err(io::Error::other(
            "recovery turn does not own the admitted live worker turn",
        )),
        (Some(admitted), _) => Ok(trogonai_harness_types::SourcedTurn::durable(admitted)),
        (None, Some(checkpoint)) => Ok(trogonai_harness_types::SourcedTurn::durable(checkpoint)),
        (None, None) => Ok(tracer.next_process_turn()),
    }
}

/// What a person is told when credential preparation fails before a run.
#[must_use]
fn preparation_failure_notice(error_name: &str) -> Option<&'static str> {
    match error_name {
        "CredentialStorageUnavailable" => {
            Some("Saved credential storage is unavailable. Check the saved credential, then retry.")
        }
        "CredentialTemporarilyUnavailable" => Some("Credential refresh is temporarily unavailable. Retry shortly."),
        "CredentialRefreshPersistenceUncertain" => {
            Some("Credential could not be saved. Check authentication storage before signing in again.")
        }
        "CredentialAuthorityChanged" => {
            Some("The credential account or team changed. Review authentication before retrying.")
        }
        _ => None,
    }
}

/// The notice a non-JSON `trogonai-agent ask` failure may show instead of a raw error name.
#[must_use]
pub(crate) fn ask_error_notice(error_name: &str) -> Option<&'static str> {
    if let Some(notice) = preparation_failure_notice(error_name) {
        return Some(notice);
    }
    match error_name {
        "ImagePreparationFailed" => Some(IMAGE_PREPARATION_FAILED_NOTICE),
        "PermissionRulesUnreadable" => Some(PERMISSION_RULES_UNREADABLE_NOTICE),
        "DenyRuleIgnoredInFullAccess" => Some(DENY_RULE_IGNORED_IN_FULL_ACCESS_NOTICE),
        CONTRACT_CHECKER_UNAVAILABLE => Some(crate::contract_checker_selection::NO_CHECKER),
        CONTRACT_BASELINE_FAILED => Some(
            "The files the contract protects could not be read to record their starting state, \
             so the run was not held to it. Check that the protected paths are readable.",
        ),
        "ModelImageCapabilityUnavailable" => Some(MODEL_IMAGE_CAPABILITY_UNAVAILABLE_NOTICE),
        _ => None,
    }
}

/// Where a live turn's full-only detail records go.
///
/// The interactive transcript implements it; a headless run has none. Naming
/// the transcript through this seam keeps the turn runner from naming the
/// renderer that draws it.
pub trait FullDetailTranscript: Send + Sync {
    /// Keeps one detail record shown only in the full transcript.
    fn append_full_detail_record(&self, notice: trogonai_harness_types::SemanticNotice, created_at_ms: i64);
}

/// How a headless run ended, as its process exit code says it.
///
/// A script reads the code before it reads anything else, so each cause it
/// can act on differently gets its own: fix the command line (2), sign in
/// (3), retry later (4), resume (5), raise the step cap (6), or allow more
/// time (124, the code `timeout(1)` uses). Signals keep their own ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskExit {
    /// The run did what it was asked.
    Success,
    /// It failed for a reason none of the others name.
    Failed,
    /// The command line, or the rules it gave, could not be used as given.
    Usage,
    /// No credential, or the credential was refused.
    Auth,
    /// The provider or the gateway reported a failure of its own.
    Provider,
    /// A recovery is waiting, and `--continue-recovery` can resume it.
    Paused,
    /// The turn ran out of steps.
    StepLimit,
    /// The run was held to a task contract and the contract was not met.
    ContractUnmet,
    /// `--max-duration` elapsed before the run finished.
    TimedOut,
}

impl AskExit {
    /// The process exit code.
    pub(crate) const fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failed => 1,
            Self::Usage => 2,
            Self::Auth => 3,
            Self::Provider => 4,
            Self::Paused => 5,
            Self::StepLimit => 6,
            Self::ContractUnmet => 7,
            Self::TimedOut => 124,
        }
    }

    /// The exit a run that failed under the error name `name` ends with.
    pub(crate) fn for_error_name(name: &str) -> Self {
        if is_credential_failure(name) {
            Self::Auth
        } else if matches!(
            name,
            "PermissionRulesUnreadable"
                | "DenyRuleIgnoredInFullAccess"
                | CONTRACT_FILE_READ_FAILED
                | INVALID_CONTRACT_FILE
                | CONTRACT_CHECKER_UNAVAILABLE
                | CONTRACT_CONFLICT
        ) {
            Self::Usage
        } else {
            Self::Failed
        }
    }
}

/// Whether a failure's name says the credential is missing or unusable.
fn is_credential_failure(name: &str) -> bool {
    name == "MissingCredentials" || preparation_failure_notice(name).is_some()
}

/// What a finished run's own record says about how it ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RunEnding<'a> {
    pub(crate) failed: bool,
    pub(crate) auth_failed: bool,
    pub(crate) error_code: Option<&'a str>,
    pub(crate) stop: Option<trogonai_harness_agent::finalization::PromptOutcome>,
    pub(crate) paused: bool,
    pub(crate) provider_failed: bool,
}

impl RunEnding<'_> {
    /// The exit, choosing the most specific cause when several apply: a
    /// credential problem explains a provider refusal, and a step cap or a
    /// pause explains a failed turn better than the failure alone.
    pub(crate) fn exit(self) -> AskExit {
        if !self.failed {
            return AskExit::Success;
        }
        if self.auth_failed || self.error_code.is_some_and(is_credential_failure) {
            return AskExit::Auth;
        }
        // A spent token budget ends the turn the way a spent step budget
        // does, so a script reads both as the same exit.
        if matches!(self.stop, Some(PromptOutcome::StepLimit | PromptOutcome::TokenLimit)) {
            return AskExit::StepLimit;
        }
        if self.stop == Some(PromptOutcome::ContractUnmet) {
            return AskExit::ContractUnmet;
        }
        if self.paused || self.stop == Some(PromptOutcome::RecoveryPaused) {
            return AskExit::Paused;
        }
        if self.provider_failed
            || matches!(
                self.stop,
                Some(
                    PromptOutcome::ProviderError
                        | PromptOutcome::ProviderOutcomeUnknown
                        | PromptOutcome::HttpError
                        | PromptOutcome::RouteRecoveryStopped
                )
            )
        {
            return AskExit::Provider;
        }
        AskExit::Failed
    }
}

pub(crate) use trogonai_harness_permissions::RunRulesRefusedError;

/// What trogonai says when `--allow` meets settings rules it could not read.
/// What configured providers have said about models their definitions do not
/// describe. Process-wide, so every prompt of an interactive session shares
/// one answer per model.
fn model_descriptions() -> &'static trogonai_harness_agent::configured_route::ModelDescriptions {
    static DESCRIPTIONS: std::sync::OnceLock<trogonai_harness_agent::configured_route::ModelDescriptions> =
        std::sync::OnceLock::new();
    DESCRIPTIONS.get_or_init(Default::default)
}

use super::final_verification::FinalVerification;
use constants::{
    CONTRACT_BASELINE_FAILED, CONTRACT_CHECKER_UNAVAILABLE, CONTRACT_CONFLICT, CONTRACT_FILE_BYTE_LIMIT,
    CONTRACT_FILE_READ_FAILED, CONTRACT_UNMET, DENY_RULE_IGNORED_IN_FULL_ACCESS_NOTICE,
    IMAGE_PREPARATION_FAILED_NOTICE, INVALID_CONTRACT_FILE, MODEL_IMAGE_CAPABILITY_UNAVAILABLE_NOTICE,
    NOTIFICATION_QUEUE_CAPACITY, PERMISSION_RULES_UNREADABLE_NOTICE,
};
pub(crate) use constants::{ONE_OFF_SESSION_NOT_RESUMABLE, STDIN_PROMPT_RESOURCE_BYTE_LIMIT};
use std::io::Read as _;
use trogonai_harness_agent::contract_gate::ContractStart;
use trogonai_harness_agent::finalization::PromptOutcome;

/// Decides what a run is held to, as every surface does
/// ([`trogonai_harness_agent::contract_gate::contract_start`]), naming a refusal
/// the way `ask` reports one.
///
/// # Errors
///
/// Returns [`ContractRefusal`] named [`CONTRACT_CONFLICT`] when `--contract`
/// reuses the recorded contract's id with terms that would loosen it.
fn contract_start(
    stored: Option<trogonai_harness_session::task_contract::TaskContractRecord>,
    given: Option<trogonai_harness_types::contract::TaskContract>,
) -> Result<trogonai_harness_agent::contract_gate::ContractStart, ContractRefusal> {
    trogonai_harness_agent::contract_gate::contract_start(stored, given).map_err(|conflict| ContractRefusal {
        name: CONTRACT_CONFLICT,
        detail: format!("--contract: {conflict}"),
    })
}

/// The `error` a run's result reports.
///
/// A failure recorded while the run went on is the more specific account and
/// keeps its name. An unmet contract records nothing of its own on the way, so
/// without this its result would say only that the run exited 7, never why.
fn reported_error_code(recorded: Option<String>, exit: AskExit) -> Option<String> {
    recorded.or_else(|| (exit == AskExit::ContractUnmet).then(|| CONTRACT_UNMET.to_owned()))
}

/// Why a run could not be held to its `--contract`: the name a JSON result and
/// the exit code are chosen by, and the detail a person reads on stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ContractRefusal {
    name: &'static str,
    detail: String,
}

/// Reads the task contract a `--contract` file states.
fn read_contract_file(path: &std::path::Path) -> Result<super::final_verification::LaunchContract, ContractRefusal> {
    let shown = path.display();
    let unreadable = |detail: String| ContractRefusal {
        name: CONTRACT_FILE_READ_FAILED,
        detail,
    };
    let file =
        std::fs::File::open(path).map_err(|error| unreadable(format!("failed to read --contract {shown}: {error}")))?;
    let mut text = String::new();
    file.take(CONTRACT_FILE_BYTE_LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(|error| unreadable(format!("failed to read --contract {shown}: {error}")))?;
    if text.len() as u64 > CONTRACT_FILE_BYTE_LIMIT {
        return Err(unreadable(format!("--contract {shown} is over 256 KiB")));
    }
    super::final_verification::LaunchContract::parse(&text).map_err(|error| ContractRefusal {
        name: INVALID_CONTRACT_FILE,
        detail: format!("--contract {shown}: {error}"),
    })
}

/// Reports a `--contract` refusal the way every other run refusal is reported:
/// the detail on stderr for a person, and in a JSON run the one result line a
/// script reads, named so it can branch on it.
fn report_contract_refusal(
    refusal: &ContractRefusal,
    json_output: bool,
    stream_events: bool,
    write_stdout: &WriteFn,
    write_stderr: &WriteFn,
) -> io::Result<u8> {
    let exit = AskExit::for_error_name(refusal.name).code();
    write_stderr(&format!("trogonai-agent ask: {}\n", refusal.detail))?;
    if json_output {
        write_stdout(&crate::ask::bridge::render_error_result(
            refusal.name,
            stream_events,
            exit,
        ))?;
    }
    Ok(exit)
}

/// The command line's rules, followed by a deny for every pattern the contract
/// protects.
///
/// Laid last so no `--allow` can reopen a protected file. A full-access run
/// enforces no deny at all, so none is added there; the checker's digests
/// still catch any change, and the turn ends as tampered.
fn with_contract_protection(
    run: &[trogonai_harness_permissions::PermissionRule],
    contract: Option<&trogonai_harness_types::contract::TaskContract>,
    permission_mode: PermissionMode,
) -> Vec<trogonai_harness_permissions::PermissionRule> {
    let mut rules = run.to_vec();
    if permission_mode == PermissionMode::Yolo {
        return rules;
    }
    if let Some(contract) = contract {
        rules.extend(contract.protected().iter().map(|pattern| {
            trogonai_harness_permissions::PermissionRule::new(
                "*",
                pattern.as_str(),
                trogonai_harness_contracts::PermissionAction::Deny,
            )
        }));
    }
    rules
}

/// The rules a run enforces: the settings' rules, then the command line's in
/// the order given, so a flag decides any call the two disagree on (the last
/// matching rule wins). Refused when the flags could not be enforced as given.
fn run_permission_rules(
    settings: &PermissionRuleSet,
    settings_unreadable: bool,
    permission_mode: PermissionMode,
    run: &[trogonai_harness_permissions::PermissionRule],
) -> Result<PermissionRuleSet, RunRulesRefusedError> {
    settings.followed_by_run(run, settings_unreadable, permission_mode)
}

/// Whether a headless run may prompt for permission approval.
#[must_use]
pub(crate) fn cli_permission_prompt_allowed(
    output_mode: OutputMode,
    prompt_permissions: bool,
    stdin_is_tty: bool,
) -> bool {
    match output_mode {
        OutputMode::Raw | OutputMode::Terminal | OutputMode::TerminalNoColor => true,
        OutputMode::Json | OutputMode::StreamJson | OutputMode::Quiet => prompt_permissions && stdin_is_tty,
    }
}

/// Whether two optional credential identity fields match.
#[must_use]
pub(crate) fn optional_credential_field_equal(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// What one call to [`run`] is asked to do.
pub(crate) struct RunOptions<T: HttpTransport + Clone + 'static> {
    /// Which registered tools the run offers the model. Only `trogonai-agent ask`
    /// holds tools back; an interactive turn offers every one.
    pub(crate) offered_tools: offered_tools::OfferedTools,
    pub(crate) provider_override: Option<trogonai_harness_types::ProviderId>,
    pub(crate) run_settings: trogonai_harness_config::settings_registry::RunSettings,
    pub(crate) output_mode: OutputMode,
    pub(crate) images: Vec<ImageAttachment>,
    pub(crate) command_timeout_ms: Option<usize>,
    pub(crate) save_session: bool,
    pub(crate) no_skills: bool,
    pub(crate) resume_target: Option<ResumeTarget>,
    pub(crate) color_enabled: bool,
    pub(crate) continue_recovery: bool,
    /// Whether the partial reply a continued turn resumes is already on screen,
    /// as it is after an interactive resume drew the session back.
    pub(crate) recovery_source_already_presented: bool,
    pub(crate) model_override: Option<String>,
    pub(crate) effort_override: Option<ReasoningEffort>,
    pub(crate) fast_override: Option<bool>,
    pub(crate) service_tier_override: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
    pub(crate) provider_routing: trogonai_harness_types::ProviderRoutingOverride,
    /// Whether JSON and quiet runs may prompt for permission when stdin is a tty.
    pub(crate) prompt_permissions: bool,
    /// Rules this run was given on its command line, laid after the settings'.
    pub(crate) permission_rules: Vec<trogonai_harness_permissions::PermissionRule>,
    /// The task contract the run is held to, when `--contract` named one.
    pub(crate) contract: Option<super::final_verification::LaunchContract>,
    /// The time `--max-duration` gave the run, which the model is told about.
    pub(crate) time_limit: Option<run_deadline::TimeLimit>,
    pub(crate) deps: RunDeps<T>,
}

/// Registry of live managed executions, behind the spawn that runs them.
///
/// `spawn` is what a captured `shell` run is ultimately executed by: without
/// one the registry admits a command and then refuses it as
/// `ManagedExecutionUnavailable`, so every production composition owes this a
/// real process spawn. Tests that never reach a command pass `None` rather
/// than granting themselves the power to start processes.
pub fn new_managed_executions(
    spawn: Option<Arc<dyn trogonai_harness_host::PipelineSpawn>>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
) -> Arc<trogonai_harness_tooling::managed_execution::Runtime> {
    Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
        spawn,
        clock,
        timer,
        trogonai_harness_permissions::command_effect::TargetOs::current(),
    ))
}

/// Durable and live turn state borrowed from the interactive composition.
///
/// A queued interactive prompt must not create a second session or MCP
/// runtime. These handles let the production ask turn composer operate on the
/// same state the concrete application exposes to commands and transitions.
///
/// The hook scope of a live turn: the interactive session's, not a one-shot
/// ask's, so a hook watching a pane sees the turn as the interactive session
/// it belongs to.
pub(crate) fn live_scope(
    workspace_root: &std::path::Path,
    session: Option<SessionId>,
) -> trogonai_harness_contracts::hook::Scope {
    let scope = trogonai_harness_contracts::hook::Scope::interactive(workspace_root.to_owned());
    match session {
        Some(session) => scope.in_session(session),
        None => scope,
    }
}

/// The session change tracker a turn records into, bound to the publication it started in.
///
/// A turn can outlive the session it started in: a fresh session waits only so long for it
/// before replacing the old one. Its changes belong to the old session's history, so once the
/// publication generation has moved on the turn no longer reaches the tracker.
#[derive(Clone)]
pub struct TurnChangeTracker {
    tracker: Arc<futures_util::lock::Mutex<ChangeTracker>>,
    publication: Arc<std::sync::atomic::AtomicU64>,
    generation: u64,
}

impl TurnChangeTracker {
    /// The tracker, for a turn that started while `publication` was at `generation`.
    #[must_use]
    pub const fn new(
        tracker: Arc<futures_util::lock::Mutex<ChangeTracker>>,
        publication: Arc<std::sync::atomic::AtomicU64>,
        generation: u64,
    ) -> Self {
        Self {
            tracker,
            publication,
            generation,
        }
    }

    /// The tracker, for a turn that is never replaced by another session.
    #[must_use]
    pub fn unbound(tracker: Arc<futures_util::lock::Mutex<ChangeTracker>>) -> Self {
        Self::new(tracker, Arc::default(), 0)
    }

    /// Locks the tracker, or `None` once the turn's session has been replaced.
    ///
    /// The generation is read under the lock, so a session transition that moves it before it
    /// clears the tracker either sees this turn's record cleared or never sees it made.
    pub async fn lock_current(&self) -> Option<futures_util::lock::MutexGuard<'_, ChangeTracker>> {
        let guard = self.tracker.lock().await;
        if self.publication.load(std::sync::atomic::Ordering::SeqCst) != self.generation {
            return None;
        }
        Some(guard)
    }
}

/// `signals` and `cancel` are the interactive worker's interrupt handles: the
/// UI thread owns the other end and Ctrl-C must reach this turn, not a fresh
/// [`WorkerRuntime`] / [`CancelToken`] created only for the ask composer.
///
/// `permission_worker` is the same [`WorkerRuntime`] the interactive UI paints
/// from, so `ask_permission` can open a footer approval the person can answer.
/// `wake_ui` requests a modal/footer frame as soon as a question is parked.
#[derive(Clone)]
pub struct LiveTurnState {
    /// Model request capabilities to resolve with; `None` falls back to the model catalog.
    pub capabilities: Option<trogonai_harness_agent::model_cache_runtime::ModelRequestCapabilities>,
    /// The session store the interactive session lives in.
    pub store: SessionStore,
    /// The interactive session's writable handle, once it has one.
    pub writable: Arc<Mutex<Option<NativeWritableSession>>>,
    /// The interactive session's runtime state.
    pub session: Arc<Mutex<SessionRuntime>>,
    /// The file changes this session can take back, shared across its turns.
    pub change_tracker: TurnChangeTracker,
    /// The interactive session's MCP runtime cell.
    pub mcp: Arc<Mutex<Option<McpRuntime>>>,
    /// Leases on that MCP runtime, shared across turns.
    pub mcp_leases: Arc<super::mcp_seams::McpLeases>,
    /// What the model was last told about MCP server availability, shared across turns.
    pub mcp_availability: Arc<Mutex<trogonai_harness_mcp::model_catalog::AvailabilityBaseline>>,
    /// Interactive transcript shell; full-only detail records append here on live turns.
    pub transcript: Arc<dyn FullDetailTranscript>,
    /// Where the turn's output is written.
    pub write_output: WriteFn,
    /// The interactive worker's interrupt signals.
    pub signals: trogonai_harness_agent::worker_runtime::TurnSignals,
    /// The interactive worker's cancel token.
    pub cancel: trogonai_harness_host::cancel::CancelToken,
    /// Traces the turn.
    pub tracer: Arc<trogonai_harness_host::trace::Tracer>,
    /// The worker the interactive UI paints from, so approvals open in its footer.
    pub permission_worker: Arc<Mutex<WorkerRuntime>>,
    /// The session's `/trace`-backing journal, for network calls this turn makes.
    pub network_journal: Arc<dyn trogonai_harness_agent::gateway_step::NetworkJournal>,
    /// The same session journal, for tool calls this turn or a subagent
    /// child it launches makes -- see [`AskContext::journal`].
    pub journal: Arc<dyn trogonai_harness_agent::tool_runtime::ToolCallJournal>,
    /// The same session journal, for the model catalog loads and lookups this turn makes.
    pub catalog_journal: Arc<dyn trogonai_harness_gateway::ModelCatalogJournal>,
    /// Asks the UI to draw a frame as soon as a question is parked.
    pub wake_ui: Arc<dyn Fn() + Send + Sync>,
    /// Managed command executions, shared across turns.
    pub managed_executions: Arc<trogonai_harness_tooling::managed_execution::Runtime>,
    /// Restores the interactive composer when it is empty after a terminal failure.
    pub restore_composer_if_empty: Option<RestoreComposerFn>,
    /// Publishes a rendered live turn back to the interactive application.
    pub publish_finished_prompt: PublishFinishedPromptFn,
}

/// A process-unique id for one [`AskContext`], naming the runtime that owns
/// what the context starts (`ask-runtime:<id>`).
#[derive(Debug, Clone, Copy)]
struct ContextRuntimeId(u64);

impl ContextRuntimeId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn owner(self) -> String {
        format!("ask-runtime:{}", self.0)
    }
}

/// Everything the `trogonai-agent ask` command touches for the length of one prompt.
///
/// Fields are `pub(crate)` so `ask/bridge.rs` can add `initialize_session_stores`, `tool_context`, `tool_registry`, `admission_auto_classifier`, `capture_image_attachment(s)` and `image_snapshot_storage_dir` as its own `impl AskContext` block, and `ask/agent_deps.rs` can read the agent-facing fields it needs to build the seams `runPromptInternal` calls into.
///
/// `presenter` is `trogonai_harness_agent::assistant_stream`'s `SemanticPresentationSink` counterpart for raw text and lifecycle notices, matching `crate::ask::presenter::AskPresenter`.
///
/// Most of it sits behind `&mut self` instead; `pending_tool_progress`, `step_count`, `deferred_tool_progress` and `raw_boundary_pending` sit behind `RefCell`/`Cell` instead (ruling 17), because `ToolLifecycleSink for AskContext` (`ask/agent_deps.rs`) and `dispatch_attention_required`'s callers reach them through `&self`.
pub struct AskContext<'ctx, T: HttpTransport + Clone + 'static> {
    pub(crate) cfg: Config<'ctx, T>,
    pub(crate) deps: RunDeps<T>,
    pub(crate) presenter: Option<Box<dyn crate::ask::presenter::AskPresenter>>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) entropy: Arc<dyn Entropy>,
    pub(crate) tracer: Arc<trogonai_harness_host::trace::Tracer>,
    pub(crate) cancel: trogonai_harness_host::cancel::CancelToken,
    pub(crate) files: Arc<dyn trogonai_harness_host::fs::FileSystem>,
    pub(crate) environment: Arc<dyn trogonai_harness_host::env::Environment>,
    pub(crate) credential_resolver: &'ctx trogonai_harness_auth::credentials::CredentialResolver<'ctx>,
    pub(crate) log_options: trogonai_harness_session::log::Options,
    pub(crate) scope: trogonai_harness_contracts::hook::Scope,
    pub(crate) lifecycle_runtime: trogonai_harness_tooling::hooks::HookRuntime,
    pub(crate) lifecycle_view: trogonai_harness_tooling::hooks::HookRuntimeView,
    pub(crate) auto_classifier: Option<Box<dyn trogonai_harness_permissions::AutomaticReviewer>>,
    pub(crate) web_fetch_runtime: trogonai_harness_tooling::web_fetch_cache::WebFetchCache,
    pub(crate) total_input_tokens: std::cell::Cell<u64>,
    pub(crate) total_output_tokens: std::cell::Cell<u64>,
    pub(crate) workspace_root: PathBuf,
    pub(crate) workspace_access: WorkspaceAccess,
    /// The process's language servers, when any are configured.
    pub(crate) language: Option<crate::lsp_component_selection::LanguageHandle>,
    pub(crate) api_key: String,
    pub(crate) gateway_team: Option<String>,
    pub(crate) credential_source: Option<CredentialSource>,
    /// The provider a resumed session was moved to, when it records one.
    pub(crate) saved_provider: Option<trogonai_harness_types::ProviderId>,
    /// The provider route this run's turns are sent to.
    pub(crate) provider: ProviderId,
    pub(crate) configured_providers: trogonai_harness_config::Registry,
    /// The subscription account a non-gateway route speaks for.
    pub(crate) account_id: Option<trogonai_harness_types::CredentialAccountId>,
    /// The client version a route refuses requests without.
    pub(crate) client_version: Option<String>,
    pub(crate) model_catalog_access: CatalogAccess<'ctx>,
    pub(crate) model: String,
    pub(crate) agent_step_limit: MaxAgentSteps,
    /// When the run stops, for a run with a time limit.
    pub(crate) run_clock: Option<trogonai_harness_agent::run_clock::RunClock>,
    /// The cap on one turn of a child session, beside the run's own.
    pub(crate) subagent_step_limit: MaxAgentSteps,
    /// How many tokens the replies of one turn may use, a child's as well.
    pub(crate) turn_tokens: trogonai_harness_config::MaxTurnTokens,
    /// How many children of the root may run a turn at once.
    pub(crate) running_subagent_limit: trogonai_harness_config::MaxRunningSubagents,
    /// How many tokens the session may spend across all its turns.
    pub(crate) session_tokens: trogonai_harness_config::MaxSessionTokens,
    /// What the session has spent, seeded on first use from the reply usage a
    /// resumed session already persisted.
    pub(crate) tokens_spent: std::cell::OnceCell<trogonai_harness_agent::session_spend::SessionTokens>,
    /// Model calls tools made in the current turn and not yet saved as reply
    /// usage, so a resumed session counts them toward its token ceiling.
    pub(crate) unsaved_tool_usage: RefCell<Vec<trogonai_harness_types::ProviderUsage>>,
    /// Whether a child may ask for a git worktree of its own.
    pub(crate) subagent_worktrees: bool,
    /// Whether the agent keeps notes for its later sessions in the project.
    pub(crate) project_notes: bool,
    /// Whether the agent searches the transcripts of the project's earlier sessions.
    pub(crate) session_history: bool,
    /// Whether the notes are checked against earlier sessions before a new session's first turn.
    pub(crate) notes_review: bool,
    /// The earlier sessions the notes are checked against, once they are read.
    pub(crate) notes_review_earlier: Option<Arc<[trogonai_harness_session::project_transcripts::ProjectTranscript]>>,
    /// The note about the earlier sessions the search tool was given, once it is registered.
    pub(crate) session_history_note: Option<String>,
    pub(crate) max_tool_result_bytes: usize,
    pub(crate) context_limits: context_limits::Limits,
    pub(crate) fast_mode: bool,
    pub(crate) service_tier: trogonai_harness_types::service_tier::ServiceTierSelection,
    pub(crate) provider_routing: trogonai_harness_types::ProviderRouting,
    /// The gateway provider that served the latest answer this run.
    pub(crate) resolved_provider: std::cell::RefCell<Option<trogonai_harness_types::ServedProvider>>,
    pub(crate) effort: ReasoningEffort,
    pub(crate) first_call_tool_choice: ToolChoice,
    pub(crate) permission_mode: PermissionMode,
    pub(crate) permission_rules: PermissionRuleSet,
    pub(crate) mode_id: String,
    pub(crate) worker: WorkerRuntime,
    /// Shared interactive worker used for footer approval prompts on live turns.
    ///
    /// Headless `trogonai-agent ask` leaves this `None` and uses the stdin y/N prompter.
    pub(crate) live_permission_worker: Option<Arc<Mutex<WorkerRuntime>>>,
    /// The session's `/trace`-backing journal, on a live interactive turn.
    ///
    /// Headless `trogonai-agent ask` leaves this `None`; there is no `/trace` command to
    /// read a network call back from outside the interactive native app.
    /// Counts a headless run's model calls for its result line, and is also its
    /// [`Self::network_journal`]. `None` for an interactive turn, which journals for
    /// `/trace` instead.
    pub(crate) model_call_counter: Option<Arc<super::model_call_counter::ModelCallCounter>>,
    pub(crate) network_journal: Option<Arc<dyn trogonai_harness_agent::gateway_step::NetworkJournal>>,
    /// The same session journal, for tool calls a top-level turn or a
    /// subagent child it launches makes.
    ///
    /// Headless `trogonai-agent ask` leaves this `None` for the same reason
    /// [`Self::network_journal`] does: there is no live
    /// `NativeAppRuntimeComposition::diagnostics` to hand in outside the
    /// interactive native app, and a journal nothing ever reads back is not
    /// worth constructing. [`crate::ask::tool_machine::ToolMachineParts`]
    /// and [`crate::ask::subagent_child::AskChild::run`] both read this,
    /// matching `entry/mod.rs`'s `execute_tool_call`, the only other
    /// production caller that wires a real `ToolCallJournal` into a
    /// `ToolMachine`.
    pub(crate) journal: Option<Arc<dyn trogonai_harness_agent::tool_runtime::ToolCallJournal>>,
    /// The session journal for catalog loads and lookups; headless runs leave this `None`.
    pub(crate) catalog_journal: Option<Arc<dyn trogonai_harness_gateway::ModelCatalogJournal>>,
    /// Interactive transcript shell for full-only detail records; headless runs leave this `None`.
    pub(crate) transcript: Option<Arc<dyn FullDetailTranscript>>,
    pub(crate) statusline_context: bool,
    pub(crate) statusline_session: bool,
    pub(crate) statusline_workspace: bool,
    pub(crate) statusline_identity: RefCell<StatuslineIdentityRuntime>,
    /// Requests a modal/footer frame after a live permission question is parked.
    pub(crate) wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Restores the interactive composer when it is empty after a terminal failure.
    pub(crate) restore_composer_if_empty: Option<RestoreComposerFn>,
    /// Interactive finished-turn publication; headless runs persist strictly in propagation.
    pub(crate) publish_finished_prompt: Option<PublishFinishedPromptFn>,
    pub(crate) use_process_interrupt_flag: bool,
    pub(crate) subagent_host: Option<Box<super::subagent_host::SubagentHostBundle>>,
    pub(crate) subagent_skills_prompt: String,
    /// Whether `subagent_skills_prompt` left skills out for size.
    pub(crate) subagent_skills_omitted: bool,
    pub(crate) subagent_explicit_skills_prompt: String,
    pub(crate) store: Option<SessionStore>,
    /// `Arc<Mutex<..>>` rather than a bare `Mutex` so [`crate::ask::bridge::AskSubagentAuthority`] and
    /// [`crate::ask::subagent_child::AskChild`] can each hold a cloned handle
    /// onto the same cell instead of borrowing the whole [`AskContext`]:
    /// storing a `Runtime<'ctx>` that itself borrows either of those types
    /// back into `self.subagent_host` is a self-referential construction a
    /// plain `&'ctx AskContext` borrow cannot express, but a cloned
    /// `Arc<Mutex<..>>` handle can be held independently of `self`. Shared
    /// with the interactive worker thread as [`LiveTurnState`].
    pub writable: Arc<Mutex<Option<NativeWritableSession>>>,
    /// Session id for tool attribution, cached because [`Self::writable`] is
    /// temporarily taken out during session I/O awaits and may be cleared by
    /// fresh-auth cleanup while a turn still needs a stable id.
    tool_session_id: RefCell<Option<SessionId>>,
    pub(crate) requested_resume: Option<ResumeTarget>,
    pub(crate) seed_model: String,
    /// The provider a session started by this run records.
    pub(crate) seed_provider: Option<trogonai_harness_types::ProviderId>,
    pub(crate) command_timeout_ms: Option<usize>,
    /// `Arc<Mutex<..>>` for the same reason [`Self::writable`] is.
    pub(crate) session: Arc<Mutex<SessionRuntime>>,
    /// The file changes this session can take back, when it keeps a change tracker.
    pub(crate) tracker: Option<TurnChangeTracker>,
    pub(crate) skills_dir: PathBuf,
    /// The catalog retained at startup for skill-call preparation.
    pub(crate) retained_startup_skills: Option<RetainedStartupSkills>,
    pub(crate) context_snapshot: GatheredContextSnapshot,
    /// How many history turns the session held before this run's prompt, so
    /// the result reports only the instructions this run was given.
    pub(crate) history_turns_before_run: std::cell::Cell<usize>,
    pub(crate) context_enabled: bool,
    /// `Arc<Mutex<..>>` for the same reason [`Self::writable`] is.
    pub(crate) mcp: Arc<Mutex<Option<McpRuntime>>>,
    /// What the model was last told about MCP server availability; shared
    /// across an interactive session's turns so a change is reported once.
    pub(crate) mcp_availability: Arc<Mutex<trogonai_harness_mcp::model_catalog::AvailabilityBaseline>>,
    owns_mcp: bool,
    pub(crate) mcp_elicitation_capabilities: McpElicitationCapabilities,
    pub(crate) failed: std::cell::Cell<bool>,
    pub(crate) typed_error_code: RefCell<Option<String>>,
    pub(crate) auth_failure: RefCell<Option<FailureSnapshot>>,
    pub(crate) output_mode: OutputMode,
    /// Whether text written to stderr may keep its colours: on a live turn,
    /// whose stderr is the interactive transcript, or on a terminal without
    /// `--no-color`.
    pub(crate) stderr_color: bool,
    /// Whether JSON and quiet runs may prompt for permission when stdin is a tty.
    pub(crate) prompt_permissions: bool,
    /// Where a restarted JSON preview started in `assistant_output`.
    pub(crate) response_output_start: std::cell::Cell<usize>,
    /// Whether a JSON preview from an interrupted assistant stream is still buffered.
    pub(crate) response_restart_pending: std::cell::Cell<bool>,
    pub(crate) pending_tool_progress: RefCell<Vec<PendingToolProgress>>,
    pub(crate) deferred_tool_progress: RefCell<Vec<String>>,
    pub(crate) raw_boundary_pending: std::cell::Cell<bool>,
    pub(crate) raw_trailing_newlines: std::cell::Cell<u8>,
    pub(crate) raw_has_output: std::cell::Cell<bool>,
    pub(crate) assistant_output: RefCell<String>,
    pub(crate) final_source: RefCell<Option<String>>,
    pub(crate) final_output: RefCell<String>,
    pub(crate) turn_usage: std::cell::Cell<ProviderUsage>,
    /// Stable live receipt identities, retained even when a publication is retried.
    /// The task contract this run is held to: set before the turn, read by the
    /// turn loop on every step, and changed by the `task_contract` tool.
    pub(crate) contract_slot: trogonai_harness_agent::contract_gate::ContractSlot,
    /// Whether this run named a contract or resumes a session that may hold one, either
    /// of which makes the `task_contract` tool useful with nobody to ask.
    pub(crate) contract_requested: bool,
    pub(crate) reply_usage_receipts: RefCell<
        std::collections::HashMap<
            trogonai_harness_agent::runtime_deps::ReplyUsagePosition,
            trogonai_harness_session::reply_usage::ReplyUsage,
        >,
    >,
    pub(crate) tool_call_records: RefCell<Vec<ToolCallRecord>>,
    pub(crate) step_count: std::cell::Cell<usize>,
    /// The last observation sequence a `stream-json` run wrote; zero before the first.
    pub(crate) event_seq: std::cell::Cell<u64>,
    /// Why the latest turn stopped, as its trace recorded it.
    pub(crate) stop_reason: std::cell::Cell<Option<trogonai_harness_agent::finalization::PromptOutcome>>,
    /// Whether a turn ended paused on a recovery.
    pub(crate) turn_paused: std::cell::Cell<bool>,
    /// Whether the provider or gateway refused a request for its own reasons.
    pub(crate) provider_failed: std::cell::Cell<bool>,
    /// The session a `stream-json` run's envelopes name, pinned at its first
    /// event so a later fresh-auth cleanup cannot change or drop their owner.
    pub(crate) event_session_id: RefCell<Option<SessionId>>,
    pub(crate) web_search_runtime: WebSearchRuntime,
    pub(crate) capability_resolver: Box<dyn CapabilityResolver>,
    pub(crate) active_turn_id: u64,
    /// Where `active_turn_id` was numbered, which decides whether an MCP call's key names this run.
    pub(crate) turn_source: trogonai_harness_types::TurnSource,
    admitted_live_turn: Option<trogonai_harness_types::TurnId>,
    context_runtime: ContextRuntimeId,
    pub(crate) notification_queue: Option<mpsc::Receiver<Cue>>,
    pub(crate) image_snapshot_temp_dir: Option<PathBuf>,
    /// The prompt's images as fitted to the selected model, ready to encode.
    pub(crate) admitted_images: RefCell<trogonai_harness_contracts::provider::VerifiedAttachments>,
    pub(crate) prompt_snapshot_committed: std::cell::Cell<bool>,
    pub(crate) last_recovery_status: RefCell<Option<RouteRecoveryStatus>>,
    /// Shell and foreground commands this process owns for staleness scans on resume.
    pub(crate) managed_executions: Arc<trogonai_harness_tooling::managed_execution::Runtime>,
    /// Dynamic MCP tool names this run's `capability_search`/`mcp_select_tool`
    /// calls have handed to the model, the headless twin of the interactive
    /// path's `advertised_dynamic_tool_names`. See
    /// [`crate::ask::mcp_bridge::SelectedDynamicMcpTools`] for why the
    /// permission ladder asks selection rather than existence.
    pub(crate) selected_dynamic_mcp_tools: crate::ask::mcp_bridge::SelectedDynamicMcpTools,
    pub(crate) no_skills: bool,
    /// The per-model-call plugin this run selected, when the launcher named
    /// one. A child turn receives a child hook from that plugin, not the
    /// parent turn's composed hook.
    pub(crate) model_call_plugin: RefCell<Option<trogonai_harness_agent::model_call_plugin::ModelCallPlugin>>,
}

impl<'ctx, T: HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    pub(crate) fn provider_credential(&self) -> Result<Credential, trogonai_harness_types::gateway::GatewayIdError> {
        if self.api_key.is_empty()
            && trogonai_harness_agent::configured_route::bundle(self.provider, &self.configured_providers)
                .is_some_and(|bundle| bundle.spec().auth == trogonai_harness_gateway::ConfiguredAuth::None)
        {
            return Ok(Credential::empty());
        }
        Credential::new(&self.api_key)
    }

    /// Builds a fresh context for one `trogonai-agent ask` invocation.
    pub fn new(cfg: Config<'ctx, T>, deps: RunDeps<T>, workspace_root: PathBuf) -> Self {
        let clock = Arc::clone(&deps.clock);
        let timer = Arc::clone(&deps.timer);
        let entropy = Arc::clone(&deps.entropy);
        let tracer = Arc::clone(&deps.tracer);
        let cancel = deps.cancel.clone();
        let files = Arc::clone(&deps.files);
        let environment = Arc::clone(&deps.environment);
        let credential_resolver = cfg.credential_resolver;
        let scope = trogonai_harness_contracts::hook::Scope::ask(workspace_root.clone());
        let model = cfg.default_model.to_string();
        let mode_id = cfg
            .mode_registry
            .default_mode()
            .map(|id| id.as_str().to_string())
            .unwrap_or_default();
        let session = SessionRuntime::new(cfg.max_history_turns);
        let web_search_runtime = WebSearchRuntime::new(Arc::clone(&cfg.search_provider), Arc::clone(&tracer));
        let web_fetch_runtime = trogonai_harness_tooling::web_fetch_cache::WebFetchCache::new(
            Arc::clone(&clock),
            trogonai_harness_tooling::web_fetch_cache::CacheLimits::default(),
        );
        let lifecycle_runtime = trogonai_harness_tooling::hooks::HookRuntime::new(Arc::clone(&tracer));
        let lifecycle_view = trogonai_harness_tooling::hooks::HookRuntimeView::empty();
        let managed_executions = new_managed_executions(
            deps.pipeline_spawn.clone(),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.timer),
        );
        let statusline_identity = RefCell::new(StatuslineIdentityRuntime::new(Arc::clone(&files), false));

        Self {
            service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
            cfg,
            deps,
            presenter: None,
            clock,
            timer,
            entropy,
            tracer,
            cancel,
            files,
            environment,
            credential_resolver,
            log_options: trogonai_harness_session::log::Options::default(),
            scope,
            lifecycle_runtime,
            lifecycle_view,
            auto_classifier: None,
            web_fetch_runtime,
            total_input_tokens: std::cell::Cell::new(0),
            total_output_tokens: std::cell::Cell::new(0),
            workspace_root,
            workspace_access: WorkspaceAccess::default(),
            language: None,
            api_key: String::new(),
            gateway_team: None,
            credential_source: None,
            saved_provider: None,
            provider: ProviderId::Gateway,
            configured_providers: trogonai_harness_config::Registry::default(),
            account_id: None,
            client_version: None,
            model_catalog_access: CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential),
            model: model.clone(),
            agent_step_limit: MaxAgentSteps::default(),
            run_clock: None,
            subagent_step_limit: trogonai_harness_config::DEFAULT_SUBAGENT_STEPS,
            turn_tokens: trogonai_harness_config::MaxTurnTokens::Unbounded,
            running_subagent_limit: trogonai_harness_config::DEFAULT_RUNNING_SUBAGENTS,
            session_tokens: trogonai_harness_config::MaxSessionTokens::Unbounded,
            tokens_spent: std::cell::OnceCell::new(),
            unsaved_tool_usage: RefCell::new(Vec::new()),
            subagent_worktrees: true,
            project_notes: false,
            session_history: false,
            notes_review: false,
            notes_review_earlier: None,
            session_history_note: None,
            max_tool_result_bytes: 64 * 1024,
            context_limits: context_limits::Limits::default(),
            fast_mode: false,
            provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
            resolved_provider: std::cell::RefCell::new(None),
            effort: ReasoningEffort::default(),
            first_call_tool_choice: ToolChoice::default(),
            permission_mode: PermissionMode::Ask,
            permission_rules: PermissionRuleSet::default(),
            mode_id,
            worker: WorkerRuntime::default(),
            live_permission_worker: None,
            model_call_counter: None,
            network_journal: None,
            journal: None,
            catalog_journal: None,
            transcript: None,
            statusline_context: false,
            statusline_session: false,
            statusline_workspace: false,
            statusline_identity,
            wake_ui: None,
            restore_composer_if_empty: None,
            publish_finished_prompt: None,
            use_process_interrupt_flag: false,
            subagent_host: None,
            subagent_skills_prompt: String::new(),
            subagent_skills_omitted: false,
            subagent_explicit_skills_prompt: String::new(),
            store: None,
            writable: Arc::new(Mutex::new(None)),
            tool_session_id: RefCell::new(None),
            requested_resume: None,
            seed_model: model.clone(),
            seed_provider: None,
            command_timeout_ms: None,
            session: Arc::new(Mutex::new(session)),
            tracker: None,
            skills_dir: PathBuf::new(),
            retained_startup_skills: None,
            context_snapshot: GatheredContextSnapshot::default(),
            history_turns_before_run: std::cell::Cell::new(0),
            context_enabled: true,
            #[allow(clippy::arc_with_non_send_sync)]
            mcp: Arc::new(Mutex::new(None)),
            mcp_availability: Arc::default(),
            owns_mcp: true,
            mcp_elicitation_capabilities: McpElicitationCapabilities::default(),
            failed: std::cell::Cell::new(false),
            typed_error_code: RefCell::new(None),
            auth_failure: RefCell::new(None),
            output_mode: OutputMode::Raw,
            stderr_color: false,
            prompt_permissions: false,
            response_output_start: std::cell::Cell::new(0),
            response_restart_pending: std::cell::Cell::new(false),
            pending_tool_progress: RefCell::new(Vec::new()),
            deferred_tool_progress: RefCell::new(Vec::new()),
            raw_boundary_pending: std::cell::Cell::new(false),
            raw_trailing_newlines: std::cell::Cell::new(0),
            raw_has_output: std::cell::Cell::new(false),
            assistant_output: RefCell::new(String::new()),
            final_source: RefCell::new(None),
            final_output: RefCell::new(String::new()),
            turn_usage: std::cell::Cell::new(ProviderUsage::default()),
            contract_slot: Default::default(),
            contract_requested: false,
            reply_usage_receipts: RefCell::new(Default::default()),
            tool_call_records: RefCell::new(Vec::new()),
            step_count: std::cell::Cell::new(0),
            event_seq: std::cell::Cell::new(0),
            stop_reason: std::cell::Cell::new(None),
            turn_paused: std::cell::Cell::new(false),
            provider_failed: std::cell::Cell::new(false),
            event_session_id: RefCell::new(None),
            web_search_runtime,
            capability_resolver: Box::new(trogonai_harness_gateway::capability_cache::CatalogCapabilities::new()),
            active_turn_id: 0,
            turn_source: trogonai_harness_types::TurnSource::Process,
            admitted_live_turn: None,
            context_runtime: ContextRuntimeId::next(),
            notification_queue: None,
            image_snapshot_temp_dir: None,
            admitted_images: RefCell::default(),
            prompt_snapshot_committed: std::cell::Cell::new(false),
            last_recovery_status: RefCell::new(None),
            managed_executions,
            selected_dynamic_mcp_tools: Default::default(),
            no_skills: false,
            model_call_plugin: RefCell::new(None),
        }
    }

    /// Records whether restored history references shell handles this process does not own.
    pub(crate) fn update_stale_shell_handles(&self, history: &[trogonai_harness_types::history::HistoryTurn]) {
        trogonai_harness_session::update_stale_shell_handles(
            &mut self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            history,
            &self.managed_executions,
        );
    }

    fn bind_subagent_provider(&self) {
        let Some(provider) = self.deps.subagent_provider.as_ref() else {
            return;
        };
        if self.subagent_host.is_some() {
            provider.bind_turn();
        }
    }

    fn clear_subagent_provider_binding(&self) {
        if let Some(provider) = self.deps.subagent_provider.as_ref() {
            provider.clear_turn();
        }
    }

    async fn install_live_turn_state(&mut self, state: LiveTurnState, _startup: &StartupState) -> io::Result<()> {
        self.admitted_live_turn = Some(
            state
                .permission_worker
                .lock()
                .map_err(|_| io::Error::other("live worker lock poisoned"))?
                .active_turn_id()
                .ok_or_else(|| io::Error::other("live turn has no admitted worker ownership"))?,
        );
        self.store = Some(state.store);
        self.writable = state.writable;
        self.remember_tool_session_id_from_writable();
        // A live turn belongs to the interactive session: its hooks see an
        // interactive turn in that session, not a one-shot ask.
        self.scope = live_scope(&self.workspace_root, self.tool_session_id.borrow().clone());
        self.session = state.session;
        self.tracker = Some(state.change_tracker);
        self.mcp = state.mcp;
        if let Some(seams) = self.deps.mcp_seams.as_mut() {
            Rc::get_mut(seams)
                .ok_or_else(|| io::Error::other("live MCP seams were shared before installation"))?
                .leases = state.mcp_leases;
        }
        self.mcp_availability = state.mcp_availability;
        self.owns_mcp = false;
        // Share the interactive worker's cancel ends so Ctrl-C on the UI
        // thread interrupts this turn instead of a disconnected default
        // WorkerRuntime / CancelToken created only for ask.
        self.worker.install_signals(state.signals);
        self.deps.cancel = state.cancel;
        self.live_permission_worker = Some(state.permission_worker);
        self.network_journal = Some(state.network_journal);
        self.journal = Some(state.journal);
        self.catalog_journal = Some(state.catalog_journal);
        self.capability_resolver = match state.capabilities {
            Some(capabilities) => Box::new(capabilities),
            None => Box::new(self.catalog_capabilities()),
        };
        self.transcript = Some(state.transcript);
        self.wake_ui = Some(state.wake_ui);
        self.restore_composer_if_empty = state.restore_composer_if_empty;
        self.publish_finished_prompt = Some(state.publish_finished_prompt);
        self.managed_executions = state.managed_executions;
        self.register_mcp_catalog_tools();
        super::subagent_host::recover_managed_children_after_parent_open(self).await?;
        super::subagent_host::try_install_subagent_host(self);
        self.bind_subagent_provider();
        Ok(())
    }

    /// Remembers the open session's id for tool attribution.
    ///
    /// [`Self::writable`] is taken out across session I/O awaits, so tool
    /// assembly must not depend on it remaining `Some` for the whole turn.
    pub(crate) fn remember_tool_session_id_from_writable(&self) {
        let id = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|writable| writable.active_id().clone());
        *self.tool_session_id.borrow_mut() = id;
    }

    /// Session id tools attribute work to, even while `writable` is briefly
    /// taken out for an await.
    #[must_use]
    /// The language servers as this turn's step loop uses them, once the
    /// session has an id to remember its reports under.
    pub(crate) fn language_surface(&self) -> Option<trogonai_harness_agent::language_diagnostics::LanguageSurface<'_>> {
        let handle = self.language.as_ref()?;
        Some(trogonai_harness_agent::language_diagnostics::LanguageSurface {
            services: handle.services.as_ref(),
            session: self.tool_session_id()?,
            deadline: handle.deadline,
            workspace_root: trogonai_harness_workspace::WorkspaceRoot::new(&self.workspace_root).ok(),
        })
    }

    pub(crate) fn tool_session_id(&self) -> Option<SessionId> {
        if let Some(id) = self.tool_session_id.borrow().clone() {
            return Some(id);
        }
        self.remember_tool_session_id_from_writable();
        self.tool_session_id.borrow().clone()
    }

    /// Retires this run's MCP runtime.
    pub async fn shutdown(&mut self) {
        self.clear_subagent_provider_binding();
        self.subagent_host = None;
        let mcp = if self.owns_mcp {
            match self.deps.mcp_seams.as_ref() {
                Some(seams) => seams.replace_runtime(&self.mcp, None),
                None => self
                    .mcp
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take(),
            }
        } else {
            None
        };
        if let Some(mut mcp) = mcp {
            mcp.retire(
                &trogonai_harness_mcp::legacy_url_registry::Waiters::default(),
                &self.tracer,
            );
            if let Some(seams) = self.deps.mcp_seams.as_ref() {
                mcp.close(
                    &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
                    trogonai_harness_mcp::streamable_http::PostSeams {
                        http: seams.http.as_ref(),
                        clock: self.clock.as_ref(),
                        timer: self.timer.as_ref(),
                    },
                )
                .await;
            }
        }
        self.cleanup_image_snapshot_temp_dir().await;
    }

    /// Learns what the selected gateway model can see, but only for a prompt
    /// that carries images, so a text prompt never waits on the catalog.
    async fn learn_image_support(&mut self) {
        if self.provider != ProviderId::Gateway {
            return;
        }
        let Ok(credential) = self.provider_credential() else {
            return;
        };
        let access = trogonai_harness_auth::credentials::catalog_access_for_credential_and_account(
            self.credential_source,
            &credential,
            self.gateway_team.as_deref(),
            self.account_id.as_ref().map(|account| account.as_str()),
        );
        let loader = trogonai_harness_gateway::model_catalog::CatalogLoader::new(self.cfg.gateway_provider);
        let request = trogonai_harness_gateway::model_catalog::CatalogRequest {
            access,
            endpoint: self.cfg.gateway_models_path,
            view: trogonai_harness_gateway::model_catalog::CatalogView::Full,
        };
        let mut capabilities = self.catalog_capabilities();
        if capabilities
            .refresh_if_due(&loader, &request, self.clock.as_ref())
            .await
            .is_ok()
        {
            self.capability_resolver = Box::new(capabilities);
        }
    }

    fn catalog_capabilities(&self) -> trogonai_harness_gateway::capability_cache::CatalogCapabilities {
        let capabilities = trogonai_harness_gateway::capability_cache::CatalogCapabilities::new();
        match &self.catalog_journal {
            Some(journal) => capabilities.with_trail(trogonai_harness_gateway::CatalogTrail::new(
                Arc::clone(journal),
                Arc::clone(&self.clock),
            )),
            None => capabilities,
        }
    }

    /// Reads the images the request shows back and fits them to the selected
    /// model, so the request can carry their bytes: the prompt's, and those of
    /// the turns the session resumed with.
    ///
    /// An image the model cannot take is left out of `images` and named in
    /// `prompt`, the way a conversation shows it. An earlier image whose saved
    /// copy no longer matches its record is left without bytes, so a resumed
    /// request still runs; one whose named copy is gone is session damage.
    async fn admit_prompt_images(
        &mut self,
        prompt: &mut String,
        images: &mut Vec<ImageAttachment>,
        earlier: &[trogonai_harness_types::history::HistoryTurn],
    ) -> io::Result<()> {
        let earlier_images = || {
            earlier
                .iter()
                .filter_map(trogonai_harness_types::history::HistoryTurn::user)
                .filter(|user| !user.images.is_empty())
        };
        if images.is_empty() && earlier_images().next().is_none() {
            return Ok(());
        }
        self.learn_image_support().await;
        let model = ModelId::new(self.model.clone()).map_err(io::Error::other)?;
        let limits = trogonai_harness_types::ModelProfile::for_model(&model).image_limits;
        let snapshots = self
            .image_snapshot_storage_dir()
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut held = trogonai_harness_contracts::provider::VerifiedAttachments::none();
        let budget = trogonai_harness_images::CaptureBudget::unbounded();
        for user in earlier_images() {
            let mut shown = [trogonai_harness_types::chat::Message::User {
                content: String::new(),
                images: user.images.clone(),
            }];
            match trogonai_harness_gateway::load_turn_images(&snapshots, &shown, &budget).await {
                Ok(loaded) => held.absorb(loaded.admit(&limits).write_onto(&mut shown)),
                Err(
                    failure @ (trogonai_harness_images::SnapshotFailureError::NotFound
                    | trogonai_harness_images::SnapshotFailureError::Abandoned(_)),
                ) => return Err(io::Error::other(failure.to_string())),
                Err(_) => {}
            }
        }
        if !images.is_empty() {
            let mut shown = [trogonai_harness_types::chat::Message::User {
                content: std::mem::take(prompt),
                images: std::mem::take(images),
            }];
            let loaded = trogonai_harness_gateway::load_turn_images(&snapshots, &shown, &budget)
                .await
                .map_err(|error| io::Error::other(error.to_string()))?;
            held.absorb(loaded.admit(&limits).write_onto(&mut shown));
            let [trogonai_harness_types::chat::Message::User { content, images: kept }] = shown else {
                return Ok(());
            };
            *prompt = content;
            *images = kept;
        }
        *self.admitted_images.borrow_mut() = held;
        Ok(())
    }

    /// Removes the temporary directory this run put image snapshots in when it
    /// had no session directory to put them in.
    async fn cleanup_image_snapshot_temp_dir(&mut self) {
        let Some(path) = self.image_snapshot_temp_dir.take() else {
            return;
        };
        let Some(parent) = self.deps.image_snapshot_private_dir.as_ref() else {
            return;
        };
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        trogonai_harness_images::store::cleanup_snapshot_dir(parent, name, &self.tracer).await;
    }

    /// Whether this run's cancellation flag has been set.
    ///
    /// The equivalent here is `trogonai_harness_agent::worker_runtime::WorkerRuntime::signals`, which already carries the worker's own turn-cancellation flag and needs no change to serve this too.
    pub(crate) fn cancel_requested(&self) -> bool {
        resolve_cancel_requested(
            self.use_process_interrupt_flag,
            self.worker.signals().is_cancel_requested() || self.deps.cancel.is_cancelled(),
        )
    }

    /// Reports [`CancelledError`] once [`Self::cancel_requested`] does.
    pub(crate) fn check_cancellation(&self) -> Result<(), CancelledError> {
        if self.cancel_requested() {
            return Err(CancelledError);
        }
        Ok(())
    }

    /// Whether the process-wide SIGINT/SIGTERM poll specifically has fired for this run, as
    /// opposed to any other source of cancellation.
    pub(crate) fn process_interrupt_requested(&self) -> bool {
        self.use_process_interrupt_flag && headless_interrupt::cancel_requested()
    }

    /// The tool registry this run dispatches calls against.
    pub(crate) fn tool_registry(&self) -> &ToolRegistry {
        &self.deps.tool_registry
    }

    /// The prompt policy this run's turns go out under: the variant the
    /// definition holds for the run's model, else the shared one.
    ///
    /// A model that is no valid id gets the shared policy; the turn itself
    /// reports that id as an error when it builds its route.
    pub(crate) fn turn_prompt_policy(&self) -> trogonai_harness_config::ResolvedPrompt {
        match trogonai_harness_types::ModelId::new(self.model.as_str()) {
            Ok(model) => self.cfg.prompt_policy.for_route(&self.provider, &model),
            Err(_) => self.cfg.prompt_policy.shared().clone(),
        }
    }

    /// The project context a model would see this turn, empty when context gathering is off.
    pub(crate) fn model_visible_project_context(&self) -> &str {
        if !self.context_enabled {
            return "";
        }
        self.context_snapshot.model_visible_text()
    }

    /// Writes to this run's stdout.
    pub(crate) fn write_stdout(&self, text: &str) -> io::Result<()> {
        (self.deps.write_stdout)(text)
    }

    /// Writes to this run's stderr, without ANSI sequences when stderr may not show colours.
    pub(crate) fn write_stderr(&self, text: &str) -> io::Result<()> {
        (self.deps.write_stderr)(&super::presenter::shown_on_stderr(self.stderr_color, text))
    }

    /// Writes one line to this run's stderr.
    pub(crate) fn write_line(&self, text: &str) -> io::Result<()> {
        self.write_stderr(text)?;
        self.write_stderr("\n")
    }

    /// Builds the hook-facing lifecycle context for the current turn. A one-shot ask is scoped `ask`; a live turn of the interactive session is scoped `interactive` in that session, set by `install_live_turn_state` through [`live_scope`]. `WritableSession::active_id` is set once at construction and never changes for that session's lifetime (`trogonai_harness_session::writable`), so whichever method attaches a session to `self.writable` refreshes `self.scope` there instead (ruling 17: `dispatch_attention_required` and its callers need this reachable through `&self`, and `trogonai_harness_agent::lifecycle::LifecycleContext` borrows its `Scope` with a lifetime this struct's own `&self` call cannot manufacture out of a `RefCell` guard). This just borrows the already-current field.
    pub(crate) fn lifecycle_context(&self) -> LifecycleContext<'_> {
        LifecycleContext::new(&self.lifecycle_view, &self.scope)
    }

    /// Registers this run's turn-end and attention-required notification handlers, and the
    /// selected hook component, and readies the channel the notifications report through.
    ///
    /// # Errors
    ///
    /// Returns [`trogonai_harness_contracts::hook::DuplicateHandlerNameError`] when either
    /// handler is already registered.
    pub(crate) fn configure_notifications(
        &mut self,
        turn_end: bool,
        attention_required: bool,
    ) -> Result<(), trogonai_harness_contracts::hook::DuplicateHandlerNameError> {
        let (sender, receiver) = mpsc::sync_channel(NOTIFICATION_QUEUE_CAPACITY);
        self.notification_queue = Some(receiver);

        if turn_end {
            self.lifecycle_runtime
                .register_post_turn_end(Arc::new(notification::TurnEndNotifier::new(sender.clone())))?;
        }
        if attention_required {
            self.lifecycle_runtime
                .register_attention_required(Arc::new(notification::AttentionRequiredNotifier::new(sender)))?;
        }

        crate::hook_component_selection::register(&mut self.lifecycle_runtime)?;

        let runtime = std::mem::replace(
            &mut self.lifecycle_runtime,
            trogonai_harness_tooling::hooks::HookRuntime::new(Arc::clone(&self.tracer)),
        );
        self.lifecycle_view = runtime.freeze();
        Ok(())
    }

    /// Dispatches an attention-required checkpoint for the current turn to every registered handler.
    ///
    /// This runs inside the CLI entry point's own top-level `block_on`, so it
    /// cannot start a nested one of its own (ruling 13); callers await it
    /// instead. Takes `&self` (ruling 17): `ask/agent_deps.rs`'s
    /// `prompt_cli_permission_approval` awaits this from a closure that only
    /// holds a shared borrow of `AskContext`.
    pub(crate) async fn dispatch_attention_required(&self, kind: trogonai_harness_contracts::AttentionKind) {
        let checkpoint = trogonai_harness_agent::lifecycle::AttentionRequiredCheckpoint {
            turn: trogonai_harness_types::TurnId::new(self.active_turn_id),
            kind,
        };
        trogonai_harness_agent::lifecycle::dispatch_attention_required_checkpoint(
            &self.lifecycle_context(),
            checkpoint,
        )
        .await;
        self.drain_notification_queue().await;
    }

    /// Plays every cue a just-dispatched checkpoint queued, in order.
    ///
    /// Callers that dispatch a post-turn-end checkpoint once `run` and
    /// `runPromptInternal` land must call this afterward, the same way
    /// [`Self::dispatch_attention_required`] already does for its own
    /// checkpoint.
    pub(crate) async fn drain_notification_queue(&self) {
        let Some(queue) = &self.notification_queue else {
            return;
        };
        while let Ok(cue) = queue.try_recv() {
            self.play_notification(cue).await;
        }
    }

    /// Plays one notification cue, falling back to the terminal bell.
    ///
    /// This runs inside the CLI entry point's own top-level `block_on`, so it
    /// cannot start a nested one of its own (ruling 13); callers await it
    /// instead.
    pub(crate) async fn play_notification(&self, cue: Cue) {
        let surroundings = trogonai_harness_background::sound::Surroundings {
            bell: &notification::TerminalBell,
            files: &*self.files,
            environment: &*self.environment,
            entropy: &*self.entropy,
            player: &trogonai_harness_host::sound::NoSoundPlayer,
        };
        let mut player = NotificationPlayer::new(surroundings);
        player.play(cue).await;
    }

    /// Takes every tool-call record this turn has appended so far, leaving the list empty behind it.
    pub(crate) fn take_tool_call_records(&self) -> Vec<ToolCallRecord> {
        std::mem::take(&mut self.tool_call_records.borrow_mut())
    }

    /// Keeps the raw text of a completed answer for publishing and the text it was shown as,
    /// forgetting any earlier one.
    pub(crate) fn record_final_source(&self, finished: &trogonai_harness_types::history::FinishedPrompt) {
        let completed =
            finished.terminal_outcome == Some(trogonai_harness_types::lifecycle::TurnPresentationOutcome::Completed);
        let completed_turn = match &finished.turn {
            trogonai_harness_types::history::HistoryTurn::Assistant(turn) if completed => Some(turn),
            _ => None,
        };
        *self.final_output.borrow_mut() = completed_turn.map_or_else(String::new, |turn| {
            let shown = finished.presentation_text.as_deref().unwrap_or(&turn.assistant);
            let normalized = normalize_assistant_text_for_display(shown);
            history_text_for_completed_stream(shown, &normalized).to_owned()
        });
        *self.final_source.borrow_mut() = completed_turn.map(|turn| turn.assistant.clone());
    }

    /// The instructions this run delivered: the opening context, then each
    /// scoped section a tool call brought in, in the order they were committed.
    fn delivered_instruction_stamps(&self) -> Vec<trogonai_harness_types::context_note::ContextSourceStamp> {
        let history = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_history();
        super::loaded_files::delivered_instructions(
            &self.context_snapshot.source_stamps,
            &history,
            self.history_turns_before_run.get(),
        )
    }

    /// Builds the result this invocation reports, taking `tool_call_records` out of `self` in the process.
    pub(crate) fn take_prompt_run_result(&mut self) -> PromptRunResult {
        self.write_shell_snapshot_notice();
        let writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let session_id = writable
            .as_ref()
            .map(|session| session.active_id().to_string())
            .unwrap_or_default();
        let recovery_durable = writable.is_some();
        drop(writable);

        let assistant_output = self.assistant_output.borrow().clone();
        let auth_failure = *self.auth_failure.borrow();
        let recovery = self.last_recovery_status.borrow().clone();
        let tool_calls = self.take_tool_call_records();

        let exit = RunEnding {
            failed: self.failed.get(),
            auth_failed: auth_failure.is_some(),
            error_code: self.typed_error_code.borrow().as_deref(),
            stop: self.stop_reason.get(),
            paused: self.turn_paused.get(),
            provider_failed: self.provider_failed.get(),
        }
        .exit();
        PromptRunResult {
            final_verification: None,
            exit_code: exit.code(),
            assistant_output,
            final_source: self.final_source.borrow().clone(),
            final_output: self.final_output.borrow().clone(),
            interrupted: self.process_interrupt_requested(),
            model: self.model.clone(),
            resolved_provider: self.resolved_provider.borrow().clone(),
            session_id,
            tool_calls,
            step_count: self.step_count.get(),
            error_code: reported_error_code(self.typed_error_code.borrow().clone(), exit),
            auth_failure,
            recovery,
            recovery_durable,
            usage: self.turn_usage.get(),
            model_calls: self.model_call_counter.as_ref().map(|counter| counter.counts()),
            loaded_files: super::loaded_files::loaded_files(
                &self.delivered_instruction_stamps(),
                &self.cfg.skill_load_log.loaded(),
                super::loaded_files::instruction_file_digest,
            ),
        }
    }

    /// Cleans up a session that was opened only to record a fresh login the run never otherwise
    /// wrote to.
    ///
    /// `ctx.subagent_host.?.deinit()` has no Rust equivalent either, since `SubagentHostRuntime` declares no teardown of its own beyond what `Drop` already does when `self.subagent_host` is set to `None`.
    pub(crate) async fn finalize_fresh_auth_session(&mut self, result: &mut PromptRunResult) {
        let history_len = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .history_len();
        // Live interactive turns share `writable` with the TUI composition.
        // Discarding it here leaves the app with no open session and races
        // tool assembly that still expects an id; keep the live session.
        if result.auth_failure.is_none()
            || !self.owns_mcp
            || self.requested_resume.is_some()
            || history_len != 0
            || result.step_count != 0
            || self.store.is_none()
        {
            return;
        }
        let has_recovery_checkpoint = match self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            Some(writable) => writable.state().recovery_checkpoint.is_some(),
            None => return,
        };
        if has_recovery_checkpoint {
            #[expect(
                clippy::expect_used,
                reason = "the session found open above stays in place: nothing between takes it, and the checkpoint clear puts it back"
            )]
            let mut writable = self
                .writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .expect("checked above");
            let now_ms = trogonai_harness_types::UnixMillis::from_system_time(self.clock.now())
                .unwrap_or(trogonai_harness_types::UnixMillis::new(0));
            let outcome = writable
                .append_event(
                    trogonai_harness_session::Event::RecoveryCheckpointCleared,
                    now_ms,
                    &self.session_host(),
                )
                .await;
            *self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            if let Err(error) = outcome {
                self.tracer.log(
                    "ask",
                    &format!("fresh auth session retained because recovery checkpoint clear failed err={error}"),
                );
                return;
            }
        }

        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear_web_fetch_artifacts();
        self.subagent_host = None;

        #[expect(
            clippy::expect_used,
            reason = "the session found open above stays in place: nothing between takes it, and the checkpoint clear puts it back"
        )]
        let loaded = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("checked above");
        *self.tool_session_id.borrow_mut() = None;
        let discard_pristine_session = Rc::clone(&self.deps.discard_pristine_session);
        let disposition = discard_pristine_session(self, loaded).await;
        if disposition != PristineDiscardDisposition::Discarded {
            return;
        }
        result.session_id.clear();
    }
}

/// Resolves which flag [`AskContext::cancel_requested`] reads: the
/// process-wide SIGINT/SIGTERM poll when a run installed it, or the worker's
/// own cancellation flag otherwise. Split out of the method so it is testable
/// without building a full `AskContext`.
fn resolve_cancel_requested(use_process_interrupt_flag: bool, worker_cancel_requested: bool) -> bool {
    if use_process_interrupt_flag {
        headless_interrupt::cancel_requested()
    } else {
        worker_cancel_requested
    }
}

fn select_output_mode(quiet: bool, json: bool, stdout_is_tty: bool, no_color: bool) -> OutputMode {
    if json {
        return OutputMode::Json;
    }
    if quiet {
        return OutputMode::Quiet;
    }
    if !stdout_is_tty {
        return OutputMode::Raw;
    }
    if no_color {
        OutputMode::TerminalNoColor
    } else {
        OutputMode::Terminal
    }
}

/// What an MCP elicitation prompt may ask for over this run's presentation. A run that cannot
/// show a terminal, or is missing either end of the interactive pair, claims no capability at
/// all rather than half of one.
fn ask_elicitation_capabilities(
    output_mode: OutputMode,
    stdin_is_tty: bool,
    stderr_is_tty: bool,
) -> McpElicitationCapabilities {
    if !output_mode.is_terminal() || !stdin_is_tty || !stderr_is_tty {
        return McpElicitationCapabilities::default();
    }
    McpElicitationCapabilities { form: true, url: true }
}

/// A headless run's SIGINT/SIGTERM poll saw one arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the run was cancelled by a signal")]
pub(crate) struct CancelledError;

/// Reports [`CancelledError`] once a SIGINT/SIGTERM has arrived for a run that installed the headless interrupt poll.
fn check_headless_cancellation(install_headless_interrupt: bool) -> Result<(), CancelledError> {
    if install_headless_interrupt && headless_interrupt::cancel_requested() {
        return Err(CancelledError);
    }
    Ok(())
}

/// Writes one `usage: trogonai-agent <usage>` line to stderr.
fn write_ask_usage(write_stderr: &WriteFn, usage: &str) -> io::Result<()> {
    write_stderr("usage: trogonai-agent ")?;
    write_stderr(usage)?;
    write_stderr("\n")
}

fn launch_route(modifiers: &crate::surface::parse::LaunchModifiers) -> RunRoute {
    let mut route = RunRoute::saved();
    if let Some(provider) = modifiers.provider_override {
        route = route.on_provider(provider);
    }
    if let Some(model) = modifiers
        .model_override
        .as_deref()
        .and_then(|model| trogonai_harness_types::ModelId::new(model).ok())
    {
        route = route.with_model(model);
    }
    route
}

/// Runs one `trogonai-agent ask` invocation from raw arguments.
pub(crate) fn run(
    args: &[String],
    cfg: Config<'_, NativeHttpTransport>,
    context_registry: ContextRegistry,
    mut tool_registry: ToolRegistry,
    subagent_provider: Option<Arc<super::subagent_provider::AskSubagentProvider<NativeHttpTransport>>>,
    model_call: Option<trogonai_harness_agent::model_call_plugin::ModelCallPlugin>,
) -> io::Result<u8> {
    let mut route = launch_route(&cfg.run_modifiers);
    let command_route = options::run_route(args);
    if let Some(provider) = command_route.provider() {
        route = route.on_provider(provider);
    }
    if let Some(model) = command_route.model() {
        route = route.with_model(model.clone());
    }
    let startup = load_startup_from_process(&cfg, &route)?;
    if let Some(provider) = subagent_provider.as_ref() {
        super::subagent_registry::register_native_subagent_tool(
            &mut tool_registry,
            Arc::clone(provider),
            startup.subagent_worktrees,
        );
    }
    let mut deps = build_native_run_deps(
        context_registry,
        tool_registry,
        cfg.load_mcp_runtime.clone(),
        startup,
        true,
        subagent_provider,
    )?;
    if let Some(plugin) = model_call {
        let hook = plugin.clone().hook(None);
        deps.process_queued_prompt = Rc::new(move |ctx, semantic, lifecycle, config, queued| {
            *ctx.model_call_plugin.borrow_mut() = Some(plugin.clone());
            Box::pin(crate::ask::agent_deps::process_queued_prompt_with_model_call(
                ctx,
                semantic,
                lifecycle,
                config,
                queued,
                Some(Arc::clone(&hook)),
            ))
        });
    }
    let code = run_with_deps(args, cfg, deps);
    crate::lsp_component_selection::shutdown_session();
    headless_interrupt::redeliver_caught_signal();
    code
}

/// Runs one prompt directly, writing output in raw mode.
pub(crate) fn run_prompt(
    prompt: &str,
    auto_permission: bool,
    cfg: Config<'_, NativeHttpTransport>,
    context_registry: ContextRegistry,
    tool_registry: ToolRegistry,
) -> io::Result<u8> {
    let result = run_prompt_common(
        prompt,
        auto_permission,
        cfg,
        context_registry,
        tool_registry,
        OutputMode::Raw,
    )?;
    Ok(result.exit_code)
}

/// Runs one interactive queued prompt through the production ask composer
/// while retaining the application's live session, writable, and MCP runtime.
///
/// `startup` must already be loaded by the interactive composition: reloading
/// it here (especially credential refresh) was the multi-second silent stall
/// after Enter.
#[allow(clippy::too_many_arguments)]
pub fn run_prompt_live(
    queued: &QueuedPrompt,
    cfg: Config<'_, NativeHttpTransport>,
    context_registry: ContextRegistry,
    tool_registry: ToolRegistry,
    live: LiveTurnState,
    startup: StartupState,
    subagent_provider: Arc<super::subagent_provider::AskSubagentProvider<NativeHttpTransport>>,
) -> io::Result<PromptRunResult> {
    let mut deps = build_native_run_deps(
        context_registry,
        tool_registry,
        cfg.load_mcp_runtime.clone(),
        startup,
        false,
        Some(subagent_provider),
    )?;
    deps.write_stdout = Arc::clone(&live.write_output);
    deps.write_stderr = Arc::clone(&live.write_output);
    // Prefer the interactive composition's cancel token so Ctrl-C aborts the
    // HTTP stream mid-turn rather than a token nobody else holds.
    deps.cancel = live.cancel.clone();
    deps.tracer = Arc::clone(&live.tracer);
    run_prompt_internal_with_live_state(
        &queued.prompt,
        Some(queued.permission.mode),
        cfg,
        live_run_options(queued, deps),
        None,
        Some(live),
    )
}

/// How a live turn runs the prompt an interactive worker queued.
///
/// A prompt queued to continue a recovery checkpoint resumes it. Run as a
/// new prompt, it would instead record the turn it was meant to continue as
/// superseded and then ask the same thing again.
fn live_run_options<T: HttpTransport + Clone + 'static>(queued: &QueuedPrompt, deps: RunDeps<T>) -> RunOptions<T> {
    RunOptions {
        offered_tools: offered_tools::OfferedTools::Every,
        provider_override: None,
        run_settings: trogonai_harness_config::settings_registry::RunSettings::default(),
        service_tier_override: None,
        output_mode: OutputMode::Raw,
        images: queued.images.clone(),
        command_timeout_ms: None,
        save_session: true,
        no_skills: false,
        resume_target: None,
        color_enabled: true,
        continue_recovery: queued.recovery.is_some(),
        recovery_source_already_presented: queued
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.source_already_presented),
        model_override: None,
        effort_override: None,
        fast_override: None,
        provider_routing: trogonai_harness_types::ProviderRoutingOverride::default(),
        prompt_permissions: false,
        permission_rules: Vec::new(),
        contract: None,
        time_limit: None,
        deps,
    }
}

/// Runs one prompt directly and returns the full captured result.
pub(crate) fn run_prompt_capture(
    prompt: &str,
    auto_permission: bool,
    cfg: Config<'_, NativeHttpTransport>,
    context_registry: ContextRegistry,
    tool_registry: ToolRegistry,
) -> io::Result<PromptRunResult> {
    run_prompt_common(
        prompt,
        auto_permission,
        cfg,
        context_registry,
        tool_registry,
        OutputMode::Json,
    )
}

/// Runs `trogonai-agent ask` with explicit host seams.
pub(crate) fn run_with_deps<T: HttpTransport + Clone + 'static>(
    args: &[String],
    cfg: Config<'_, T>,
    mut deps: RunDeps<T>,
) -> io::Result<u8> {
    let interrupt_scope = headless_interrupt::Scope::install(deps.install_headless_interrupt)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let _interrupt_forwarder = interrupt_scope.forward_to(deps.cancel.clone());

    let mut parsed = match options::parse_options_with_stdin(args, deps.stdin_source.clone()) {
        Ok(options) => options,
        Err(refused) => return handle_options_error(refused, cfg.command_usage, &deps),
    };

    if matches!(parsed.offered_tools, offered_tools::OfferedTools::Only(_)) {
        // A closed registry cannot include tools discovered after startup.
        deps.load_mcp_runtime = Arc::new(|_| Ok(None));
        deps.tool_home = None;
    }
    parsed.no_color |= deps.environment.var("NO_COLOR").is_some_and(|value| !value.is_empty());
    if interrupt_scope.requested() {
        return Ok(interrupt_scope.exit_code());
    }

    if !parsed.image_paths.is_empty() {
        let workspace_root = std::env::current_dir()?;
        if !futures_executor::block_on(preflight_ask_images(workspace_root.as_path(), &mut parsed, &deps))? {
            return Ok(1);
        }
    }

    if interrupt_scope.requested() {
        return Ok(interrupt_scope.exit_code());
    }

    let output_mode = if parsed.stream_events {
        OutputMode::StreamJson
    } else {
        select_output_mode(
            parsed.quiet,
            parsed.json_output,
            (deps.stdout_is_tty)(),
            parsed.no_color,
        )
    };
    let write_stdout = Arc::clone(&deps.write_stdout);
    let write_stderr = Arc::clone(&deps.write_stderr);
    let json_output = parsed.json_output;
    let stream_events = parsed.stream_events;
    let mut deadline = parsed
        .max_duration
        .map(|limit| run_deadline::RunDeadline::arm(limit, deps.cancel.clone()));

    let contract = match parsed.contract_path.as_deref().map(read_contract_file).transpose() {
        Ok(contract) => contract,
        Err(refusal) => {
            return report_contract_refusal(&refusal, json_output, stream_events, &write_stdout, &write_stderr);
        }
    };
    if contract.is_some() && !crate::contract_checker_selection::available() {
        return report_contract_refusal(
            &ContractRefusal {
                name: CONTRACT_CHECKER_UNAVAILABLE,
                detail: crate::contract_checker_selection::NO_CHECKER.to_owned(),
            },
            json_output,
            stream_events,
            &write_stdout,
            &write_stderr,
        );
    }

    let raw_stdout_failed = Arc::new(AtomicBool::new(false));
    if output_mode == OutputMode::Raw {
        let failed = Arc::clone(&raw_stdout_failed);
        let write = Arc::clone(&write_stdout);
        deps.write_stdout = Arc::new(move |text| {
            let result = write(text);
            if result.is_err() {
                failed.store(true, Ordering::Relaxed);
            }
            result
        });
    }
    let run_options = RunOptions {
        offered_tools: parsed.offered_tools,
        provider_override: parsed.provider_override,
        run_settings: parsed.run_settings,
        output_mode,
        images: parsed.images,
        command_timeout_ms: parsed.timeout_ms,
        save_session: !parsed.no_save,
        no_skills: parsed.no_skills,
        resume_target: parsed.resume_target,
        color_enabled: !parsed.no_color,
        continue_recovery: parsed.continue_recovery,
        recovery_source_already_presented: false,
        model_override: parsed.model_override,
        effort_override: parsed.effort_override,
        fast_override: parsed.fast_override,
        service_tier_override: parsed.service_tier_override,
        provider_routing: parsed.provider_routing,
        prompt_permissions: parsed.prompt_permissions,
        permission_rules: parsed.permission_rules,
        contract,
        time_limit: deadline.as_ref().and_then(run_deadline::RunDeadline::time_limit),
        deps,
    };

    let outcome = run_prompt_internal(
        &parsed.prompt,
        parsed.permission_override,
        cfg,
        run_options,
        parsed.system_prompt_override,
    );
    let timed_out = deadline.as_mut().is_some_and(run_deadline::RunDeadline::disarm);
    if timed_out && !interrupt_scope.requested() {
        return finish_timed_out_run(outcome, json_output, stream_events, &write_stdout, &write_stderr);
    }
    match outcome {
        Ok(result) => {
            if result.interrupted || interrupt_scope.requested() {
                return Ok(interrupt_scope.exit_code());
            }
            if json_output {
                let json = if stream_events {
                    crate::ask::bridge::render_stream_result_line(&result)
                } else {
                    crate::ask::bridge::render_final_json_result(&result)
                };
                if interrupt_scope.requested() {
                    return Ok(interrupt_scope.exit_code());
                }
                write_stdout(&json)?;
            }
            if interrupt_scope.requested() {
                return Ok(interrupt_scope.exit_code());
            }
            if result.exit_code == 0 && raw_stdout_failed.load(Ordering::Relaxed) {
                return Err(io::Error::other("failed to write complete stdout"));
            }
            Ok(result.exit_code)
        }
        Err(error) => {
            if interrupt_scope.requested() {
                return Ok(interrupt_scope.exit_code());
            }
            let name = error.to_string();
            let exit = AskExit::for_error_name(&name);
            #[cfg_attr(
                dylint_lib = "trogon_dylint_lints",
                expect(
                    error_string_comparison,
                    reason = "the prompt seam hands this refusal back boxed, named only by the display text `external_prompt_error_name` writes, so there is no typed value to compare"
                )
            )]
            let one_off_refused = name == ONE_OFF_SESSION_NOT_RESUMABLE;
            if one_off_refused && !json_output {
                write_stderr(
                    "trogonai-agent ask: one-off child sessions cannot accept additional prompts; create a \
                     persistent child to continue the conversation\n",
                )?;
                return Ok(1);
            }
            if json_output {
                write_stdout(&crate::ask::bridge::render_error_result(
                    &name,
                    stream_events,
                    exit.code(),
                ))?;
                return Ok(exit.code());
            }
            if let Some(notice) = ask_error_notice(&name) {
                write_stderr("trogonai-agent ask: ")?;
                write_stderr(notice)?;
                write_stderr("\n")?;
                return Ok(exit.code());
            }
            Err(error)
        }
    }
}

/// Reports a run `--max-duration` cut short, whichever way it unwound.
///
/// Cancelling the run's token makes it end either with the result of a
/// turn that stopped early or with the cancellation as an error; both are
/// the same timeout to whoever started it, so both end in
/// [`AskExit::TimedOut`] and a JSON run still gets its one result line.
fn finish_timed_out_run(
    outcome: io::Result<PromptRunResult>,
    json_output: bool,
    stream_events: bool,
    write_stdout: &WriteFn,
    write_stderr: &WriteFn,
) -> io::Result<u8> {
    const TIMED_OUT: &str = "TimedOut";
    let exit = AskExit::TimedOut.code();
    if json_output {
        let line = match outcome {
            Ok(mut result) => {
                result.exit_code = exit;
                result.final_verification = None;
                result.error_code = Some(TIMED_OUT.to_owned());
                if stream_events {
                    crate::ask::bridge::render_stream_result_line(&result)
                } else {
                    crate::ask::bridge::render_final_json_result(&result)
                }
            }
            Err(_) => crate::ask::bridge::render_error_result(TIMED_OUT, stream_events, exit),
        };
        write_stdout(&line)?;
    } else {
        write_stderr("trogonai-agent ask: the run took longer than --max-duration and was stopped\n")?;
    }
    Ok(exit)
}

fn run_prompt_common(
    prompt: &str,
    auto_permission: bool,
    cfg: Config<'_, NativeHttpTransport>,
    context_registry: ContextRegistry,
    mut tool_registry: ToolRegistry,
    output_mode: OutputMode,
) -> io::Result<PromptRunResult> {
    let startup = load_startup_from_process(&cfg, &launch_route(&cfg.run_modifiers))?;
    let provider = super::subagent_provider::AskSubagentProvider::new();
    super::subagent_registry::register_native_subagent_tool(
        &mut tool_registry,
        Arc::clone(&provider),
        startup.subagent_worktrees,
    );
    let deps = build_native_run_deps(
        context_registry,
        tool_registry,
        cfg.load_mcp_runtime.clone(),
        startup,
        false,
        Some(provider),
    )?;
    let run_options = RunOptions {
        offered_tools: offered_tools::OfferedTools::Every,
        provider_override: None,
        run_settings: trogonai_harness_config::settings_registry::RunSettings::default(),
        service_tier_override: None,
        output_mode,
        images: Vec::new(),
        command_timeout_ms: None,
        save_session: true,
        no_skills: false,
        resume_target: None,
        color_enabled: true,
        continue_recovery: false,
        recovery_source_already_presented: false,
        model_override: None,
        effort_override: None,
        fast_override: None,
        provider_routing: trogonai_harness_types::ProviderRoutingOverride::default(),
        prompt_permissions: false,
        permission_rules: Vec::new(),
        contract: None,
        time_limit: None,
        deps,
    };

    run_prompt_internal(
        prompt,
        auto_permission.then_some(PermissionMode::Auto),
        cfg,
        run_options,
        None,
    )
}

fn load_startup_from_process<T: HttpTransport + Clone + 'static>(
    cfg: &Config<'_, T>,
    run: &RunRoute,
) -> io::Result<StartupState> {
    let files: Arc<dyn trogonai_harness_host::fs::FileSystem> = Arc::new(NativeFileSystem::new());
    let environment = ProcessEnvironment;
    let workspace_root = std::env::current_dir()?;
    let paths =
        ConfigPaths::discover(&environment, &workspace_root).map_err(|error| io::Error::other(error.to_string()))?;
    let profile = match paths.profile() {
        Some(selected) => {
            let actual_home = trogonai_harness_host::profile_home(&environment);
            let parent = trogonai_harness_host_native::open_profile_parent(
                selected,
                actual_home.as_ref().map(trogonai_harness_host::HomeDirectory::as_path),
                false,
            )
            .map_err(|error| io::Error::other(error.to_string()))?;
            let entropy = SystemEntropy::open()?;
            let host = trogonai_harness_config::StoreHost::new(
                Arc::new(SystemClock::new()),
                Arc::new(BlockingTimer),
                Arc::new(entropy),
            );
            Some(match parent {
                Some(parent) => futures_executor::block_on(trogonai_harness_config::Store::from_profile(
                    parent.as_ref(),
                    selected,
                    trogonai_harness_config::OpenMode::ReadOnly,
                    host,
                ))
                .map_err(|error| io::Error::other(error.to_string()))?,
                None => trogonai_harness_config::Store::read_only_absent(selected.root(), host),
            })
        }
        None => None,
    };

    load_startup_state_default(
        &paths,
        profile.as_ref(),
        files,
        &environment,
        cfg.default_model,
        cfg.default_agent_step_limit,
        cfg.credential_resolver,
        run,
    )
    .map_err(|error| io::Error::other(error.to_string()))
}

fn build_native_run_deps(
    context_registry: ContextRegistry,
    tool_registry: ToolRegistry,
    load_mcp_runtime: LoadMcpRuntimeFn,
    startup: StartupState,
    install_headless_interrupt: bool,
    subagent_provider: Option<Arc<super::subagent_provider::AskSubagentProvider<NativeHttpTransport>>>,
) -> io::Result<RunDeps<NativeHttpTransport>> {
    let files: Arc<dyn trogonai_harness_host::fs::FileSystem> = Arc::new(NativeFileSystem::new());
    let environment: Arc<dyn trogonai_harness_host::env::Environment> = Arc::new(ProcessEnvironment);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let timer: Arc<dyn Timer> = Arc::new(BlockingTimer);
    let entropy: Arc<dyn Entropy> =
        Arc::new(SystemEntropy::open().map_err(|error| io::Error::other(error.to_string()))?);
    let execution =
        crate::execution_backend::compose(environment.as_ref(), startup.workspace_root.as_path(), entropy.as_ref())?;
    let (tool_registry, load_mcp_runtime, subagent_provider) = if execution.isolated {
        (ToolRegistry::new(), Arc::new(|_| Ok(None)) as LoadMcpRuntimeFn, None)
    } else {
        (tool_registry, load_mcp_runtime, subagent_provider)
    };
    let cancel = trogonai_harness_host::cancel::CancelToken::new();
    // The loop's own events go to the same trace the host's do, read from the same directory.
    let working_directory = std::env::current_dir()?;
    let tracer = Arc::new(crate::entry::configured_tracer(
        Arc::clone(&clock),
        environment.as_ref(),
        &working_directory,
    ));
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the rebound components are cached per root on the session thread, and their tools are not `Send`"
    )]
    let workspace_tools: Arc<dyn trogonai_harness_agent::workspace_tools::WorkspaceTools> = Arc::new(
        crate::tool_component_selection::ComponentWorkspaceTools::new(Arc::clone(&clock), Arc::clone(&tracer)),
    );

    let startup_for_loader = startup.clone();
    let startup_for_auth_loader = startup.clone();
    let load_startup_state: LoadStartupStateFn =
        Rc::new(move |_default_model, _step_limit, _run| Ok(startup_for_loader.clone()));
    let load_startup_state_with_auth_mode: LoadStartupStateWithAuthModeFn =
        Rc::new(move |_default_model, _step_limit, _run| Ok(startup_for_auth_loader.clone()));

    let skills_environment = Arc::clone(&environment);
    let skills_files = Arc::clone(&files);
    let load_skills: LoadSkillsFn = Rc::new(move |workspace_root, authorities| {
        let environment = Arc::clone(&skills_environment);
        let files = Arc::clone(&skills_files);
        let root = workspace_root.to_path_buf();
        let authorities = authorities.clone();
        Box::pin(async move {
            load_skills(
                environment.as_ref(),
                SkillHost::new(files.as_ref(), Some(&NativeDirectoryTree::new())),
                &root,
                &trogonai_harness_skills::ROOT_POLICY,
                &authorities,
            )
            .await
        })
    });

    let process_queued_prompt: ProcessQueuedPromptFn<NativeHttpTransport> =
        Rc::new(move |ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });

    let tool_home = trogonai_harness_host::profile_home(environment.as_ref())
        .map(trogonai_harness_host::HomeDirectory::into_path_buf);
    let selected = trogonai_harness_host::selected_profile(environment.as_ref())
        .map_err(|error| io::Error::other(error.to_string()))?;
    let home = selected
        .as_ref()
        .and_then(|profile| profile.root().parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    // The opened directory travels with the profile it was opened for.
    let profile_dir = match selected.as_ref() {
        Some(profile) => trogonai_harness_host_native::open_profile_parent(profile, tool_home.as_deref(), true)
            .map_err(|error| io::Error::other(error.to_string()))?
            .map(|handle| (handle, profile)),
        None => None,
    };
    let home_dir = profile_dir.as_ref().map(|(handle, _)| Arc::clone(handle));
    let image_snapshot_private_dir = home_dir.clone();
    let usage_ledger = profile_dir
        .as_ref()
        .map(
            |(handle, profile)| -> io::Result<Arc<dyn trogonai_harness_usage::local::Ledger>> {
                let store = trogonai_harness_host::PrivateStore::new(Arc::clone(handle))
                    .with_profile(profile)
                    .map_err(|error| io::Error::other(error.to_string()))?;
                Ok(Arc::new(trogonai_harness_usage_ledger::local::SignInLedger::new(
                    store,
                    Arc::clone(&clock),
                    Arc::clone(&timer),
                    Arc::clone(&entropy),
                )))
            },
        )
        .transpose()?;
    let http: Arc<dyn trogonai_harness_host::HttpTransport> = Arc::new(NativeHttpTransport::new());
    let secrets: Arc<dyn trogonai_harness_host::SecretStore> = Arc::new(trogonai_harness_host::NoSecretStore);
    let mcp_seams = profile_dir
        .as_ref()
        .map(|(handle, profile)| -> io::Result<_> {
            let profile_directory = profile
                .root()
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| trogonai_harness_host::LeafName::new(name).ok())
                .ok_or_else(|| io::Error::other("the selected profile directory has no usable name"))?;
            Ok(Rc::new(
                AskMcpSeams::new(
                    Arc::clone(handle),
                    Arc::clone(&http),
                    Arc::clone(&secrets),
                    Arc::clone(&clock),
                    Arc::clone(&timer),
                    Arc::clone(&entropy),
                    crate::entry::Build::current().version,
                )
                .with_profile_directory(profile_directory),
            ))
        })
        .transpose()?;
    let store_host = trogonai_harness_config::settings_store::StoreHost::new(
        Arc::clone(&clock),
        Arc::clone(&timer),
        Arc::clone(&entropy),
    );
    let settings_store = profile_dir
        .as_ref()
        .and_then(|(handle, profile)| {
            futures_executor::block_on(trogonai_harness_config::settings_store::Store::from_profile(
                handle.as_ref(),
                profile,
                trogonai_harness_config::OpenMode::Writable,
                store_host,
            ))
            .ok()
        })
        .map(|store| Rc::new(RefCell::new(store)));

    let stdin_reader: Rc<RefCell<Box<dyn StandardInput>>> = Rc::new(RefCell::new(Box::new(NativeAskInput::default())));
    let permission_input = Rc::clone(&stdin_reader);
    let read_permission_approval: ReadPermissionApprovalFn = Rc::new(move || {
        let input = Rc::clone(&permission_input);
        Box::pin(async move { real_read_permission_approval(input.as_ref()).await })
    });
    Ok(RunDeps {
        write_stdout: Arc::new(|text| {
            let mut out = io::stdout().lock();
            out.write_all(text.as_bytes())?;
            out.flush()
        }),
        write_stderr: Arc::new(crate::surface::run::write_real_stderr),
        write_permission_prompt: Rc::new(real_write_permission_prompt),
        read_permission_approval,
        stdin_is_tty: Rc::new(real_stdin_is_tty),
        stdout_is_tty: Rc::new(real_stdout_is_tty),
        stderr_is_tty: Rc::new(real_stderr_is_tty),
        load_startup_state,
        load_startup_state_with_auth_mode,
        initialize_session_stores: Rc::new(|ctx| Box::pin(ctx.initialize_session_stores())),
        load_skills,
        tool_registry,
        context_registry,
        process_queued_prompt,
        persist_yolo_acknowledgment: {
            let settings_store = settings_store.clone();
            Rc::new(move || persist_yolo_acknowledgment_default(settings_store.clone()))
        },
        discard_pristine_session: Rc::new(|ctx, session| discard_pristine_session_default(ctx, session)),
        load_mcp_runtime,
        clock: Arc::clone(&clock),
        timer: Arc::clone(&timer),
        entropy: Arc::clone(&entropy),
        stdin_reader,
        image_snapshot_private_dir,
        install_headless_interrupt,
        stdin_source: StdinSource::Real,
        tracer,
        cancel: cancel.clone(),
        files: Arc::clone(&files),
        environment: Arc::clone(&environment),
        settings_store,
        host: trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::current(),
            clock,
            files,
            http,
            secrets,
            Arc::new(trogonai_harness_host::LauncherUrlOpener::for_current_target(Arc::new(
                trogonai_harness_host_native::NativeProcessSpawn::new(),
            ))),
        )
        .with_process(execution.process)
        .with_directories(Arc::new(NativeDirectoryTree::new()))
        .with_optional_profile(selected.clone())
        .with_optional_script_sandbox(crate::script_sandbox_selection::selected())
        .build(),
        pipeline_spawn: Some(execution.pipeline),
        home,
        home_dir,
        usage_ledger,
        mcp_seams,
        tool_home,
        subagent_provider,
        workspace_tools: Some(workspace_tools),
    })
}

fn handle_options_error<T: HttpTransport + Clone + 'static>(
    refused: options::RefusedAskOptions,
    command_usage: &str,
    deps: &RunDeps<T>,
) -> io::Result<u8> {
    let options::RefusedAskOptions { error, json_format } = refused;
    let json_output = json_format.is_some();
    let error_name = error.to_string();
    let json_name = match &error {
        options::AskOptionsError::NoSaveResumeConflict => "InvalidAskArgs",
        _ => error_name.as_str(),
    };

    if json_output {
        (deps.write_stdout)(&crate::ask::bridge::render_error_result(
            json_name,
            json_format == Some(options::OutputFormat::StreamJson),
            AskExit::Usage.code(),
        ))?;
        return Ok(AskExit::Usage.code());
    }

    match error {
        options::AskOptionsError::MissingPrompt => {
            (deps.write_stderr)("trogonai-agent ask: missing prompt\n")?;
            write_ask_usage(&deps.write_stderr, command_usage)?;
        }
        options::AskOptionsError::NoSaveResumeConflict => {
            (deps.write_stderr)("trogonai-agent ask: --no-save cannot be used with --resume or --resume-id\n")?;
            write_ask_usage(&deps.write_stderr, command_usage)?;
        }
        options::AskOptionsError::PromptResourceLimitExceeded => {
            (deps.write_stderr)("trogonai-agent ask: prompt exceeds the local input safety limit\n")?;
        }
        options::AskOptionsError::PromptInputReadFailed => {
            (deps.write_stderr)("trogonai-agent ask: failed to read prompt from stdin\n")?;
        }
        options::AskOptionsError::InvalidAskArgs(message) | options::AskOptionsError::MissingFlagValue(message) => {
            (deps.write_stderr)(&format!("trogonai-agent ask: {message}\n"))?;
            write_ask_usage(&deps.write_stderr, command_usage)?;
        }
        options::AskOptionsError::InvalidPromptText => {
            (deps.write_stderr)("trogonai-agent ask: prompt must be valid UTF-8 and contain no NUL bytes\n")?;
        }
        options::AskOptionsError::PermissionsFileReadFailed => {
            (deps.write_stderr)(
                "trogonai-agent ask: failed to read --permissions-file (missing, unreadable, or over 1 MiB)\n",
            )?;
        }
        options::AskOptionsError::InvalidPermissionsFile => {
            (deps.write_stderr)(
                "trogonai-agent ask: --permissions-file must hold a settings `permission` value: an action, or rules by permission and pattern\n",
            )?;
        }
    }
    Ok(AskExit::Usage.code())
}

/// Runs one headless prompt end to end.
fn run_prompt_internal<T: HttpTransport + Clone + 'static>(
    prompt: &str,
    permission_override: Option<PermissionMode>,
    cfg: Config<'_, T>,
    options: RunOptions<T>,
    system_prompt_override: Option<String>,
) -> io::Result<PromptRunResult> {
    run_prompt_internal_with_live_state(prompt, permission_override, cfg, options, system_prompt_override, None)
}

fn run_prompt_internal_with_live_state<T: HttpTransport + Clone + 'static>(
    prompt: &str,
    permission_override: Option<PermissionMode>,
    mut cfg: Config<'_, T>,
    mut options: RunOptions<T>,
    system_prompt_override: Option<String>,
    live: Option<LiveTurnState>,
) -> io::Result<PromptRunResult> {
    futures_executor::block_on(async move {
        let mut owned_prompt = prompt.to_owned();

        check_headless_cancellation(options.deps.install_headless_interrupt)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut run_route = launch_route(&cfg.run_modifiers);
        if let Some(provider) = options.provider_override {
            run_route = run_route.on_provider(provider);
        }
        if let Some(model) = options
            .model_override
            .as_deref()
            .and_then(|model| trogonai_harness_types::ModelId::new(model).ok())
        {
            run_route = run_route.with_model(model);
        }
        let mut startup =
            (options.deps.load_startup_state)(cfg.default_model, cfg.default_agent_step_limit, &run_route)
                .map_err(|error| io::Error::other(error.to_string()))?;
        check_headless_cancellation(options.deps.install_headless_interrupt)
            .map_err(|error| io::Error::other(error.to_string()))?;

        for overrides in [&cfg.run_modifiers.run_settings, &options.run_settings] {
            let preferences = overrides
                .settings()
                .map_err(|error| io::Error::other(error.to_string()))?;
            trogonai_harness_agent::startup_state::apply_run_settings(
                &mut startup,
                &preferences,
                options.deps.environment.as_ref(),
            );
        }
        for overrides in [&cfg.run_modifiers.run_settings, &options.run_settings] {
            if let Some(value) = overrides
                .settings()
                .map_err(|error| io::Error::other(error.to_string()))?
                .session_titles
            {
                cfg.session_title_generation = value;
            }
        }
        let permission_override = permission_override.or(cfg.run_modifiers.permission_override);
        options.effort_override = options.effort_override.or(cfg.run_modifiers.effort_override.clone());
        options.fast_override = options.fast_override.or(cfg.run_modifiers.fast_override);
        options.service_tier_override = options
            .service_tier_override
            .or(cfg.run_modifiers.service_tier_override);
        let identities = DirectoryIdentities::new(options.deps.files.clone());
        startup
            .apply_workspace_launch(
                &identities,
                &cfg.additional_directories,
                cfg.saved_directories_suppressed,
            )
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        check_headless_cancellation(options.deps.install_headless_interrupt)
            .map_err(|error| io::Error::other(error.to_string()))?;

        let mut permission_mode = startup.permission_mode;
        if let Some(explicit) = permission_override {
            permission_mode = explicit;
        }
        if permission_mode == PermissionMode::Yolo && !startup.yolo_acknowledged {
            emit_headless_yolo_warning(
                options.color_enabled,
                (options.deps.stderr_is_tty)(),
                &options.deps.write_stderr,
                &options.deps.persist_yolo_acknowledgment,
            )
            .await?;
        }
        for diagnostic in &startup.config_diagnostics {
            if !diagnostic.reports_at_startup() {
                continue;
            }
            let mut line = format!(
                "trogonai-agent ask: config {}: {}",
                diagnostic.layer().label(),
                diagnostic.cause().label()
            );
            diagnostic.write_metadata(&mut line);
            line.push('\n');
            (options.deps.write_stderr)(&line)?;
        }

        if !options.continue_recovery && startup.credential.is_none() {
            return missing_credential_result(
                &options.deps.write_stderr,
                startup.active_provider,
                &startup.configured_providers,
            );
        }

        let workspace_root = startup.workspace_root.as_path().to_path_buf();
        let startup_workspace = startup.workspace_root.clone();

        let mut ctx = AskContext::new(cfg, options.deps, workspace_root);
        ctx.no_skills = options.no_skills;
        let language_roots: Vec<PathBuf> = startup
            .workspace_access
            .scope(startup_workspace.clone())
            .roots()
            .iter()
            .map(|root| root.as_path().to_path_buf())
            .collect();
        let write_stderr = Arc::clone(&ctx.deps.write_stderr);
        ctx.language = crate::lsp_component_selection::session(
            startup.language_servers.as_ref(),
            startup.language_server_timings,
            &language_roots,
            ctx.deps.environment.as_ref(),
            |notice| {
                let _ = write_stderr(&format!("trogonai-agent: {notice}\n"));
            },
        );
        ctx.stderr_color = live.is_some() || (options.color_enabled && (ctx.deps.stderr_is_tty)());
        if let Some(live) = live {
            ctx.install_live_turn_state(live, &startup).await?;
        }
        ctx.use_process_interrupt_flag = ctx.deps.install_headless_interrupt;
        ctx.workspace_access = startup.workspace_access.clone();
        ctx.output_mode = options.output_mode;
        if ctx.output_mode.is_terminal() {
            ctx.presenter = Some(Box::new(super::presenter::RawPresenter::for_run(
                Arc::clone(&ctx.deps.write_stdout),
                Arc::clone(&ctx.deps.write_stderr),
                ctx.stderr_color,
            )));
        }
        ctx.prompt_permissions = options.prompt_permissions;
        // A headless run has no `/trace` journal, so it counts its model calls for the
        // result line instead. An interactive turn already journals into the session.
        if ctx.network_journal.is_none() {
            let counter = Arc::new(super::model_call_counter::ModelCallCounter::default());
            ctx.network_journal = Some(counter.clone());
            ctx.model_call_counter = Some(counter);
        }
        ctx.contract_requested = options.contract.is_some() || options.resume_target.is_some();
        ctx.mcp_elicitation_capabilities = ask_elicitation_capabilities(
            options.output_mode,
            (ctx.deps.stdin_is_tty)(),
            (ctx.deps.stderr_is_tty)(),
        );
        ctx.command_timeout_ms = options.command_timeout_ms;
        ctx.model = startup.selected_model.clone();
        ctx.seed_model = startup.configured_model.clone();
        ctx.seed_provider = Some(startup.active_provider);
        ctx.requested_resume = options.resume_target.clone();
        ctx.agent_step_limit = startup.agent_step_limit;
        ctx.run_clock = options.time_limit.map(|time| time.on_host_clock(ctx.clock.elapsed()));
        ctx.subagent_step_limit = startup.subagent_step_limit;
        ctx.turn_tokens = startup.turn_tokens;
        ctx.running_subagent_limit = startup.running_subagent_limit;
        ctx.session_tokens = startup.session_tokens;
        ctx.subagent_worktrees = startup.subagent_worktrees;
        ctx.project_notes = startup.project_notes;
        ctx.session_history = startup.session_history;
        ctx.notes_review = startup.notes_review;
        ctx.max_tool_result_bytes = startup.max_tool_result_bytes.max_bytes;
        ctx.context_limits = startup.context_limits;
        ctx.context_limits.apply_command_line(&ctx.cfg.context_limit_overrides);
        ctx.fast_mode = startup.fast_mode;
        ctx.service_tier = startup.service_tier;
        ctx.provider_routing = startup.provider_routing.clone();
        ctx.effort = startup.effort.clone();
        ctx.first_call_tool_choice = startup.first_call_tool_choice.clone();
        ctx.permission_mode = permission_mode;
        let run_rules = with_contract_protection(
            &options.permission_rules,
            options.contract.as_ref().map(|file| &file.terms),
            ctx.permission_mode,
        );
        ctx.permission_rules = run_permission_rules(
            &startup.permission_rules,
            startup.permission_rules_unreadable,
            ctx.permission_mode,
            &run_rules,
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
        ctx.context_enabled = startup.context_enabled;
        ctx.statusline_context = startup.statusline_context;
        ctx.statusline_session = startup.statusline_session;
        ctx.statusline_workspace = startup.statusline_workspace;
        ctx.statusline_identity
            .borrow_mut()
            .set_enabled(startup.statusline_workspace);
        ctx.configure_notifications(startup.notification_turn_end, startup.notification_attention_required)
            .map_err(|error| io::Error::other(error.to_string()))?;
        ctx.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_conversation_language_from_user_message(&owned_prompt);

        if !options.save_session {
            *ctx.tool_session_id.borrow_mut() = Some(trogonai_harness_session::generate_session_id(
                ctx.clock.as_ref(),
                ctx.entropy.as_ref(),
            ));
            ctx.register_shell_tool(None).await;
            ctx.register_mcp_catalog_tools();
            ctx.register_task_contract_tool();
        }

        if options.save_session && ctx.store.is_none() {
            ctx.check_cancellation()
                .map_err(|error| io::Error::other(error.to_string()))?;
            let initialize = Rc::clone(&ctx.deps.initialize_session_stores);
            initialize(&mut ctx)
                .await
                .map_err(|error| io::Error::other(error.to_string()))?;
            ctx.bind_subagent_provider();
            ctx.check_cancellation()
                .map_err(|error| io::Error::other(error.to_string()))?;
            if provider_env_override(ctx.environment.as_ref()).is_some() {
                ctx.model = startup.selected_model.clone();
            }
            if startup.model_source == ConfigSource::ProcessOverride {
                ctx.model = startup.selected_model.clone();
            }
            ctx.session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_conversation_language_from_user_message(&owned_prompt);
        }

        if let Some(model) = &options.model_override {
            ctx.model = model.clone();
        }
        if let Some(effort) = options.effort_override {
            ctx.effort = effort;
        }
        ctx.service_tier.process_override = options.service_tier_override.or(ctx.service_tier.process_override);
        if let Some(fast) = options.fast_override {
            ctx.fast_mode = fast;
        } else if options.model_override.is_some()
            && options.resume_target.is_none()
            && startup.model_source == ConfigSource::CompiledDefault
        {
            ctx.fast_mode = false;
        }
        ctx.provider_routing = options.provider_routing.applied_to(&ctx.provider_routing);

        let recovery_checkpoint = if options.continue_recovery {
            let pending = {
                let writable = ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                writable
                    .as_ref()
                    .map(|writable| writable.state().recovery_checkpoint.clone())
            };
            let checkpoint = match pending {
                Some(Some(checkpoint)) => checkpoint,
                Some(None) => {
                    ctx.shutdown().await;
                    return Err(io::Error::other("NoPendingRecovery"));
                }
                None => {
                    ctx.shutdown().await;
                    return Err(io::Error::other("RecoverySessionUnavailable"));
                }
            };
            if checkpoint.disposition == trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly {
                ctx.shutdown().await;
                return Err(io::Error::other("NoPendingRecovery"));
            }
            owned_prompt.clone_from(&checkpoint.user.text);
            ctx.session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_conversation_language_from_user_message(&owned_prompt);
            Some(checkpoint)
        } else {
            // A new prompt gives up continuing an interrupted turn, not the turn
            // itself: what was asked, and any call that was running, stay in the
            // history this prompt is answered with and in the log.
            let superseded = ctx
                .writable
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .and_then(|writable| writable.state().recovery_checkpoint.as_ref())
                .filter(|checkpoint| checkpoint.cause != trogonai_harness_types::ModelRecoveryCause::CompactionPrepared)
                .map(trogonai_harness_session::RecoveryCheckpoint::superseded_turn);
            if let Some(turn) = superseded
                && let Err(error) = ctx.propagate_history_turn(turn).await
            {
                ctx.shutdown().await;
                return Err(io::Error::other(format!(
                    "the interrupted turn could not be kept: {error}"
                )));
            }
            None
        };

        // A resumed session goes back to the provider it records. When it
        // may not, or that provider has no credential, the session still
        // resumes, on the provider the run started with.
        let mut active_provider = startup.active_provider;
        let mut resumed_credential = None;
        if let Some(saved) = trogonai_harness_agent::configured_route::provider_to_resume(
            ctx.saved_provider,
            startup.active_provider,
            options.provider_override.is_some() || provider_env_override(ctx.environment.as_ref()).is_some(),
            &startup.configured_providers,
        ) {
            // Boxed so this rare wait does not grow the run's own future,
            // which every turn is driven from.
            let resolution = Box::pin(ctx.credential_resolver.resolve_for_provider(
                trogonai_harness_auth::credentials::LoadMode::RefreshIfNeeded,
                saved,
                None,
                &ctx.cancel,
            ))
            .await;
            if let Some(credential) = resolution.credential {
                active_provider = saved;
                resumed_credential = Some(credential);
            }
        }
        let credential = match resumed_credential.or_else(|| startup.credential.clone()) {
            Some(credential) => credential,
            None => {
                let result =
                    missing_credential_result(&ctx.deps.write_stderr, active_provider, &startup.configured_providers);
                ctx.shutdown().await;
                return result;
            }
        };
        ctx.api_key = credential.token.expose().to_owned();
        ctx.gateway_team = credential.gateway_team().map(str::to_owned);
        ctx.credential_source = Some(credential.source);
        ctx.provider = active_provider;
        // A session left on another provider than the one it records cannot
        // use the model it records: that names a model of the provider it
        // left. It takes the model this run starts on.
        if ctx
            .saved_provider
            .is_some_and(|recorded| !active_provider.eql(recorded))
        {
            ctx.model = startup.selected_model.clone();
        }
        ctx.configured_providers = startup.configured_providers.clone();
        // A model the provider's definition does not describe is described by
        // the provider itself, before anything reads the model's limits.
        if let Ok(model) = trogonai_harness_types::ModelId::new(&ctx.model) {
            trogonai_harness_agent::configured_route::describe_selected_model(
                &mut ctx.configured_providers,
                model_descriptions(),
                ctx.provider,
                &model,
                ctx.cfg.gateway_provider.transport(),
                &trogonai_harness_gateway::ConfiguredStreamTiming::new(Arc::clone(&ctx.clock), Arc::clone(&ctx.timer)),
                Some(ctx.api_key.as_str()).filter(|key| !key.is_empty()),
                &ctx.cancel,
            )
            .await;
        }
        if let Some(bundle) = trogonai_harness_agent::configured_route::bundle(ctx.provider, &ctx.configured_providers)
        {
            ctx.capability_resolver = Box::new(trogonai_harness_agent::configured_route::ConfiguredCapabilities::new(
                bundle,
            ));
        }
        ctx.account_id = credential
            .account_id()
            .and_then(|account| trogonai_harness_types::CredentialAccountId::parse(account).ok());
        ctx.client_version = resolve_client_version(&ctx, active_provider).await;
        if let Some(gateway_credential) = &ctx.cfg.gateway_credential {
            gateway_credential.resolve(credential.token.clone(), ctx.gateway_team.clone());
        }
        if let Some(reviewer) = trogonai_harness_agent::permission_review::automatic_reviewer_for(
            trogonai_harness_agent::permission_review::AutomaticReviewProvider::bound(
                active_provider,
                &startup.configured_providers,
            ),
            Some(&credential),
            ctx.cfg.gateway_provider.transport().clone(),
            ctx.cfg.gateway_provider.endpoint(),
            &startup.review_backend,
            Arc::clone(&ctx.tracer),
            trogonai_harness_permissions::auto_review::ReviewTiming::new(
                Arc::clone(&ctx.clock),
                Arc::clone(&ctx.timer),
            ),
        ) {
            ctx.auto_classifier = Some(reviewer);
        }

        let restored_catalog = ctx
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_image_catalog(&[])
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut next_image_id = calculate_next_image_id(restored_catalog.attachments())
            .map_err(|error| io::Error::other(error.to_string()))?
            .next_id;
        if let Some(checkpoint) = &recovery_checkpoint {
            options.images.clone_from(&checkpoint.user.images);
        }
        for image in &mut options.images {
            if image.id == 0 {
                image.id = next_image_id;
                next_image_id = next_image_id.saturating_add(1);
            }
        }
        if !options.images.is_empty() {
            ctx.check_cancellation()
                .map_err(|error| io::Error::other(error.to_string()))?;
            ctx.capture_image_attachments(options.images.as_mut_slice())
                .await
                .map_err(|error| io::Error::other(error.to_string()))?;
            ctx.check_cancellation()
                .map_err(|error| io::Error::other(error.to_string()))?;
        }
        let authorized_image_catalog = ctx
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_image_catalog(&options.images)
            .map_err(|error| io::Error::other(error.to_string()))?;

        ctx.check_cancellation()
            .map_err(|error| io::Error::other(error.to_string()))?;
        ctx.cfg
            .skill_symlink_authorities
            .replace(startup.skill_symlink_authorities.clone());
        let mut loaded = if options.no_skills {
            LoadedSkills::default()
        } else {
            (ctx.deps.load_skills)(startup_workspace.as_path(), &startup.skill_symlink_authorities).await
        };
        ctx.check_cancellation()
            .map_err(|error| io::Error::other(error.to_string()))?;
        trogonai_harness_skills::trace_diagnostics(ctx.tracer.as_ref(), "ask_startup", &loaded.diagnostics);
        ctx.skills_dir = std::mem::take(&mut loaded.dir);
        ctx.retained_startup_skills = Some(RetainedStartupSkills::from_loaded(
            loaded.skills,
            loaded.diagnostics,
            &ctx.context_limits,
            None,
        ));
        #[expect(clippy::expect_used, reason = "the catalog was stored just above")]
        let retained = ctx
            .retained_startup_skills
            .as_ref()
            .expect("startup retains the catalog it just loaded");

        let mut skills_section = build_prompt_section(&retained.skills, &ctx.context_limits);
        if let Some(notice) = discovery_notice(&retained.diagnostics, None, ctx.tracer.log_path()) {
            skills_section = skills_section.with_diagnostic_notice(notice);
        }
        if let Some(notice) = skills_section.notice.as_deref() {
            ctx.push_context_notice(notice).await;
        }
        if let Some(notice) = skills_section.diagnostic_notice.as_deref() {
            ctx.push_context_notice(notice).await;
        }

        let catalog = Catalog {
            skills: &retained.skills,
            diagnostics: &retained.diagnostics,
        };
        let plan = explicit_binding_plan(catalog.skills, &owned_prompt, &[]);
        let mut preloaded: HashMap<PathBuf, SkillExecution> = HashMap::with_capacity(plan.len());
        for binding in &plan {
            let execution = load_skill(
                LoadEnv {
                    host: SkillHost::new(ctx.files.as_ref(), ctx.deps.host.directories()),
                    tracer: ctx.tracer.as_ref(),
                    catalog,
                    limits: &ctx.context_limits,
                    max_tool_result_bytes: Some(OutputLimit {
                        max_bytes: ctx.max_tool_result_bytes,
                    }),
                    authorities: &startup.skill_symlink_authorities,
                },
                SkillRequest {
                    name: binding.name,
                    location: Some(binding.path),
                    resource: None,
                    offset: 0,
                },
            )
            .await
            .unwrap_or_else(|error| {
                SkillExecution::Failure(SkillOutput {
                    model_output: error.to_string(),
                    ..SkillOutput::default()
                })
            });
            if let Some(file) = execution.loaded_file() {
                ctx.cfg.skill_load_log.record(file);
            }
            preloaded.insert(binding.path.to_path_buf(), execution);
        }
        let explicit_skills = explicit_prompt_section(catalog, &owned_prompt, &[], |name, path| {
            preloaded.remove(path).unwrap_or_else(|| {
                SkillExecution::Failure(SkillOutput {
                    model_output: format!("the skill \"{name}\" was not preloaded for this turn"),
                    ..SkillOutput::default()
                })
            })
        });
        if let Some(notice) = explicit_skills.notice.as_deref() {
            ctx.push_context_notice(notice).await;
        }
        if let Some(notice) = explicit_skills.diagnostic_notice.as_deref() {
            ctx.push_context_notice(notice).await;
        }
        ctx.subagent_skills_prompt = skills_section.text.clone();
        ctx.subagent_skills_omitted = skills_section.omitted_count > 0;
        ctx.subagent_explicit_skills_prompt = explicit_skills.text.clone();

        let turn = turn_of_ask(
            ctx.admitted_live_turn,
            recovery_checkpoint
                .as_ref()
                .map(|checkpoint| trogonai_harness_types::TurnId::new(checkpoint.turn_id.get())),
            &ctx.tracer,
        )?;
        let turn_id = turn.id();
        ctx.active_turn_id = turn_id.get();
        ctx.turn_source = turn.source();
        let context_turn = trogonai_harness_agent::context_contract::ContextTurnId::scoped(
            &ctx.context_runtime.owner(),
            turn_id.get(),
        );
        let _context_turn_lease = ctx.deps.context_registry.begin_context_turn(context_turn);

        if ctx.context_enabled {
            ctx.check_cancellation()
                .map_err(|error| io::Error::other(error.to_string()))?;
            let access_scope = ctx.workspace_access.scope(startup_workspace.clone());
            let targets = trogonai_harness_agent::context_contract::applicable_targets_for_images(&options.images);
            ctx.context_snapshot = ctx
                .deps
                .context_registry
                .gather_default_snapshot(&InitialContextInput {
                    turn: context_turn,
                    workspace_root: startup_workspace.as_path(),
                    access_scope: Some(&access_scope),
                    targets: &targets,
                    omissions: &[],
                    omission_summary: None,
                    context_limits: &ctx.context_limits,
                    bounded_reconstruction: false,
                })
                .await;
            ctx.check_cancellation()
                .map_err(|error| io::Error::other(error.to_string()))?;
            for notice in ctx.context_snapshot.notices.clone() {
                ctx.push_context_notice(&notice).await;
            }
        }

        ctx.check_cancellation()
            .map_err(|error| io::Error::other(error.to_string()))?;
        if ctx
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none()
        {
            let mcp_runtime = (ctx.deps.load_mcp_runtime)(ctx.mcp_elicitation_capabilities)
                .map_err(|error| io::Error::other(error.to_string()))?;
            *ctx.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = mcp_runtime;
        }
        crate::ask::mcp_bridge::connect_servers_at_ask_startup(
            &crate::ask::mcp_bridge::HeadlessMcpCallSeams::from_ctx(&ctx),
            if ctx.output_mode.is_terminal() {
                crate::ask::mcp_bridge::AskStartupReach::EveryServer
            } else {
                crate::ask::mcp_bridge::AskStartupReach::RequiredOnly
            },
        )
        .await;
        ctx.check_cancellation()
            .map_err(|error| io::Error::other(error.to_string()))?;
        ctx.prune_mcp_tools_without_servers(skills_section.omitted_count > 0);
        if options.no_skills {
            for name in ["skill", "install_skill"] {
                ctx.deps.tool_registry.remove(&ToolName::from_static(name));
            }
        }
        ctx.offer_script_tool();
        let offered = options.offered_tools.apply(&mut ctx.deps.tool_registry);
        ctx.redescribe_script_tool();
        for name in &offered.unknown {
            ctx.write_stderr(&format!(
                "trogonai-agent ask: --tools names `{}`, which this run has no tool for\n",
                name.as_str()
            ))?;
        }
        let shell_offered = ctx
            .deps
            .tool_registry
            .get(
                &const {
                    trogonai_harness_types::ToolName::from_static(trogonai_harness_types::command_tool::SHELL_TOOL_NAME)
                },
            )
            .is_some();

        let projection = advertise_within_mode(
            ctx.cfg.mode_registry,
            &ctx.deps.tool_registry,
            &ctx.deps.host,
            &ctx.mode_id,
            &ctx.permission_rules,
            ctx.permission_mode,
        );
        if let offered_tools::OfferedTools::Only(required) = &options.offered_tools
            && let Some(missing) = required.iter().find(|name| !projection.advertises(name))
        {
            ctx.shutdown().await;
            return Err(io::Error::other(format!(
                "required tool {} is unavailable",
                missing.as_str()
            )));
        }
        let mut tool_guidance = projection.guidance;
        if let Some(notice) = offered.notice(shell_offered) {
            if !tool_guidance.is_empty() {
                tool_guidance.push_str("\n\n");
            }
            tool_guidance.push_str(&notice);
        }
        let mut runtime = build_runtime_config(
            &ctx,
            system_prompt_override,
            skills_section,
            explicit_skills.text,
            tool_guidance,
            startup_workspace.clone(),
        );
        let stored_contract = ctx
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|writable| writable.state().task_contract.current().cloned());
        let start = match contract_start(
            stored_contract,
            options.contract.as_ref().map(|file| file.terms.clone()),
        ) {
            Ok(start) => start,
            Err(refusal) => {
                ctx.write_stderr(&format!("trogonai-agent ask: {}\n", refusal.detail))?;
                return Err(io::Error::other(refusal.name));
            }
        };
        let checker_for = || {
            crate::contract_checker_selection::checker(startup_workspace.as_path().to_path_buf())
                .ok_or_else(|| io::Error::other(CONTRACT_CHECKER_UNAVAILABLE))
        };
        let active = match start {
            ContractStart::Unheld => None,
            ContractStart::Restore { record, tightened } => {
                let restored = trogonai_harness_agent::contract_gate::ActiveContract::restore(&record, checker_for()?);
                if let Some(tighter) = tightened
                    && let Err(error) = restored.tighten(tighter).await
                {
                    ctx.write_stderr(&format!("trogonai-agent ask: --contract: {error}\n"))?;
                    return Err(io::Error::other(CONTRACT_BASELINE_FAILED));
                }
                Some(restored)
            }
            ContractStart::Activate(contract) => {
                match trogonai_harness_agent::contract_gate::ActiveContract::activate(contract, checker_for()?).await {
                    Ok(active) => Some(active),
                    Err(error) => {
                        // The name decides the exit code and the JSON result;
                        // the reason only a person can act on goes to stderr.
                        ctx.write_stderr(&format!("trogonai-agent ask: --contract: {error}\n"))?;
                        return Err(io::Error::other(CONTRACT_BASELINE_FAILED));
                    }
                }
            }
        };
        if let Some(active) = &active {
            // Durable before the turn starts, so nothing the turn does to a
            // protected file can happen before its starting point is on disk.
            ctx.record_task_contract(active.record())
                .await
                .map_err(|error| io::Error::other(error.to_string()))?;
        }
        if let Some(active) = active {
            ctx.contract_slot.hold(Arc::new(active));
        }
        runtime.contract = ctx.contract_slot.clone();

        let model = ModelId::new(ctx.model.clone()).map_err(|error| io::Error::other(error.to_string()))?;
        let authorization = ctx
            .provider_credential()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let route = PromptRoute {
            model,
            authorization: authorization.into(),
            credential_source: ctx.credential_source,
        };
        let permission = PermissionSnapshot {
            mode: ctx.permission_mode,
        };
        let history = ctx
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_history();
        ctx.history_turns_before_run.set(history.len());
        let root_user_intent_context = RootUserContext::from_history(&owned_prompt, &history)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let fresh_saved_session =
            recovery_checkpoint.is_none() && options.save_session && ctx.requested_resume.is_none();
        let title_task = super::title_task::maybe_start_ask_title_task(
            &ctx,
            ctx.cfg.session_title_generation,
            &owned_prompt,
            fresh_saved_session,
        );

        ctx.admit_prompt_images(&mut owned_prompt, &mut options.images, &history)
            .await?;
        let mut queued = QueuedPrompt::new(owned_prompt, route, permission);
        queued.provider = ctx.provider;
        queued.turn_id = turn_id;
        queued.images = options.images;
        queued.authorized_image_catalog = authorized_image_catalog;
        queued.history = history;
        queued.root_user_intent_context = Some(root_user_intent_context);
        queued.recovery = recovery_checkpoint.map(|checkpoint| QueuedRecovery {
            checkpoint,
            source_already_presented: options.recovery_source_already_presented,
        });
        queued.context_snapshot = ctx.context_snapshot.clone();
        queued.agent_settings.result_limit = OutputLimit {
            max_bytes: ctx.max_tool_result_bytes,
        };
        queued.agent_settings.fast_mode = ctx.fast_mode;
        queued.agent_settings.service_tier = ctx.service_tier.effective();
        queued.agent_settings.routing = ctx.provider_routing.clone();
        queued.agent_settings.effort = ctx.effort.clone();
        queued.agent_settings.first_call_tool_choice = ctx.first_call_tool_choice.clone();

        let process_prompt = Rc::clone(&ctx.deps.process_queued_prompt);
        let prompt_error = process_prompt(&ctx, None, ctx.lifecycle_context(), runtime, queued)
            .await
            .err();
        if let Some(active) = ctx.contract_slot.current()
            && let Err(error) = ctx.record_task_contract(active.record()).await
        {
            // The turn already ended; what is lost is that its claims are spent,
            // so say so rather than quietly hand them back on the next resume.
            ctx.write_stderr(&format!(
                "trogonai-agent ask: the claims this run spent on its contract were not saved: \
                 {error}\n"
            ))?;
        }
        if let Some(presenter) = ctx.presenter.as_deref() {
            let _ = presenter.finish().await;
        }
        super::title_task::complete_ask_title_task(&mut ctx, title_task).await;
        let mut result = if let Some(error) = prompt_error {
            if !ctx.output_mode.captures_json() {
                ctx.shutdown().await;
                return Err(io::Error::other(error.message));
            }
            let mut failed = ctx.take_prompt_run_result();
            failed.exit_code = match AskExit::for_error_name(&error.message) {
                AskExit::Failed if failed.exit_code != 0 => failed.exit_code,
                exit => exit.code(),
            };
            failed.error_code = Some(error.message);
            failed
        } else {
            ctx.drain_notification_queue().await;
            let mut result = ctx.take_prompt_run_result();
            ctx.finalize_fresh_auth_session(&mut result).await;
            result
        };
        ctx.shutdown().await;
        if result.exit_code == AskExit::StepLimit.code()
            && ctx.output_mode.captures_json()
            && let Some(file) = options.contract.as_ref().filter(|file| file.verify_on_step_limit)
        {
            result.final_verification = Some(if ctx.cancel_requested() || ctx.cancel.is_cancelled() {
                FinalVerification::CouldNotVerify
            } else {
                FinalVerification::inspect(&file.terms, &ctx.contract_slot, &ctx.cancel).await
            });
        }
        Ok(result)
    })
}

/// The tools and guidance a turn advertises, drawn within its mode's policy.
pub(crate) fn advertise_within_mode(
    modes: &trogonai_harness_tooling::modes::Modes,
    registry: &ToolRegistry,
    host: &trogonai_harness_host::Host,
    mode_id: &str,
    rules: &PermissionRuleSet,
    permission_mode: PermissionMode,
) -> trogonai_harness_tooling::Advertisement {
    let scope = trogonai_harness_types::ModeId::new(mode_id)
        .ok()
        .map_or(trogonai_harness_tooling::AdvertisedScope::Everything, |id| {
            modes.scope(&id)
        });
    registry.advertise_within(scope, host, &RuleProjection::new(rules.clone()), permission_mode)
}

fn build_runtime_config<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    system_prompt_override: Option<String>,
    skills: PromptSection,
    explicit_skills_prompt_section: String,
    custom_tool_guidance: String,
    workspace_root: WorkspaceRoot,
) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(
        GatewayTarget::new(
            ChatUrl::of(ctx.cfg.gateway_provider.endpoint()),
            ctx.cfg.gateway_retry_count,
        ),
        ctx.cancel.clone(),
    );
    let prompt_policy = ctx.turn_prompt_policy();
    // A replaced system prompt is no definition the host served, so the turn
    // reports no definition digest for it.
    let definition = system_prompt_override.is_none().then(|| prompt_policy.digest());
    let system_prompt = system_prompt_override.unwrap_or_else(|| prompt_policy.system_prompt().to_owned());
    let finish_review = prompt_policy.finish_review().map(str::to_owned);
    config.preamble = SystemPreamble {
        system_prompt,
        custom_tool_guidance,
        skills_omitted: skills.omitted_count > 0,
        skills_section: skills.text,
        explicit_skills_section: explicit_skills_prompt_section,
        turn_guidance: prompt_policy.turn_guidance().to_owned(),
        definition,
    };
    config.steps = StepBudget::of(ctx.agent_step_limit);
    config.turn_tokens = ctx.turn_tokens;
    config.session_tokens = ctx.session_tokens;
    config.run_clock = ctx.run_clock;
    config.settings.result_limit = OutputLimit {
        max_bytes: ctx.max_tool_result_bytes,
    };
    config.settings.fast_mode = ctx.fast_mode;
    config.settings.service_tier = ctx.service_tier.effective();
    config.settings.routing = ctx.provider_routing.clone();
    config.settings.effort = ctx.effort.clone();
    config.settings.first_call_tool_choice = ctx.first_call_tool_choice.clone();
    config.project_notes = ctx.project_notes.then(|| {
        trogonai_harness_agent::project_notes::ProjectNotes::under(
            ctx.deps.host.file_system(),
            workspace_root.as_path(),
        )
    });
    // A `--tools` list can take the search away again, and a note sending the
    // agent to a tool it does not have would cost it a call every turn.
    config.session_history_note = ctx.session_history_note.clone().filter(|_| {
        ctx.deps
            .tool_registry
            .get(&const { trogonai_harness_types::ToolName::from_static("search_session_history") })
            .is_some()
    });
    config.notes_review = ctx
        .notes_review_earlier
        .clone()
        .filter(|_| config.project_notes.is_some());
    config.workspace_root = Some(workspace_root.clone());
    config.access_scope = Some(ctx.workspace_access.scope(workspace_root));
    config.authority = RootAuthority::root();
    config.context_limits = ctx.context_limits;
    config.finish_review = finish_review;
    config
}

/// Warns a headless run that permissions and sandboxing are disabled, then records that the
/// person saw it.
async fn emit_headless_yolo_warning(
    color_enabled: bool,
    stderr_is_tty: bool,
    write_stderr: &WriteFn,
    persist_yolo_acknowledgment: &PersistYoloAcknowledgmentFn,
) -> io::Result<()> {
    if color_enabled && stderr_is_tty {
        write_stderr("\x1b[38;5;252m")?;
        write_stderr(YOLO_WARNING)?;
        write_stderr("\x1b[0m\n")?;
    } else {
        write_stderr(YOLO_WARNING)?;
        write_stderr("\n")?;
    }

    if let CommitAttempt::Failed(failure) = persist_yolo_acknowledgment().await {
        write_stderr(&format!(
            "trogonai-agent ask: failed to save YOLO acknowledgment: {}\n",
            failure.error
        ))?;
    }
    Ok(())
}

/// Opens the settings store `RunDeps::settings_store` carries and records the acknowledgment on it; a run with no store to write to has nothing to persist, matching [`trogonai_harness_config::settings_store::CommitOutcome::Unchanged`]'s existing use below for exactly that case.
#[expect(
    clippy::await_holding_refcell_ref,
    reason = "attempt_user_patch takes &mut Store and is async, so the borrow has to \
              span its await; the settings store cell is reached from nowhere else \
              while this future is suspended. The only future::select in this module \
              (bridge.rs's read_ask_terminal_line) races a standard-input read against \
              wait_for_ask_abandonment, and neither leg names a settings store, so no \
              second future alive during this suspension can hold a second borrow"
)]
fn persist_yolo_acknowledgment_default(
    settings_store: Option<Rc<RefCell<trogonai_harness_config::settings_store::Store>>>,
) -> Pin<Box<dyn std::future::Future<Output = CommitAttempt>>> {
    Box::pin(async move {
        match settings_store {
            Some(store) => {
                store
                    .borrow_mut()
                    .attempt_user_patch(trogonai_harness_config::settings_patch::UserSettingsPatch {
                        yolo_acknowledged: Some(true),
                        ..Default::default()
                    })
                    .await
            }
            None => CommitAttempt::Answered(trogonai_harness_config::settings_store::CommitOutcome::Unchanged),
        }
    })
}

fn discard_pristine_session_default<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    session: NativeWritableSession,
) -> Pin<Box<dyn std::future::Future<Output = PristineDiscardDisposition>>> {
    #[expect(
        clippy::expect_used,
        reason = "a pristine session to discard implies a session store was opened"
    )]
    let store = ctx
        .store
        .clone()
        .expect("a pristine session to discard implies a session store was opened");
    let tracer = Arc::clone(&ctx.tracer);
    Box::pin(async move { store.discard_pristine_native_session(session, &tracer).await })
}

/// Thin over [`trogonai_harness_agent::startup_state::load_startup_state_for_run`], run to completion with `futures_executor::block_on` since this seam is itself synchronous; a production `RunDeps` closes a closure over the paths, profile, files, environment and resolver a call needs, the same way `crate::entry::EntryDeps::load_startup_state` builds those fresh from its own `Machine`/`ProfileSeams` rather than storing a borrowed [`trogonai_harness_auth::credentials::CredentialResolver`] anywhere `'static` would ask for one.
#[allow(clippy::too_many_arguments)]
fn load_startup_state_default(
    paths: &trogonai_harness_config::paths::ConfigPaths,
    profile: Option<&trogonai_harness_config::settings_store::Store>,
    files: Arc<dyn trogonai_harness_host::fs::FileSystem>,
    environment: &dyn trogonai_harness_host::env::Environment,
    default_model: &str,
    default_agent_step_limit: MaxAgentSteps,
    resolver: &trogonai_harness_auth::credentials::CredentialResolver<'_>,
    run: &RunRoute,
) -> Result<StartupState, StartupStateError> {
    futures_executor::block_on(trogonai_harness_agent::startup_state::load_startup_state_for_run(
        paths,
        profile,
        files,
        environment,
        default_model,
        default_agent_step_limit,
        trogonai_harness_auth::AuthMode::Local,
        Some(resolver),
        run,
    ))
}

/// The client version `provider` refuses subscription requests without.
///
/// Grok answers a request that names no version with HTTP 426 and a message telling the person
/// to upgrade a CLI they are not running, so a turn on that route cannot start without one. No
/// other route asks for a version.
///
/// A lookup that fails leaves this `None` rather than ending the run: the
/// request that follows reports the provider's own refusal, which says more
/// than a version lookup failure would.
async fn resolve_client_version<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    provider: ProviderId,
) -> Option<String> {
    if provider != ProviderId::Grok {
        return None;
    }
    let home = ctx
        .deps
        .home_dir
        .as_ref()
        .map(|handle| trogonai_harness_host::private_state::PrivateStore::new(Arc::clone(handle)));
    let now = trogonai_harness_types::UnixMillis::from_system_time(ctx.clock.now())
        .unwrap_or_else(|| trogonai_harness_types::UnixMillis::new(0));
    trogonai_harness_gateway::resolve_online(
        &ctx.cfg.gateway_provider.transport().clone(),
        ctx.timer.as_ref(),
        &ctx.cancel,
        trogonai_harness_gateway::Provider::Grok,
        trogonai_harness_gateway::ProviderVersionOverrides::default(),
        home.as_ref(),
        now.as_millis(),
        Some(trogonai_harness_gateway::VERSION_LOOKUP_TIMEOUT),
        &ctx.tracer,
    )
    .await
    .ok()
    .map(|version| version.as_str().to_owned())
}

/// Builds the result a run without a usable credential reports, after writing `trogonai-agent ask: {message}\n` to stderr.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
fn missing_credential_result(
    write_stderr: &WriteFn,
    provider: ProviderId,
    configured: &dyn trogonai_harness_auth::configured_credentials::ConfiguredProviderCredentials,
) -> io::Result<PromptRunResult> {
    write_stderr(&format!(
        "trogonai-agent ask: {}\n",
        trogonai_harness_auth::configured_credentials::missing_credential_help(provider, configured)
    ))?;
    Ok(PromptRunResult {
        final_verification: None,
        exit_code: AskExit::Auth.code(),
        assistant_output: String::new(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls: Vec::new(),
        step_count: 0,
        error_code: Some("MissingCredentials".to_string()),
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    })
}

/// Loads every path a person passed with `--image` into `options.images`, reporting the first one that fails and leaving the rest unread.
///
/// `workspace_root` is the path [`AskContext`] itself was built from, already validated by whoever constructed it, so [`WorkspaceRoot::new`] failing here would mean an invariant upstream broke, not a case this function has anything useful to say about.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
async fn preflight_ask_images<T: HttpTransport + Clone + 'static>(
    workspace_root: &std::path::Path,
    options: &mut AskOptions,
    deps: &RunDeps<T>,
) -> io::Result<bool> {
    #[expect(
        clippy::expect_used,
        reason = "workspace_root was already validated when AskContext was built"
    )]
    let root =
        WorkspaceRoot::new(workspace_root).expect("workspace_root was already validated when AskContext was built");
    let reader = ImageReader::new(deps.files.clone());
    for image_path in std::mem::take(&mut options.image_paths) {
        let path_input = image_path.to_string_lossy().into_owned();
        match reader.load_user(&root, &path_input).await {
            Ok(attachment) => options.images.push(attachment),
            Err(fault) => {
                let label = fault.label();
                let reason = match fault {
                    ImageUnreadableError::NotFound => "image file not found".to_string(),
                    ImageUnreadableError::UnsupportedFormat => "unsupported image type".to_string(),
                    ImageUnreadableError::TooLarge => IMAGE_TOO_LARGE_NOTICE.to_string(),
                    other => other.label().to_string(),
                };
                if options.json_output {
                    let json = crate::ask::bridge::render_error_result(
                        &format!("{label}: {path_input}"),
                        options.stream_events,
                        AskExit::Failed.code(),
                    );
                    (deps.write_stdout)(&json)?;
                } else {
                    (deps.write_stderr)(&format!(
                        "trogonai-agent ask: failed to attach image \"{path_input}\": {reason}\n"
                    ))?;
                }
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether this process's own standard error is a terminal.
pub(crate) fn real_stderr_is_tty() -> bool {
    termios::isatty(io::stderr())
}

/// Whether this process's own standard input is a terminal.
pub(crate) fn real_stdin_is_tty() -> bool {
    termios::isatty(io::stdin())
}

/// Whether this process's own standard output is a terminal.
pub(crate) fn real_stdout_is_tty() -> bool {
    termios::isatty(io::stdout())
}

/// Writes the permission-approval header for one command line to this process's own standard
/// error, or reports the prompt is unavailable without writing anything.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn real_write_permission_prompt(label: &str) -> io::Result<PermissionPromptAvailability> {
    if !real_stdin_is_tty() {
        return Ok(PermissionPromptAvailability::Unavailable);
    }
    crate::surface::run::write_real_stderr("trogonai-agent wants to run:\n  ")?;
    crate::surface::run::write_real_stderr(label)?;
    crate::surface::run::write_real_stderr("\n\nApprove? [y/N] ")?;
    Ok(PermissionPromptAvailability::Ready)
}

/// Reads one line from the shared terminal input and reports whether it answered yes.
pub(crate) async fn real_read_permission_approval(
    input: &RefCell<Box<dyn StandardInput>>,
) -> io::Result<PermissionApprovalPromptResult> {
    let line = super::bridge::read_owned_stdin_line(input).await.unwrap_or_default();
    let answer = line.trim();
    if answer.eq_ignore_ascii_case("y") {
        Ok(PermissionApprovalPromptResult::Approve)
    } else {
        Ok(PermissionApprovalPromptResult::Deny)
    }
}

/// The durable state a brand new session starts from.
pub fn fresh_ask_state(
    clock: &dyn Clock,
    entropy: &dyn Entropy,
    workspace_root: &Path,
    conversation_language: &trogonai_harness_types::config::ConversationLanguage,
    permissions: &trogonai_harness_permissions::session_state::SessionPermissions,
    preferences: trogonai_harness_session::DurableSessionPreferences,
) -> trogonai_harness_session::DurableSessionState {
    let now = trogonai_harness_types::UnixMillis::from_system_time(clock.now())
        .unwrap_or(trogonai_harness_types::UnixMillis::new(0));
    let id = trogonai_harness_session::generate_session_id(clock, entropy);
    #[expect(
        clippy::expect_used,
        reason = "a run's workspace root is validated absolute before AskContext is built"
    )]
    let workspace_root = trogonai_harness_session::layout::WorkspaceRoot::new(&workspace_root.to_string_lossy())
        .expect("a run's workspace root is validated absolute before AskContext is built");

    let mut state = trogonai_harness_session::DurableSessionState::new(id, workspace_root, now, preferences);
    state.conversation_language = conversation_language.clone();
    state.permission_state = permissions.clone();
    state
}

#[cfg(test)]
mod tests;
