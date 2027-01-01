//! What the process starts from, before anything in it has been resolved.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::context_contract::Registry as ContextRegistry;
use crate::model_call_hook::ModelCallHook;
use crate::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::{LimitOverride, MaxAgentSteps, PromptPolicy};
use trogonai_harness_contracts::provider::StreamProvider;
use trogonai_harness_gateway::model_catalog::CatalogSource;
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::SecretStore;
use trogonai_harness_host::background_process::{BackgroundProcesses, UnavailableProcesses};
use trogonai_harness_permissions::AutomaticReviewer;
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_tooling::{DevboxProvider, Modes, OutputLimit};
use trogonai_harness_types::ModelId;

/// The pre-resolution launch bundle a process starts from.
pub struct LaunchConfig<Transport> {
    /// What model a session opens with when nothing else picks one.
    pub default_model: ModelId,
    /// How many steps an agent run may take before it has to stop.
    pub default_agent_step_limit: MaxAgentSteps,
    /// How many times the transport may re-send one request.
    pub gateway_retry_count: usize,
    /// Where a turn is sent when nothing overrides it.
    pub gateway_chat_url: ChatUrl,
    /// Where the model catalog is read from, as configured rather than derived.
    pub gateway_models_path: String,
    /// Speaks to the gateway itself: turns, the catalog, and credits.
    pub gateway_provider: GatewayProvider<Transport>,
    /// A host-selected provider that supersedes the gateway implementation.
    pub stream_provider: Option<Arc<dyn StreamProvider>>,
    /// A host-held model catalog for sessions that never see a credential.
    pub model_catalog: Option<Arc<dyn CatalogSource>>,
    /// What this host can do about processes it started and did not stay to watch.
    pub background_process_provider: Box<dyn BackgroundProcesses>,
    /// Where credentials live.
    pub secret_store: Box<dyn SecretStore>,
    /// The system prompt a session runs under.
    pub prompt_policy: PromptPolicy,
    /// What every entry point promises to tell a model about the project.
    pub context_registry: ContextRegistry,
    /// Every mode a person can switch between, and which one starts.
    pub mode_registry: Modes,
    /// Ignored when listing a directory, in addition to the built-in set.
    pub ignored_list_entries: Vec<String>,
    /// How many entries a directory listing may return.
    pub max_list_entries: usize,
    /// How many bytes of a file `read` will return.
    pub max_read_file_bytes: usize,
    /// How many lines of a file `read` will return.
    pub max_read_file_lines: usize,
    /// How long one line of a file `read` will return before it is cut.
    pub max_read_file_line_len: usize,
    /// How much of a command's output the model may see.
    pub max_command_output_bytes: OutputLimit,
    /// How much of any tool's result the model may see.
    pub max_tool_result_bytes: OutputLimit,
    /// How many turns of session history are kept in the running conversation.
    pub max_history_turns: usize,
    /// A remote sandbox commands may be handed to, if one is configured.
    pub devbox_provider: Option<Box<dyn DevboxProvider>>,
    /// Answers automatic permission review, if a reviewer is configured.
    pub permission_reviewer_provider: Option<Box<dyn AutomaticReviewer>>,
    /// A model named on the command line, overriding whatever a session chooses.
    pub model_override: Option<ModelId>,
    /// Provider selected through typed run admission before credential resolution.
    pub provider_override: Option<trogonai_harness_types::ProviderId>,
    /// Generic process-only preferences from the safe settings registry.
    pub run_settings: trogonai_harness_config::settings_registry::RunSettings,
    /// Dedicated permission-mode override, outside generic configuration.
    pub permission_override: Option<trogonai_harness_contracts::permission::PermissionMode>,
    /// Host-owned permission rules, replacing configured rules when supplied.
    pub permission_rules_override: Option<trogonai_harness_permissions::PermissionRuleSet>,
    /// Rules for this run only, added after the configured or overriding
    /// rules so the last match still wins and a configured deny is never
    /// dropped: the same order `trogonai-agent ask --allow`/`--deny` uses.
    pub run_permission_rules: Option<trogonai_harness_permissions::PermissionRuleSet>,
    /// Dedicated reasoning effort override.
    pub effort_override: Option<trogonai_harness_types::config::ReasoningEffort>,
    /// Dedicated fast-mode override.
    pub fast_override: Option<bool>,
    /// This process's premium latency override, including explicit off.
    pub service_tier_override: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
    /// A credential source named on the command line.
    pub credential_override: Option<String>,
    /// A home directory named on the command line, overriding the platform one.
    pub home_override: Option<PathBuf>,
    /// A workspace root named on the command line, overriding the current directory.
    pub workspace_root_override: Option<PathBuf>,
    /// Where debug output is written, if anywhere.
    pub log_file: Option<PathBuf>,
    /// Context-size ceilings a person configured away from their compiled defaults.
    pub context_limit_overrides: Vec<LimitOverride>,
    /// Extra directories a session may reach beyond the workspace root.
    pub additional_directories: Vec<PathBuf>,
    /// How long a cancelled tool call may keep running before the turn stops
    /// waiting for it and reports its outcome as unknown.
    pub tool_cancel_deadline: std::time::Duration,
    /// Whether directories saved from an earlier run are suppressed this run.
    pub saved_directories_suppressed: bool,
    /// Whether a session may open MCP servers an ACP client named.
    pub allow_acp_mcp: bool,
    /// Whether a session may use the runtime's own built-in tools.
    pub allow_native_tools: bool,
    /// Whether a session is offered only [`Self::tool_registry`], with none of
    /// the tools or skills a host adds around it.
    pub composed_tools_only: bool,
    /// Bind an explicitly supplied sandbox to the composed turn registry.
    pub composed_scripts: bool,
    /// Offer subagents through the session-scoped backend factory.
    pub composed_subagents: bool,
    /// Show retained results within the configured byte limit without a retrieval handle.
    pub inline_tool_results: bool,
    /// Whether a bounded turn tells the model how many steps it has left.
    pub step_pacing: StepPacing,
    /// Per-turn presentation and recovery choices, resolved after settings.
    pub turn_policy: crate::runtime_config::TurnPolicy,
    /// Request presentation for root turns.
    pub request_policy: crate::runtime_config::RequestPolicy,
    /// A host-bound task contract applied to each new session before the first model call.
    pub host_contract: Option<trogonai_harness_types::contract::TaskContract>,
    /// A host may require a stricter decision after tool admission.
    pub approval_policy: Option<Arc<dyn trogonai_harness_permissions::approval_policy::ApprovalDecisionPolicy>>,
    /// How a turn keeps its conversation inside the model's context window.
    pub history_strategy: HistoryStrategy,
    /// Sees, and may replace, every request a turn sends to the model.
    pub model_call_hook: Option<Arc<dyn ModelCallHook>>,
    /// The built-in tools this process was composed with.
    ///
    /// Here the set arrives as a value the composition fills: a native entry point hands it
    /// The runtime's own registry, and a wasm one hands it whatever that build has, so the two targets
    /// differ in what they pass rather than in which branch compiles. Empty by default, which
    /// is what a build with no native tools means.
    pub tool_registry: Registry,
    /// What [`Self::active_tools`] hands back when native tools are forbidden.
    ///
    /// Owned here rather than shared as a leaked or thread-local `'static`
    /// value, so answering "no tools" costs nothing beyond this struct.
    empty_tool_registry: Registry,
    skill_symlink_authorities: trogonai_harness_skills::SharedSymlinkAuthorities,
    skill_load_log: trogonai_harness_skills::SkillLoadLog,
    /// How the root-bound tools in [`Self::tool_registry`] are rebuilt at
    /// another workspace root, and the root they were admitted to; `None`
    /// where they cannot be rebuilt.
    workspace_tools: Option<(std::sync::Arc<dyn crate::workspace_tools::WorkspaceTools>, PathBuf)>,
}

impl<Transport> LaunchConfig<Transport> {
    /// Change any of them with the `with_*` methods.
    #[must_use]
    #[expect(clippy::too_many_arguments, reason = "Retained for the owning runtime integration.")]
    pub fn new(
        default_model: ModelId,
        default_agent_step_limit: MaxAgentSteps,
        gateway_retry_count: usize,
        gateway_chat_url: ChatUrl,
        gateway_models_path: impl Into<String>,
        gateway_provider: GatewayProvider<Transport>,
        secret_store: Box<dyn SecretStore>,
        prompt_policy: PromptPolicy,
        context_registry: ContextRegistry,
        mode_registry: Modes,
        max_list_entries: usize,
        max_read_file_bytes: usize,
        max_read_file_lines: usize,
        max_read_file_line_len: usize,
        max_command_output_bytes: OutputLimit,
        max_tool_result_bytes: OutputLimit,
        max_history_turns: usize,
    ) -> Self {
        Self {
            default_model,
            default_agent_step_limit,
            gateway_retry_count,
            gateway_chat_url,
            gateway_models_path: gateway_models_path.into(),
            gateway_provider,
            stream_provider: None,
            model_catalog: None,
            background_process_provider: Box::new(UnavailableProcesses),
            secret_store,
            prompt_policy,
            context_registry,
            mode_registry,
            ignored_list_entries: Vec::new(),
            max_list_entries,
            max_read_file_bytes,
            max_read_file_lines,
            max_read_file_line_len,
            max_command_output_bytes,
            max_tool_result_bytes,
            max_history_turns,
            devbox_provider: None,
            permission_reviewer_provider: None,
            model_override: None,
            provider_override: None,
            run_settings: trogonai_harness_config::settings_registry::RunSettings::default(),
            permission_override: None,
            permission_rules_override: None,
            run_permission_rules: None,
            effort_override: None,
            fast_override: None,
            service_tier_override: None,
            credential_override: None,
            home_override: None,
            workspace_root_override: None,
            log_file: None,
            context_limit_overrides: Vec::new(),
            additional_directories: Vec::new(),
            tool_cancel_deadline: trogonai_harness_tooling::dispatch::DEFAULT_TOOL_CANCEL_DEADLINE,
            saved_directories_suppressed: false,
            allow_acp_mcp: true,
            allow_native_tools: true,
            composed_tools_only: false,
            composed_scripts: false,
            composed_subagents: false,
            inline_tool_results: false,
            step_pacing: StepPacing::default(),
            turn_policy: Default::default(),
            request_policy: Default::default(),
            host_contract: None,
            approval_policy: None,
            history_strategy: HistoryStrategy::default(),
            model_call_hook: None,
            tool_registry: Registry::new(),
            empty_tool_registry: Registry::new(),
            skill_symlink_authorities: trogonai_harness_skills::SharedSymlinkAuthorities::default(),
            skill_load_log: trogonai_harness_skills::SkillLoadLog::default(),
            workspace_tools: None,
        }
    }

    /// Uses a host-selected provider without coupling it to local credentials.
    #[must_use]
    pub fn with_stream_provider(mut self, provider: Arc<dyn StreamProvider>) -> Self {
        self.stream_provider = Some(provider);
        self
    }

    /// Reads model capabilities through the host instead of a local credential.
    #[must_use]
    pub fn with_model_catalog(mut self, source: Arc<dyn CatalogSource>) -> Self {
        self.model_catalog = Some(source);
        self
    }

    /// Overrides which entries an ignore list keeps out of a directory listing.
    #[must_use]
    pub fn with_ignored_list_entries(mut self, entries: Vec<String>) -> Self {
        self.ignored_list_entries = entries;
        self
    }

    /// Gives this launch a remote sandbox commands may be handed to.
    #[must_use]
    pub fn with_devbox_provider(mut self, provider: Box<dyn DevboxProvider>) -> Self {
        self.devbox_provider = Some(provider);
        self
    }

    /// Gives this launch a way to watch processes it started and left running.
    #[must_use]
    pub fn with_background_process_provider(mut self, provider: Box<dyn BackgroundProcesses>) -> Self {
        self.background_process_provider = provider;
        self
    }

    /// Overrides the model a session opens with.
    #[must_use]
    pub fn with_model_override(mut self, model: ModelId) -> Self {
        self.model_override = Some(model);
        self
    }

    /// Overrides premium latency without changing saved session preferences.
    #[must_use]
    pub fn with_service_tier_override(
        mut self,
        preference: trogonai_harness_types::service_tier::ServiceTierPreference,
    ) -> Self {
        self.service_tier_override = Some(preference);
        self
    }

    /// Overrides which credential source a session authenticates through.
    #[must_use]
    pub fn with_credential_override(mut self, credential: impl Into<String>) -> Self {
        self.credential_override = Some(credential.into());
        self
    }

    /// Overrides the platform's home directory.
    #[must_use]
    pub fn with_home_override(mut self, home: PathBuf) -> Self {
        self.home_override = Some(home);
        self
    }

    /// Overrides the workspace root a session would otherwise open in.
    #[must_use]
    pub fn with_workspace_root_override(mut self, workspace_root: PathBuf) -> Self {
        self.workspace_root_override = Some(workspace_root);
        self
    }

    /// Sends debug output to a file rather than nowhere.
    #[must_use]
    pub fn with_log_file(mut self, log_file: PathBuf) -> Self {
        self.log_file = Some(log_file);
        self
    }

    /// Overrides one or more context-size ceilings away from their compiled defaults.
    #[must_use]
    pub fn with_context_limit_overrides(mut self, overrides: Vec<LimitOverride>) -> Self {
        self.context_limit_overrides = overrides;
        self
    }

    /// Admits extra directories beyond the workspace root.
    #[must_use]
    pub fn with_additional_directories(mut self, directories: Vec<PathBuf>) -> Self {
        self.additional_directories = directories;
        self
    }

    /// Overrides how long a cancelled tool call may keep running before the
    /// turn stops waiting for it.
    #[must_use]
    pub const fn with_tool_cancel_deadline(mut self, deadline: std::time::Duration) -> Self {
        self.tool_cancel_deadline = deadline;
        self
    }

    /// Suppresses directories saved from an earlier run.
    #[must_use]
    pub const fn with_saved_directories_suppressed(mut self, suppressed: bool) -> Self {
        self.saved_directories_suppressed = suppressed;
        self
    }

    /// Sets whether a session may open MCP servers an ACP client named.
    #[must_use]
    pub const fn with_allow_acp_mcp(mut self, allow: bool) -> Self {
        self.allow_acp_mcp = allow;
        self
    }

    /// Sets whether a session may use the runtime's own built-in tools.
    #[must_use]
    pub const fn with_allow_native_tools(mut self, allow: bool) -> Self {
        self.allow_native_tools = allow;
        self
    }

    /// Sets whether a session is offered only the tools this launch was
    /// composed with: no shell, subagent, session-history, MCP or language
    /// server tool, and no skills, is added around them.
    #[must_use]
    pub const fn with_composed_tools_only(mut self, only: bool) -> Self {
        self.composed_tools_only = only;
        self
    }

    /// Keeps tool-shaped results visible up to the configured limit, even
    /// when the session also stores a durable copy for replay.
    #[must_use]
    pub const fn with_inline_tool_results(mut self, inline: bool) -> Self {
        self.inline_tool_results = inline;
        self
    }

    /// Sets whether a bounded turn tells the model how many steps it has left.
    #[must_use]
    pub const fn with_step_pacing(mut self, pacing: StepPacing) -> Self {
        self.step_pacing = pacing;
        self
    }

    /// Sets how a turn keeps its conversation inside the model's context window.
    #[must_use]
    pub const fn with_history_strategy(mut self, strategy: HistoryStrategy) -> Self {
        self.history_strategy = strategy;
        self
    }

    /// Lets `hook` see, and replace, every request a turn sends to the model.
    #[must_use]
    pub fn with_model_call_hook(mut self, hook: Arc<dyn ModelCallHook>) -> Self {
        self.model_call_hook = Some(hook);
        self
    }

    /// Gives this launch the built-in tools it was composed with.
    #[must_use]
    pub fn with_tool_registry(mut self, registry: Registry) -> Self {
        self.tool_registry = registry;
        self
    }

    /// Where this launch's linked skills may resolve, replaced each time its
    /// startup state is loaded and read by every skill tool it composed.
    #[must_use]
    pub fn skill_symlink_authorities(&self) -> &trogonai_harness_skills::SharedSymlinkAuthorities {
        &self.skill_symlink_authorities
    }

    /// The skill files this launch's skill tools have loaded, shared with the
    /// run that reports them.
    #[must_use]
    pub fn skill_load_log(&self) -> &trogonai_harness_skills::SkillLoadLog {
        &self.skill_load_log
    }

    /// Gives this launch the way to rebuild its root-bound tools at another
    /// workspace root. `admitted_at` is the root the tools in
    /// [`Self::tool_registry`] are bound to now.
    #[must_use]
    pub fn with_workspace_tools(
        mut self,
        tools: std::sync::Arc<dyn crate::workspace_tools::WorkspaceTools>,
        admitted_at: PathBuf,
    ) -> Self {
        self.workspace_tools = Some((tools, admitted_at));
        self
    }

    /// How this launch's root-bound tools are rebuilt at another root, when
    /// it can do that at all.
    #[must_use]
    pub fn workspace_tools(&self) -> Option<&dyn crate::workspace_tools::WorkspaceTools> {
        self.workspace_tools.as_ref().map(|(tools, _)| tools.as_ref())
    }

    /// The tools a session working at `root` may be given: [`Self::active_tools`],
    /// with the root-bound ones rebuilt at `root` when they were admitted to
    /// another root. A launch that cannot rebuild them hands them back as they are.
    ///
    /// # Errors
    ///
    /// [`crate::workspace_tools::WorkspaceToolsUnavailableError`] when the tools
    /// must move to `root` and cannot be rebuilt there.
    pub fn active_tools_at(
        &self,
        root: &Path,
    ) -> Result<Registry, crate::workspace_tools::WorkspaceToolsUnavailableError> {
        match &self.workspace_tools {
            Some((tools, admitted_at)) => {
                crate::workspace_tools::registry_for_root(self.active_tools(), admitted_at, root, Some(tools.as_ref()))
            }
            None => Ok(self.active_tools().clone()),
        }
    }

    /// The tools a session may actually be given.
    #[must_use]
    pub fn active_tools(&self) -> &Registry {
        if self.allow_native_tools {
            &self.tool_registry
        } else {
            &self.empty_tool_registry
        }
    }
}
